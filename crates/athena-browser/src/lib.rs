pub mod axtree;
pub mod cdp;
pub mod html;
pub mod png;
pub mod security;
pub mod web;
pub mod ws;

use thiserror::Error;

pub use axtree::{AxElementRef, AxSnapshot, build_ax_snapshot};
pub use cdp::{BrowserSessionHandle, PageSummary, ScreenshotOutput, discover_chromium_binary};
pub use html::{decode_html_entities, html_to_markdown, parse_duckduckgo_html};
pub use png::{downscale_factor_for_max_edge, parse_png_dimensions};
pub use security::{is_localhost_url, validate_fetch_url, wrap_untrusted_web_content};
pub use web::{SearchResult, WebFetchOutput, web_fetch, web_search};

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("blocked URL: {0}")]
    BlockedUrl(String),
    #[error("no browser binary found: {0}")]
    NoBrowserFound(String),
    #[error("no active browser session (call browser_open first)")]
    NoActiveSession,
    #[error("CDP error: {0}")]
    Cdp(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("I/O error: {0}")]
    Io(String),
}
