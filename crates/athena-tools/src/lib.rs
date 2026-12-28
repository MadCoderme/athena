pub mod ask_user;
pub mod ast;
pub mod bash;
pub mod browser;
pub mod edit_file;
pub mod git;
pub mod list_dir;
pub mod lsp;
pub mod path_jail;
pub mod read_blob;
pub mod read_file;
pub mod sandbox;
pub mod search;
pub mod sensitive;
pub mod write_file;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use athena_types::{
    Attachment, BrowserConfig, CommandOutput, ProposedDiff, SandboxConfig, ToolDefinition,
};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::AsyncReadExt;

pub use ask_user::AskUserTool;
pub use ast::{
    AstOutlineTool, AstRepoMapTool, ReadSymbolTool, SymbolEntry, build_repo_map, extract_outline,
};
pub use bash::BashTool;
pub use browser::{
    BrowserActTool, BrowserCloseTool, BrowserEvalTool, BrowserLogsTool, BrowserOpenTool,
    BrowserScreenshotTool, BrowserSnapshotTool, WebFetchTool, WebSearchTool,
};
pub use edit_file::EditFileTool;
pub use git::{GitDiffTool, GitStatusTool};
pub use list_dir::{ListDirTool, build_workspace_snapshot};
pub use lsp::{LspDefinitionTool, LspDiagnosticsTool, LspHoverTool, LspReferencesTool};
pub use path_jail::{display_rel_path, resolve_safe_path};
pub use read_blob::{ReadBlobTool, validate_blob_id};
pub use read_file::ReadFileTool;
pub use sandbox::{
    SandboxDiffTool, SandboxDiscardTool, SandboxForkTool, SandboxPromoteTool, SandboxRunTool,
};
pub use search::SearchTool;
pub use sensitive::{
    DEFAULT_IGNORED_DIRS, is_ignored_dir_name, is_sensitive_path, sensitive_block_message,
};
pub use write_file::WriteFileTool;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("path escapes workspace root: {0}")]
    PathEscape(String),
    #[error("invalid tool arguments: {0}")]
    InvalidArgs(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("tool execution failed: {0}")]
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub diffs: Vec<ProposedDiff>,
    pub attachments: Vec<Attachment>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            diffs: Vec::new(),
            attachments: Vec::new(),
        }
    }

    pub fn ok_with_diff(content: impl Into<String>, diff: ProposedDiff) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            diffs: vec![diff],
            attachments: Vec::new(),
        }
    }

    pub fn ok_with_attachment(content: impl Into<String>, attachment: Attachment) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            diffs: Vec::new(),
            attachments: vec![attachment],
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            diffs: Vec::new(),
            attachments: Vec::new(),
        }
    }
}

/// Minimal runtime surface injected into tools so `athena-tools` never depends on `athena-core`.
#[async_trait]
pub trait ToolRuntime: Send + Sync {
    fn root(&self) -> &Path;
    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, ToolError>;
    async fn run_command(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
    ) -> Result<CommandOutput, ToolError>;
}

pub type FileHashMap = Arc<Mutex<HashMap<PathBuf, [u8; 32]>>>;
pub type SeenReadsMap = Arc<Mutex<HashMap<PathBuf, HashSet<String>>>>;

#[derive(Clone)]
pub struct ToolContext {
    pub runtime: Arc<dyn ToolRuntime>,
    pub blob_dir: Option<PathBuf>,
    pub files_seen: FileHashMap,
    pub seen_reads: SeenReadsMap,
    pub sandbox_config: SandboxConfig,
    pub browser_config: BrowserConfig,
    pub browser_session: athena_browser::BrowserSessionHandle,
    pub lsp_manager: Option<athena_lsp::LspManagerHandle>,
}

impl ToolContext {
    pub fn new(runtime: Arc<dyn ToolRuntime>) -> Self {
        Self {
            runtime,
            blob_dir: None,
            files_seen: Arc::new(Mutex::new(HashMap::new())),
            seen_reads: Arc::new(Mutex::new(HashMap::new())),
            sandbox_config: SandboxConfig::default(),
            browser_config: BrowserConfig::default(),
            browser_session: athena_browser::BrowserSessionHandle::new(),
            lsp_manager: None,
        }
    }

    pub fn with_seen_reads(mut self, seen_reads: SeenReadsMap) -> Self {
        self.seen_reads = seen_reads;
        self
    }

    pub fn with_lsp_manager(mut self, lsp: athena_lsp::LspManagerHandle) -> Self {
        self.lsp_manager = Some(lsp);
        self
    }

    pub fn with_sandbox_config(mut self, cfg: SandboxConfig) -> Self {
        self.sandbox_config = cfg;
        self
    }

    pub fn with_browser_config(mut self, cfg: BrowserConfig) -> Self {
        self.browser_config = cfg;
        self
    }

