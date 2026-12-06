mod fallback;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows_launcher;

#[cfg(any(windows, target_os = "linux"))]
use anyhow::Context;
use anyhow::Result;
pub use fallback::DOCS_URL;
#[cfg(target_os = "linux")]
use std::{
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
pub const LINUX_HELPER_ARG: &str = "--docs-webview";
#[cfg(target_os = "linux")]
pub const LINUX_SUPERVISED_HELPER_ARG: &str = "--docs-webview-supervised";
#[cfg(target_os = "linux")]
const LINUX_WEBVIEW_READY: &str = "\x1eHotPE Docs WebView ready\n";
#[cfg(target_os = "linux")]
const LINUX_HELPER_STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(not(target_os = "linux"))]
pub fn launch() -> Result<()> {
    fallback::prefer_webview(|_| launch_helper(), fallback::open_browser)
}

#[cfg(target_os = "linux")]
pub fn launch() -> Result<()> {
    supervise_linux_launch(
        |ready| {
            let executable = std::env::current_exe().context("无法定位客户端程序")?;
            let mut command = Command::new(executable);
            command.arg(LINUX_SUPERVISED_HELPER_ARG);
            run_supervised_linux(command, ready, LINUX_HELPER_STARTUP_TIMEOUT)
        },
        fallback::open_browser,
    )
}

#[cfg(target_os = "linux")]
fn supervise_linux_launch(
    webview: impl FnOnce(&mut bool) -> Result<()>,
    browser: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let mut ready = false;
    let result = webview(&mut ready);
    if ready {
        result
    } else {
        fallback::prefer_webview(|_| result, browser)
    }
}

#[cfg(target_os = "linux")]
fn run_supervised_linux(
    mut command: Command,
    ready: &mut bool,
    startup_timeout: Duration,
) -> Result<()> {
    let (output, sender) = UnixStream::pair().context("无法创建文档查看器状态通道")?;
    // A WebKit subprocess can still hold stdout when the GUI helper dies. A read
    // deadline lets us observe the helper's exit without waiting for pipe EOF.
    let poll_interval = Duration::from_millis(100).min(startup_timeout);
    output.set_read_timeout(Some(poll_interval))?;
    let mut helper = command
        .stdout(Stdio::from(OwnedFd::from(sender)))
        .spawn()
        .context("无法启动文档查看器")?;
    drop(command);
    let deadline = Instant::now() + startup_timeout;
    let mut output = Some(output);
    let mut matched = 0;
    let status = loop {
        if let Some(stream) = output.as_mut() {
            match read_linux_readiness(stream, &mut matched, ready) {
                Ok(false) if *ready => break helper.wait().context("无法获取文档查看器结果")?,
                Ok(false) => output = None,
                Ok(true) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    // Do not open a browser while an unobservable helper may still be starting.
                    let _ = helper.kill();
                    let _ = helper.wait();
                    return Err(error).context("无法读取文档查看器状态");
                }
            }
        } else {
            std::thread::sleep(poll_interval);
        }
        if let Some(status) = helper.try_wait().context("无法获取文档查看器结果")? {
            // The helper can write its marker and exit between the read and try_wait.
            if !*ready && let Some(stream) = output.as_mut() {
                drain_linux_readiness(stream, &mut matched, ready)?;
            }
            break status;
        }
        if !*ready && Instant::now() >= deadline {
            if let Some(stream) = output.as_mut() {
                drain_linux_readiness(stream, &mut matched, ready)?;
            }
            if !*ready {
                let _ = helper.kill();
                helper.wait().context("无法结束启动超时的文档查看器")?;
                anyhow::bail!("文档查看器启动超时");
            }
        }
    };
    anyhow::ensure!(status.success(), "文档查看器未能打开文档（{status}）");
    Ok(())
}

#[cfg(target_os = "linux")]
fn drain_linux_readiness(
    output: &mut UnixStream,
    matched: &mut usize,
    ready: &mut bool,
) -> io::Result<()> {
    output.set_nonblocking(true)?;
    while !*ready && matches!(read_linux_readiness(output, matched, ready), Ok(true)) {}
    output.set_nonblocking(false)
}

