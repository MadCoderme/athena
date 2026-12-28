use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Per-language LSP server command override under `[lsp.servers.<lang>]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LspServerOverride {
    pub command: Vec<String>,
}

/// Configuration for dynamic, on-demand per-language LSP diagnostics under `[lsp]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LspConfig {
    pub enabled: bool,
    pub inline_diagnostics: bool,
    pub diagnostic_timeout_ms: u64,
    pub idle_shutdown_secs: u64,
    pub max_inline_diagnostics: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub servers: BTreeMap<String, LspServerOverride>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            inline_diagnostics: true,
            diagnostic_timeout_ms: 1_200,
            idle_shutdown_secs: 300,
            max_inline_diagnostics: 10,
            servers: BTreeMap::new(),
        }
    }
}
