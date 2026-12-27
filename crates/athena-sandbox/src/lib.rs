pub mod container;
pub mod env_scrub;
pub mod os_sandbox;
pub mod runner;
pub mod worktree;

use thiserror::Error;

pub use container::{
    ContainerSandbox, build_container_args, detect_container_runtime, select_image_for_command,
};
pub use env_scrub::{filter_env_pairs, is_secret_env_var, scrubbed_host_env};
pub use os_sandbox::{OsProcessSandbox, is_bwrap_available};
pub use runner::{SandboxProvider, resolve_provider, run_ephemeral};
pub use worktree::{
    PromoteResult, SandboxManager, parse_unified_diffs, sandbox_exists, validate_sandbox_id,
};

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("invalid sandbox id: {0}")]
    InvalidId(String),
    #[error("sandbox not found: {0}")]
    NotFound(String),
    #[error("git worktree error: {0}")]
    Git(String),
    #[error("sandbox provider error: {0}")]
    Provider(String),
}