#[cfg(target_os = "linux")]
fn read_linux_readiness(
    output: &mut impl Read,
    matched: &mut usize,
    ready: &mut bool,
) -> io::Result<bool> {
    let mut buffer = [0; 1024];
    let count = output.read(&mut buffer)?;
    if !*ready {
        let marker = LINUX_WEBVIEW_READY.as_bytes();
        for &byte in &buffer[..count] {
            if byte == marker[*matched] {
                *matched += 1;
                if *matched == marker.len() {
                    *ready = true;
                    break;
                }
            } else {
                // The record separator only occurs at the beginning of a marker.
                *matched = usize::from(byte == marker[0]);
            }
        }
    }
    Ok(count > 0)
}

#[cfg(windows)]
fn launch_helper() -> Result<()> {
    let executable = std::env::current_exe().context("无法定位客户端程序")?;
    let client = executable.parent().context("无法定位客户端目录")?;
    let helper = client.join("resources/tools/docs/HotPE_Docs.exe");
    anyhow::ensure!(helper.is_file(), "缺少文档查看器");
    windows_launcher::launch(&helper)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn launch_helper() -> Result<()> {
    anyhow::bail!("当前系统没有内置文档 WebView")
}

#[cfg(target_os = "linux")]
pub fn run_supervised_linux_helper() -> Result<()> {
    linux::show_with_ready(DOCS_URL, || {
        let mut output = io::stdout().lock();
        output.write_all(LINUX_WEBVIEW_READY.as_bytes())?;
        output.flush().context("无法报告文档窗口已就绪")
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn opens_default_browser_only_for_linux_helper_failure_before_readiness() {
        let cases = [
            ("canonical startup failure", "exit 1", true, 1),
            ("early signal", "kill -TERM $$", true, 1),
            (
                "early signal with inherited stdout",
                "sleep 1 & kill -TERM $$",
                true,
                1,
            ),
            ("window closed before readiness", "exit 0", true, 0),
            (
                "window closed after readiness",
                r#"printf '%s' "$1"; exit 0"#,
                true,
                0,
            ),
            (
                "late signal",
                r#"printf '%s' "$1"; kill -TERM $$"#,
                false,
                0,
            ),
            (
                "late signal with split readiness message",
                r#"printf '%s' "${1%?}"; sleep 0.15; printf '\n'; kill -TERM $$"#,
                false,
                0,
            ),
        ];
        for (name, script, succeeded, expected_browser_calls) in cases {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script, "HotPE Docs helper test", LINUX_WEBVIEW_READY]);
            let browser_calls = Cell::new(0);
            let result = supervise_linux_launch(
                |ready| run_supervised_linux(command, ready, Duration::from_secs(5)),
                |url| {
                    assert_eq!(url, DOCS_URL);
                    browser_calls.set(browser_calls.get() + 1);
                    Ok(())
                },
            );
            assert_eq!(result.is_ok(), succeeded, "{name}: {result:?}");
            assert_eq!(browser_calls.get(), expected_browser_calls, "{name}");
        }
    }

    #[test]
    fn times_out_a_stalled_linux_helper_before_readiness() {
        for script in ["exec sleep 60", "exec 1>&-; exec sleep 60"] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            let browser_calls = Cell::new(0);
            let started = Instant::now();
            supervise_linux_launch(
                |ready| run_supervised_linux(command, ready, Duration::from_millis(40)),
                |url| {
                    assert_eq!(url, DOCS_URL);
                    browser_calls.set(browser_calls.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(browser_calls.get(), 1);
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }

    #[test]
    fn leaves_a_ready_linux_helper_running_past_the_startup_deadline() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"printf '%s' "$1"; sleep 0.3; exit 0"#,
            "HotPE Docs helper test",
            LINUX_WEBVIEW_READY,
        ]);
        supervise_linux_launch(
            |ready| run_supervised_linux(command, ready, Duration::from_millis(100)),
            |_| panic!("a ready WebView must remain available after the startup deadline"),
        )
        .unwrap();
    }
}
