use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Policy governing non-localhost browser navigation and actions.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BrowserExternalPolicy {
    LocalhostOnly,
    #[default]
    Ask,
    Auto,
}

/// Configurable backend for `web_search`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSearchProvider {
    #[default]
    Duckduckgo,
    Brave,
    Tavily,
    Searxng,
}

/// Search backend configuration under `[browser.search]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BrowserSearchConfig {
    pub provider: BrowserSearchProvider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

/// Configuration for headless web tools and live CDP browser automation under `[browser]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BrowserConfig {
    pub enabled: bool,
    pub headless: bool,
    pub external_policy: BrowserExternalPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdp_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowlist_hosts: Vec<String>,
    #[serde(default)]
    pub search: BrowserSearchConfig,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            headless: true,
            external_policy: BrowserExternalPolicy::Ask,
            executable_path: None,
            cdp_url: None,
            allowlist_hosts: Vec::new(),
            search: BrowserSearchConfig::default(),
        }
    }
}
