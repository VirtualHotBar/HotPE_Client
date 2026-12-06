mod browser;
#[cfg(windows)]
mod webview;

pub use browser::DOCS_URL;
#[cfg(windows)]
pub use webview::DocsWebView;
