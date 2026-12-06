use anyhow::{Context, Result, ensure};
use reqwest::Url;

pub const DOCS_URL: &str = "https://docs.hotpe.top/";

pub fn prefer_webview(
    webview: impl FnOnce(&str) -> Result<()>,
    browser: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    match webview(DOCS_URL) {
        Ok(()) => Ok(()),
        Err(webview_error) => browser(DOCS_URL).with_context(|| {
            format!("系统 WebView 不可用（{webview_error:#}），且默认浏览器打开失败")
        }),
    }
}

pub fn open_browser(url: &str) -> Result<()> {
    let url = browser_url(url)?;
    open_default_browser(&url)
}

#[cfg(not(windows))]
fn open_default_browser(url: &Url) -> Result<()> {
    open::that_detached(url.as_str()).context("无法打开默认浏览器")
}

#[cfg(windows)]
fn open_default_browser(url: &Url) -> Result<()> {
    use windows::Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
    };
    use windows_sys::Win32::UI::{
        Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    };

    let target: Vec<_> = url.as_str().encode_utf16().chain([0]).collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: windows_sys::w!("open"),
        lpFile: target.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: This initializes COM for the calling thread only. On success it
    // is balanced below, including when the thread was already initialized.
    let apartment =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if apartment != RPC_E_CHANGED_MODE {
        apartment.ok().context("无法初始化 Windows Shell")?;
    }
    // SAFETY: The structure and NUL-terminated strings live through the call.
    let result = if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        // Keep the Shell error before COM teardown can change the last error.
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    };
    if apartment.is_ok() {
        // SAFETY: The successful CoInitializeEx call above needs one matching call.
        unsafe { CoUninitialize() };
    }
    result.context("无法打开默认浏览器")
}

fn browser_url(raw: &str) -> Result<Url> {
    let (scheme, _) = raw.split_once("://").context("文档链接地址无效")?;
    ensure!(
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"),
        "文档链接必须是 HTTP 或 HTTPS 网址"
    );
    ensure!(
        !raw.chars()
            .any(|character| character.is_control() || character.is_whitespace()),
        "文档链接地址无效"
    );
    let url = Url::parse(raw).context("文档链接地址无效")?;
    ensure!(
        url.has_host() && url.username().is_empty() && url.password().is_none(),
        "文档链接地址无效"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn browser_targets_are_absolute_http_urls() -> Result<()> {
        for documented in [
            DOCS_URL,
            "https://github.com/VirtualHotBar/HotPEToolBox?tab=readme#readme",
            "http://127.0.0.1:31652/page%20title.html",
        ] {
            assert_eq!(browser_url(documented)?.as_str(), documented);
        }
        for unsupported in [
            "https:github.com/VirtualHotBar/HotPEToolBox",
            "https:github.com?next=https://docs.hotpe.top/",
            "//github.com/VirtualHotBar/HotPEToolBox",
            "https://",
            "https://reader:secret@docs.hotpe.top/",
            "https://docs.hotpe.top/with space",
            "https://docs.hotpe.top/\n",
            "file:///tmp/example",
            "data:text/plain,example",
            "javascript:alert(1)",
            "ms-settings://windowsupdate",
        ] {
            assert!(browser_url(unsupported).is_err(), "{unsupported}");
        }
        Ok(())
    }

    #[test]
    fn successful_webview_never_launches_the_browser() -> Result<()> {
        prefer_webview(
            |url| {
                assert_eq!(url, "https://docs.hotpe.top/");
                Ok(())
            },
            |_| panic!("browser started after the WebView succeeded"),
        )
    }

    #[test]
    fn missing_or_failed_webview_launches_the_browser_once_with_the_official_url() -> Result<()> {
        for reason in [
            "missing runtime",
            "environment callback error",
            "startup timeout",
        ] {
            let attempts = RefCell::new(Vec::new());
            prefer_webview(
                |url| {
                    assert_eq!(url, DOCS_URL);
                    attempts.borrow_mut().push("webview");
                    Err(anyhow::anyhow!(reason))
                },
                |url| {
                    assert_eq!(url, DOCS_URL);
                    attempts.borrow_mut().push("browser");
                    Ok(())
                },
            )?;
            assert_eq!(attempts.into_inner(), ["webview", "browser"]);
        }
        Ok(())
    }

    #[test]
    fn reports_both_errors_when_the_default_browser_is_unavailable() {
        let error = prefer_webview(
            |_| Err(anyhow::anyhow!("missing runtime")),
            |_| Err(anyhow::anyhow!("missing browser association")),
        )
        .unwrap_err();
        let detail = format!("{error:#}");
        assert!(detail.contains("missing runtime"));
        assert!(detail.contains("missing browser association"));
    }
}
