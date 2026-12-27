use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use athena_types::{
    SandboxConfig, SandboxExecResult, SandboxLanguage, SandboxProviderKind, SandboxRunRequest,
};

use crate::SandboxError;
use crate::container::ContainerSandbox;
use crate::os_sandbox::OsProcessSandbox;

/// Tiered sandbox execution provider trait.
/// Clean seam ready for future `FirecrackerMicroVmSandbox`.
#[async_trait]
pub trait SandboxProvider: Send + Sync {
    fn name(&self) -> &'static str;

    async fn exec(
        &self,
        sandbox_dir: &Path,
        command: &str,
        network: bool,
        timeout_secs: u64,
        memory_mb: u64,
    ) -> Result<SandboxExecResult, SandboxError>;
}

/// Resolves the configured sandbox provider without triggering heavy startup work.
pub fn resolve_provider(cfg: &SandboxConfig) -> Box<dyn SandboxProvider> {
    match cfg.provider {
        SandboxProviderKind::Auto | SandboxProviderKind::Os => Box::new(OsProcessSandbox),
        SandboxProviderKind::Docker => Box::new(ContainerSandbox::docker()),
        SandboxProviderKind::Podman => Box::new(ContainerSandbox::podman()),
    }
}

/// Validates a relative path inside a sandbox directory (blocks absolute paths and `..`).
pub(crate) fn safe_sandbox_rel_path(root: &Path, rel: &str) -> Result<PathBuf, SandboxError> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(SandboxError::InvalidPath(format!(
            "absolute path `{rel}` is not allowed inside sandbox"
        )));
    }
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(SandboxError::InvalidPath(format!(
                "path escape `{rel}` is not allowed inside sandbox"
            )));
        }
    }
    Ok(root.join(p))
}

fn language_spec(lang: SandboxLanguage) -> (&'static str, &'static str) {
    match lang {
        SandboxLanguage::Python => ("main.py", "python3 main.py"),
        SandboxLanguage::Js => ("main.mjs", "node main.mjs"),
        SandboxLanguage::Ts => (
            "main.ts",
            "node --experimental-strip-types main.ts 2>/dev/null || node main.ts 2>/dev/null || npx tsx main.ts",
        ),
        SandboxLanguage::C => ("main.c", "cc -O1 -Wall main.c -o ./main && ./main"),
        SandboxLanguage::Rust => ("main.rs", "rustc main.rs -o ./main && ./main"),
        SandboxLanguage::Go => ("main.go", "go run main.go"),
        SandboxLanguage::Bash => ("main.sh", "sh main.sh"),
    }
}

/// Runs a disposable experiment inside an ephemeral temp directory that is automatically
/// wiped on exit — leaving zero files in the real workspace.
pub async fn run_ephemeral(
    workspace_root: &Path,
    cfg: &SandboxConfig,
    req: &SandboxRunRequest,
) -> Result<SandboxExecResult, SandboxError> {
    let sandboxes_dir = workspace_root.join(".athena").join("sandboxes");
    let temp = if std::fs::create_dir_all(&sandboxes_dir).is_ok() {
        tempfile::Builder::new()
            .prefix("athena-run-")
            .tempdir_in(&sandboxes_dir)
    } else {
        tempfile::Builder::new().prefix("athena-run-").tempdir()
    }?;

    for (rel, content) in &req.files {
        let dest = safe_sandbox_rel_path(temp.path(), rel)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, content)?;
    }

    let (default_entry, default_cmd) = language_spec(req.language);
    if !req.code.is_empty() {
        let entry_path = safe_sandbox_rel_path(temp.path(), default_entry)?;
        if let Some(parent) = entry_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&entry_path, &req.code)?;
    }

    let command = req
        .command
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_cmd);
    let timeout = req.timeout_secs.unwrap_or(cfg.timeout_secs).clamp(1, 300);
    let memory_mb = req.memory_mb.unwrap_or(cfg.memory_mb).max(64);

    let provider = resolve_provider(cfg);
    let result = provider
        .exec(temp.path(), command, req.network, timeout, memory_mb)
        .await;
    drop(temp);
    result
}
