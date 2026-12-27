pub mod client;
pub mod protocol;
pub mod server;

use thiserror::Error;

pub use client::{AcpClient, AcpDelegateTool};
pub use protocol::{
    ACP_PROTOCOL_VERSION, InboundMessage, InitializeParams, InitializeResult, JSONRPC_VERSION,
    JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, PeerInfo, PermissionOption,
    PermissionRequestParams, PermissionResponseResult, PromptContentBlock, SessionCancelParams,
    SessionNewParams, SessionNewResult, SessionPromptParams, SessionPromptResult,
    SessionSetConfigOptionParams, SessionSetModeParams, SessionUpdate, SessionUpdateParams,
};
pub use server::{AcpBackend, AcpServer, AcpSessionHandle, EngineAcpBackend, MockEchoAcpBackend};

#[derive(Debug, Error)]
pub enum AcpError {
    #[error("ACP subprocess error: {0}")]
    Spawn(String),
    #[error("ACP connection closed")]
    Closed,
    #[error("ACP JSON-RPC error ({code}): {message}")]
    Rpc { code: i64, message: String },
    #[error("ACP serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("ACP backend error: {0}")]
    Backend(String),
}
