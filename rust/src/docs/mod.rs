mod browser;
#[cfg(windows)]
mod webview;

pub use browser::{DOCS_URL, open_browser};
#[cfg(not(windows))]
pub fn open_external() -> anyhow::Result<()> {
    browser::open_browser(DOCS_URL)
}
#[cfg(windows)]
pub use webview::DocsWebView;
