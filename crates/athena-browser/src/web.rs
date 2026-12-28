use std::path::Path;
use std::time::Duration;

use athena_types::{BrowserConfig, BrowserSearchProvider};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::BrowserError;
use crate::html::{html_to_markdown, parse_duckduckgo_html};
use crate::security::{validate_fetch_url, wrap_untrusted_web_content};

const FETCH_TIMEOUT_SECS: u64 = 15;
const MAX_FETCH_BYTES: usize = 2 * 1024 * 1024; // 2 MB download cap

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct WebFetchOutput {
    pub url: String,
    pub status: u16,
    pub content: String,
    pub truncated: bool,
    pub blob_id: Option<String>,
}

fn build_http_client() -> Result<reqwest::Client, BrowserError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(10))
        .user_agent("AthenaBrowser/0.1 (+https://github.com/athena)")
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| BrowserError::Network(e.to_string()))
}

/// Searches the web using the configured `[browser.search]` provider.
pub async fn web_search(
    query: &str,
    limit: usize,
    cfg: &BrowserConfig,
) -> Result<Vec<SearchResult>, BrowserError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(BrowserError::InvalidArgs(
            "web_search query must not be empty".into(),
        ));
    }
    let lim = limit.clamp(1, 10);
    let client = build_http_client()?;

    match cfg.search.provider {
        BrowserSearchProvider::Duckduckgo => {
            let resp = client
                .get("https://html.duckduckgo.com/html/")
                .query(&[("q", q)])
                .send()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let status = resp.status();
            let body = resp
                .text()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            if !status.is_success() {
                return Err(BrowserError::Network(format!(
                    "DuckDuckGo search returned HTTP {status}"
                )));
            }
            Ok(parse_duckduckgo_html(&body, lim))
        }
        BrowserSearchProvider::Brave => {
            let env_var = cfg.search.api_key_env.as_deref().unwrap_or("BRAVE_API_KEY");
            let key = std::env::var(env_var).map_err(|_| {
                BrowserError::Config(format!(
                    "Brave search requires env var `{env_var}` to be set"
                ))
            })?;
            let resp = client
                .get("https://api.search.brave.com/res/v1/web/search")
                .header("X-Subscription-Token", key)
                .query(&[("q", q), ("count", &lim.to_string())])
                .send()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let items = val
                .pointer("/web/results")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(items
                .into_iter()
                .take(lim)
                .map(|it| SearchResult {
                    title: it
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    url: it
                        .get("url")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: it
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .filter(|r| !r.url.is_empty())
                .collect())
        }
        BrowserSearchProvider::Tavily => {
            let env_var = cfg
                .search
                .api_key_env
                .as_deref()
                .unwrap_or("TAVILY_API_KEY");
            let key = std::env::var(env_var).map_err(|_| {
                BrowserError::Config(format!(
                    "Tavily search requires env var `{env_var}` to be set"
                ))
            })?;
            let resp = client
                .post("https://api.tavily.com/search")
                .json(&serde_json::json!({
                    "api_key": key,
                    "query": q,
                    "max_results": lim
                }))
                .send()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let items = val
                .get("results")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(items
                .into_iter()
                .take(lim)
                .map(|it| SearchResult {
                    title: it
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    url: it
                        .get("url")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: it
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .filter(|r| !r.url.is_empty())
                .collect())
        }
        BrowserSearchProvider::Searxng => {
            let base = cfg
                .search
                .base_url
                .as_deref()
                .ok_or_else(|| {
                    BrowserError::Config("SearXNG search requires [browser.search] base_url".into())
                })?
                .trim_end_matches('/');
            let resp = client
                .get(format!("{base}/search"))
                .query(&[("format", "json"), ("q", q)])
                .send()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let val: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| BrowserError::Network(e.to_string()))?;
            let items = val
                .get("results")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(items
                .into_iter()
                .take(lim)
                .map(|it| SearchResult {
                    title: it
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    url: it
                        .get("url")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: it
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .filter(|r| !r.url.is_empty())
                .collect())
        }
    }
}

/// Fetches a URL with SSRF validation, 2MB cap, HTML-to-Markdown conversion,
/// optional blob overflow, and `<untrusted_web_content>` prompt-injection framing.
pub async fn web_fetch(
    raw_url: &str,
    max_chars: usize,
    cfg: &BrowserConfig,
    blob_dir: Option<&Path>,
) -> Result<WebFetchOutput, BrowserError> {
    let url = validate_fetch_url(raw_url, &cfg.allowlist_hosts)?;
    let client = build_http_client()?;
    let mut resp = client
        .get(url.clone())
        .send()
        .await
        .map_err(|e| BrowserError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let final_url = resp.url().to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| BrowserError::Network(e.to_string()))?
    {
        let remaining = MAX_FETCH_BYTES.saturating_sub(bytes.len());
        if remaining == 0 {
            break;
        }
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            break;
        }
        bytes.extend_from_slice(&chunk);
    }

    let raw_text = String::from_utf8_lossy(&bytes).into_owned();
    let is_html = content_type.contains("text/html")
        || content_type.contains("xhtml")
        || raw_text.trim_start().starts_with("<!DOCTYPE")
        || raw_text.trim_start().starts_with("<html");

    let converted = if is_html {
        html_to_markdown(&raw_text)
    } else {
        raw_text
    };

    let limit = max_chars.max(200);
    let mut truncated = false;
    let mut blob_id = None;
    let body = if converted.chars().count() > limit {
        truncated = true;
        let head: String = converted.chars().take(limit).collect();
        if let Some(dir) = blob_dir {
            let id = save_blob(dir, &converted)?;
            blob_id = Some(id.clone());
            format!(
                "{head}\n\n[Output truncated: {} total chars. Full content saved at blob:{id}. Call read_blob(id=\"{id}\", start_line=1, end_line=120) if more is needed.]",
                converted.chars().count()
            )
        } else {
            format!(
                "{head}\n\n[Output truncated at {limit} of {} chars.]",
                converted.chars().count()
            )
        }
    } else {
        converted
    };

    let framed = wrap_untrusted_web_content(&final_url, &body);
    Ok(WebFetchOutput {
        url: final_url,
        status,
        content: framed,
        truncated,
        blob_id,
    })
}

fn save_blob(blob_dir: &Path, content: &str) -> Result<String, BrowserError> {
    std::fs::create_dir_all(blob_dir).map_err(|e| BrowserError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut id = String::with_capacity(12);
    for b in &digest[..6] {
        id.push_str(&format!("{b:02x}"));
    }
    let path = blob_dir.join(format!("{id}.txt"));
    std::fs::write(&path, content).map_err(|e| BrowserError::Io(e.to_string()))?;
    Ok(id)
}
