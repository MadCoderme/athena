pub mod client;
pub mod manager;
pub mod protocol;

use thiserror::Error;

pub use client::LspClient;
pub use manager::LspManagerHandle;
pub use protocol::{
    DiagnosticSeverity, LanguageId, LspDiagnostic, LspLocation, LspServerStatus, read_lsp_message,
    write_lsp_message,
};

#[derive(Debug, Error)]
pub enum LspError {
    #[error("LSP spawn failed: {0}")]
    Spawn(String),
    #[error("LSP connection closed")]
    Closed,
    #[error("LSP RPC error: {0}")]
    Rpc(String),
    #[error("LSP timeout waiting for `{0}`")]
    Timeout(String),
    #[error("LSP protocol error: {0}")]
    Protocol(String),
    #[error("LSP blocked: {0}")]
    Blocked(String),
    #[error("LSP I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("LSP JSON error: {0}")]
    Serde(#[from] serde_json::Error),
}
