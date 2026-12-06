#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "docs_window/fallback.rs"]
mod fallback;
#[cfg(windows)]
#[path = "docs_window/windows.rs"]
mod windows;

#[cfg(windows)]
fn main() {
    if let Err(error) = fallback::prefer_webview(windows::show, fallback::open_browser) {
        rfd::MessageDialog::new()
            .set_title("HotPE 文档")
            .set_description(format!("{error:#}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {}