    pub fn with_browser_session(mut self, session: athena_browser::BrowserSessionHandle) -> Self {
        self.browser_session = session;
        self
    }

    pub fn with_blob_dir(mut self, blob_dir: impl Into<PathBuf>) -> Self {
        self.blob_dir = Some(blob_dir.into());
        self
    }

    pub fn with_files_seen(mut self, files_seen: FileHashMap) -> Self {
        self.files_seen = files_seen;
        self
    }

    /// Records the SHA-256 hash of a file read or written during this session.
    pub fn record_file_hash(&self, abs_path: &Path, bytes: &[u8]) {
        let key = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let digest = sha256_bytes(bytes);
        if let Ok(mut guard) = self.files_seen.lock() {
            guard.insert(key, digest);
        }
    }

    /// Returns `true` iff `abs_path` was previously read/written in this session AND
    /// its on-disk content hash still matches `current_bytes`.
    pub fn is_file_seen_unchanged(&self, abs_path: &Path, current_bytes: &[u8]) -> bool {
        let key = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let digest = sha256_bytes(current_bytes);
        self.files_seen
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).copied())
            .is_some_and(|seen| seen == digest)
    }

    /// Records a canonical `read_file` call signature for cross-turn duplicate blocking.
    pub fn record_file_read_sig(&self, abs_path: &Path, sig: String) {
        let key = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        if let Ok(mut guard) = self.seen_reads.lock() {
            guard.entry(key).or_default().insert(sig);
        }
    }

    /// Returns `true` iff `sig` was already read for `abs_path` in this session AND
    /// the on-disk file content still matches its recorded SHA-256 hash.
    pub fn has_unchanged_file_read_sig(&self, abs_path: &Path, sig: &str) -> bool {
        let key = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let seen = self
            .seen_reads
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).map(|set| set.contains(sig)))
            .unwrap_or(false);
        if !seen {
            return false;
        }
        let Ok(bytes) = std::fs::read(&key) else {
            return false;
        };
        self.is_file_seen_unchanged(&key, &bytes)
    }

    /// Invalidates cached read signatures for one file after `edit_file` / `write_file`.
    pub fn invalidate_file_read_sigs(&self, abs_path: &Path) {
        let key = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        if let Ok(mut guard) = self.seen_reads.lock() {
            guard.remove(&key);
        }
    }

    /// Clears all cached cross-turn read signatures (e.g. after checkpoint compaction).
    pub fn clear_all_file_read_sigs(&self) {
        if let Ok(mut guard) = self.seen_reads.lock() {
            guard.clear();
        }
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// RAII guard that kills an entire Unix process group if dropped before normal exit
/// (covers both timeouts and `tokio::select!` cancellation).
struct ProcessGroupGuard {
    #[cfg(unix)]
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            Self { pid }
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            Self {}
        }
    }

    fn kill_now(&mut self) {
        #[cfg(unix)]
        if let Some(raw_pid) = self.pid.take() {
            let _ = std::process::Command::new("kill")
                .arg("-9")
                .arg("--")
                .arg(format!("-{raw_pid}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    async fn terminate_group_gracefully(&mut self) {
        #[cfg(unix)]
        if let Some(raw_pid) = self.pid.take() {
            let pgid = format!("-{raw_pid}");
            let term = tokio::process::Command::new("kill")
                .args(["-TERM", "--", &pgid])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
            if term.is_ok_and(|s| s.success()) {
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let alive = tokio::process::Command::new("kill")
                        .args(["-0", "--", &pgid])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .await
                        .is_ok_and(|s| s.success());
                    if !alive {
                        return;
                    }
                }
                let _ = tokio::process::Command::new("kill")
                    .args(["-KILL", "--", &pgid])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .await;
            }
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// Default local runtime for standalone tool execution and tests.
pub struct LocalToolRuntime {
    root: PathBuf,
}

impl LocalToolRuntime {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ToolError> {
        let root = root.into().canonicalize()?;
        Ok(Self { root })
    }
}

#[async_trait]
impl ToolRuntime for LocalToolRuntime {
    fn root(&self) -> &Path {
        &self.root
    }

    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, ToolError> {
        path_jail::resolve_safe_path(&self.root, rel)
    }

    async fn run_command(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
    ) -> Result<CommandOutput, ToolError> {
        let work_dir = match cwd {
            Some(rel) => self.resolve_safe_path(rel)?,
            None => self.root.clone(),
        };
        execute_shell_command(&self.root, &work_dir, cmd, timeout_secs).await
    }
}

/// Executes a shell command in `work_dir` with normalized Python/Node PATH,
/// isolated process group, and guaranteed timeout cleanup.
pub async fn execute_shell_command(
    workspace_root: &Path,
    work_dir: &Path,
    cmd: &str,
    timeout_secs: u64,
) -> Result<CommandOutput, ToolError> {
    let start = Instant::now();
    let timeout_dur = Duration::from_secs(timeout_secs.clamp(1, 300));

    let mut command = tokio::process::Command::new("sh");
    command.arg("-c").arg(cmd);
    command.current_dir(work_dir);
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    command.kill_on_drop(true);

    // Normalize PATH with local .venv/bin, venv/bin, node_modules/.bin.
    let mut path_prefixes: Vec<PathBuf> = Vec::new();
    for candidate in [".venv/bin", "venv/bin", "node_modules/.bin"] {
        let p = workspace_root.join(candidate);
        if p.is_dir() {
            path_prefixes.push(p);
        }
    }
    if !path_prefixes.is_empty() {
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut all_paths = path_prefixes;
        all_paths.extend(std::env::split_paths(&existing));
        if let Ok(joined) = std::env::join_paths(all_paths) {
            command.env("PATH", joined);
        }
    }

    // Preserve and normalize PYTHONPATH for Python projects.
    let is_python_project = workspace_root.join("pyproject.toml").exists()
        || workspace_root.join("pytest.ini").exists()
        || workspace_root.join("setup.py").exists()
        || workspace_root.join("requirements.txt").exists();
    if is_python_project {
        let existing = std::env::var("PYTHONPATH").unwrap_or_default();
        let new_py = if existing.is_empty() {
            workspace_root.display().to_string()
        } else {
            format!("{}:{existing}", workspace_root.display())
        };
        command.env("PYTHONPATH", new_py);
    }

    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn()?;
    let mut pg_guard = ProcessGroupGuard::new(child.id());

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let (exit_code, timed_out) = match tokio::time::timeout(timeout_dur, child.wait()).await {
        Ok(Ok(status)) => {
            pg_guard.terminate_group_gracefully().await;
            (status.code().unwrap_or(-1), false)
        }
        Ok(Err(e)) => {
            pg_guard.kill_now();
            return Err(ToolError::Io(e));
        }
        Err(_) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            let _ = child.wait().await;
            (-1, true)
        }
    };

    let stdout_bytes = tokio::time::timeout(Duration::from_secs(2), stdout_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let stderr_bytes = tokio::time::timeout(Duration::from_secs(2), stderr_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    Ok(CommandOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

#[async_trait]
pub trait ToolPlugin: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn schema(&self) -> serde_json::Value;
    fn is_read_only(&self) -> bool;
    async fn execute(
        &self,
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError>;
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn ToolPlugin>>,
}

impl ToolRegistry {
    pub fn with_defaults() -> Self {
        let mut reg = Self::default();
        reg.register(Arc::new(ListDirTool));
        reg.register(Arc::new(SearchTool));
        reg.register(Arc::new(ReadFileTool));
        reg.register(Arc::new(ReadBlobTool));
        reg.register(Arc::new(AskUserTool));
        reg.register(Arc::new(WriteFileTool));
        reg.register(Arc::new(EditFileTool));
        reg.register(Arc::new(BashTool));
        reg.register(Arc::new(GitStatusTool));
        reg.register(Arc::new(GitDiffTool));
        reg.register(Arc::new(AstOutlineTool));
        reg.register(Arc::new(ReadSymbolTool));
        reg.register(Arc::new(AstRepoMapTool));
        reg.register(Arc::new(SandboxRunTool));
        reg.register(Arc::new(SandboxForkTool));
        reg.register(Arc::new(SandboxDiffTool));
        reg.register(Arc::new(SandboxPromoteTool));
        reg.register(Arc::new(SandboxDiscardTool));
        reg.register(Arc::new(WebSearchTool));
        reg.register(Arc::new(WebFetchTool));
        reg.register(Arc::new(BrowserOpenTool));
        reg.register(Arc::new(BrowserSnapshotTool));
        reg.register(Arc::new(BrowserActTool));
        reg.register(Arc::new(BrowserScreenshotTool));
        reg.register(Arc::new(BrowserLogsTool));
        reg.register(Arc::new(BrowserEvalTool));
        reg.register(Arc::new(BrowserCloseTool));
        reg.register(Arc::new(LspDiagnosticsTool));
        reg.register(Arc::new(LspDefinitionTool));
        reg.register(Arc::new(LspReferencesTool));
        reg.register(Arc::new(LspHoverTool));
        reg
    }

    pub fn register(&mut self, tool: Arc<dyn ToolPlugin>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn ToolPlugin>> {
        self.tools.get(name).cloned()
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .values()
            .map(|t| ToolDefinition {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.schema(),
            })
            .collect()
    }

    pub fn read_only_definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .values()
            .filter(|t| t.is_read_only())
            .map(|t| ToolDefinition {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.schema(),
            })
            .collect()
    }
}
