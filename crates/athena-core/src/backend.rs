use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use athena_tools::{ToolError, ToolRuntime, execute_shell_command, resolve_safe_path};
use athena_types::CommandOutput;
use uuid::Uuid;

use crate::CoreError;

#[async_trait]
pub trait ExecutionBackend: Send + Sync {
    fn kind_name(&self) -> &str;
    fn root(&self) -> &Path;
    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, CoreError>;
    /// Centralized secret-file denylist guard (blocks `.env`, private keys, `.git/`, etc.).
    fn is_sensitive_path(&self, path: &Path) -> bool {
        athena_tools::is_sensitive_path(path)
    }
    async fn run_command(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
    ) -> Result<CommandOutput, CoreError>;
    async fn snapshot(&self, label: &str) -> Result<String, CoreError>;
    async fn rollback(&self, snapshot_id: &str) -> Result<(), CoreError>;
    async fn export_diff(&self) -> Result<String, CoreError>;
}

/// Adapts any `ExecutionBackend` into `athena_tools::ToolRuntime` cleanly.
pub struct BackendToolRuntime {
    backend: Arc<dyn ExecutionBackend>,
}

impl BackendToolRuntime {
    pub fn new(backend: Arc<dyn ExecutionBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolRuntime for BackendToolRuntime {
    fn root(&self) -> &Path {
        self.backend.root()
    }

    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, ToolError> {
        self.backend
            .resolve_safe_path(rel)
            .map_err(|e| ToolError::Failed(e.to_string()))
    }

    async fn run_command(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
    ) -> Result<CommandOutput, ToolError> {
        self.backend
            .run_command(cmd, cwd, timeout_secs)
            .await
            .map_err(|e| ToolError::Failed(e.to_string()))
    }
}

/// Path-jailed backend operating directly on the user's repository.
/// Snapshots capture workspace files under `.athena/snapshots/<id>/` so rollback works
/// deterministically on both git and non-git directories.
pub struct LocalBackend {
    root: PathBuf,
}

impl LocalBackend {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let root = root.into().canonicalize()?;
        Ok(Self { root })
    }

    fn snapshots_dir(&self) -> PathBuf {
        self.root.join(".athena").join("snapshots")
    }
}

#[async_trait]
impl ExecutionBackend for LocalBackend {
    fn kind_name(&self) -> &str {
        "local"
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, CoreError> {
        resolve_safe_path(&self.root, rel).map_err(|e| match e {
            ToolError::PathEscape(msg) => CoreError::PathEscape(msg),
            other => CoreError::Tool(other),
        })
    }

    async fn run_command(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
    ) -> Result<CommandOutput, CoreError> {
        let work_dir = match cwd {
            Some(rel) => self.resolve_safe_path(rel)?,
            None => self.root.clone(),
        };
        execute_shell_command(&self.root, &work_dir, cmd, timeout_secs)
            .await
            .map_err(CoreError::Tool)
    }

    async fn snapshot(&self, label: &str) -> Result<String, CoreError> {
        let safe_label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let id = format!("{safe_label}-{}", &Uuid::new_v4().to_string()[..8]);
        let snap_dir = self.snapshots_dir().join(&id);
        let files_dir = snap_dir.join("files");
        std::fs::create_dir_all(&files_dir)?;

        let mut manifest = Vec::new();
        copy_workspace_files(&self.root, &self.root, &files_dir, &mut manifest)?;
        manifest.sort();
        std::fs::write(snap_dir.join("manifest.txt"), manifest.join("\n"))?;
        Ok(id)
    }

    async fn rollback(&self, snapshot_id: &str) -> Result<(), CoreError> {
        let snap_dir = self.snapshots_dir().join(snapshot_id);
        let files_dir = snap_dir.join("files");
        let manifest_path = snap_dir.join("manifest.txt");
        if !manifest_path.exists() {
            return Err(CoreError::Backend(format!(
                "snapshot not found: {snapshot_id}"
            )));
        }

        let manifest: std::collections::BTreeSet<String> = std::fs::read_to_string(&manifest_path)?
            .lines()
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect();

        // Remove files added after the snapshot.
        let mut current = Vec::new();
        collect_workspace_files(&self.root, &self.root, &mut current)?;
        for rel in current {
            if !manifest.contains(&rel) {
                let target = self.root.join(&rel);
                if target.is_file() {
                    let _ = std::fs::remove_file(target);
                }
            }
        }

        // Restore snapshot files.
        for rel in manifest {
            let src = files_dir.join(&rel);
            let dst = self.root.join(&rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(src, dst)?;
        }
        Ok(())
    }

    async fn export_diff(&self) -> Result<String, CoreError> {
        let output = Command::new("git")
            .args(["diff"])
            .current_dir(&self.root)
            .output()?;
        if !output.status.success() {
            return Ok(String::new());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Isolated temporary git worktree backend at `<repo>/.athena/worktrees/<session_id>`.
pub struct GitWorktreeBackend {
    repo_root: PathBuf,
    worktree_root: PathBuf,
    base_commit: String,
}

impl GitWorktreeBackend {
    pub fn create(repo_root: impl Into<PathBuf>, session_id: &str) -> Result<Self, CoreError> {
        let repo_root = repo_root.into().canonicalize()?;
        let base_out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo_root)
            .output()?;
        if !base_out.status.success() {
            return Err(CoreError::Backend(format!(
                "git worktree requires a repository with at least one commit: {}",
                String::from_utf8_lossy(&base_out.stderr).trim()
            )));
        }
        let base_commit = String::from_utf8_lossy(&base_out.stdout).trim().to_string();

        let worktree_root = repo_root.join(".athena").join("worktrees").join(session_id);
        if let Some(parent) = worktree_root.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let add_out = Command::new("git")
            .args([
                "worktree",
                "add",
                "--detach",
                &worktree_root.display().to_string(),
                &base_commit,
            ])
            .current_dir(&repo_root)
            .output()?;
        if !add_out.status.success() {
            return Err(CoreError::Backend(format!(
                "failed to create git worktree: {}",
                String::from_utf8_lossy(&add_out.stderr).trim()
            )));
        }

        let worktree_root = worktree_root.canonicalize()?;
        Ok(Self {
            repo_root,
            worktree_root,
            base_commit,
        })
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Removes the temporary worktree directory and git metadata cleanly.
    pub fn cleanup(&self) -> Result<(), CoreError> {
        let out = Command::new("git")
            .args([
                "worktree",
                "remove",
                "--force",
                &self.worktree_root.display().to_string(),
            ])
            .current_dir(&self.repo_root)
            .output()?;
        if !out.status.success() {
            return Err(CoreError::Backend(format!(
                "failed to remove git worktree: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Applies the worktree diff cleanly onto the main repository working tree.
    pub async fn apply_to_main(&self) -> Result<(), CoreError> {
        let diff = self.export_diff().await?;
        if diff.trim().is_empty() {
            return Ok(());
        }
        let patch_path = self.worktree_root.join(".athena_export.patch");
        std::fs::write(&patch_path, &diff)?;
        let out = Command::new("git")
            .args(["apply", &patch_path.display().to_string()])
            .current_dir(&self.repo_root)
            .output()?;
        let _ = std::fs::remove_file(&patch_path);
        if !out.status.success() {
            return Err(CoreError::Backend(format!(
                "failed to apply worktree diff: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl ExecutionBackend for GitWorktreeBackend {
    fn kind_name(&self) -> &str {
        "git_worktree"
    }

    fn root(&self) -> &Path {
        &self.worktree_root
    }

    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, CoreError> {
        resolve_safe_path(&self.worktree_root, rel).map_err(|e| match e {
            ToolError::PathEscape(msg) => CoreError::PathEscape(msg),
            other => CoreError::Tool(other),
        })
    }

    async fn run_command(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        timeout_secs: u64,
    ) -> Result<CommandOutput, CoreError> {
        let work_dir = match cwd {
            Some(rel) => self.resolve_safe_path(rel)?,
            None => self.worktree_root.clone(),
        };
        execute_shell_command(&self.worktree_root, &work_dir, cmd, timeout_secs)
            .await
            .map_err(CoreError::Tool)
    }

    async fn snapshot(&self, _label: &str) -> Result<String, CoreError> {
        let out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&self.worktree_root)
            .output()?;
        if !out.status.success() {
            return Ok(self.base_commit.clone());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    async fn rollback(&self, snapshot_id: &str) -> Result<(), CoreError> {
        let reset = Command::new("git")
            .args(["reset", "--hard", snapshot_id])
            .current_dir(&self.worktree_root)
            .output()?;
        if !reset.status.success() {
            return Err(CoreError::Backend(format!(
                "git reset failed: {}",
                String::from_utf8_lossy(&reset.stderr).trim()
            )));
        }
        let clean = Command::new("git")
            .args(["clean", "-fd"])
            .current_dir(&self.worktree_root)
            .output()?;
        if !clean.status.success() {
            return Err(CoreError::Backend(format!(
                "git clean failed: {}",
                String::from_utf8_lossy(&clean.stderr).trim()
            )));
        }
        Ok(())
    }

    async fn export_diff(&self) -> Result<String, CoreError> {
        let out = Command::new("git")
            .args(["diff", &self.base_commit])
            .current_dir(&self.worktree_root)
            .output()?;
        if !out.status.success() {
            return Err(CoreError::Backend(format!(
                "git diff failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".athena" | "target" | "node_modules" | ".venv" | "__pycache__"
    )
}

fn copy_workspace_files(
    root: &Path,
    dir: &Path,
    files_dst: &Path,
    manifest: &mut Vec<String>,
) -> Result<(), CoreError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if should_skip_dir(&entry.file_name().to_string_lossy()) {
                continue;
            }
            copy_workspace_files(root, &path, files_dst, manifest)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            let rel_str = rel.display().to_string();
            let dst = files_dst.join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&path, dst)?;
            manifest.push(rel_str);
        }
    }
    Ok(())
}

fn collect_workspace_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<String>,
) -> Result<(), CoreError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if should_skip_dir(&entry.file_name().to_string_lossy()) {
                continue;
            }
            collect_workspace_files(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            out.push(rel.display().to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn local_backend_snapshot_and_rollback_restores_and_removes() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.txt"), "original\n").expect("write a");
        let backend = LocalBackend::new(dir.path()).expect("backend");

        let snap = backend.snapshot("before").await.expect("snap");
        fs::write(dir.path().join("a.txt"), "mutated\n").expect("mutate a");
        fs::write(dir.path().join("b.txt"), "created\n").expect("create b");

        backend.rollback(&snap).await.expect("rollback");
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).expect("read a"),
            "original\n"
        );
        assert!(!dir.path().join("b.txt").exists());
    }

    #[tokio::test]
    async fn git_worktree_isolates_edits_exports_diff_and_cleans_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .expect("git init");
        Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(root)
            .status()
            .expect("git email");
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(root)
            .status()
            .expect("git name");
        fs::write(root.join("hello.txt"), "hello\n").expect("write");
        Command::new("git")
            .args(["add", "."])
            .current_dir(root)
            .status()
            .expect("git add");
        Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(root)
            .status()
            .expect("git commit");

        let wt = GitWorktreeBackend::create(root, "sess-wt-1").expect("worktree");
        let snap = wt.snapshot("start").await.expect("snap");

        // Edit only inside worktree
        fs::write(wt.root().join("hello.txt"), "world\n").expect("edit wt");
        fs::write(wt.root().join("extra.txt"), "temp\n").expect("extra wt");

        // Main repo stays untouched
        assert_eq!(
            fs::read_to_string(root.join("hello.txt")).expect("read main"),
            "hello\n"
        );
        let diff = wt.export_diff().await.expect("diff");
        assert!(diff.contains("-hello"));
        assert!(diff.contains("+world"));

        wt.rollback(&snap).await.expect("rollback");
        assert_eq!(
            fs::read_to_string(wt.root().join("hello.txt")).expect("read wt"),
            "hello\n"
        );
        assert!(!wt.root().join("extra.txt").exists());

        let wt_path = wt.root().to_path_buf();
        wt.cleanup().expect("cleanup");
        assert!(!wt_path.exists());
    }
}
