use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use athena_types::{ProposedDiff, SandboxConfig, SandboxExecResult, SandboxInfo, SandboxKind};
use chrono::Utc;
use uuid::Uuid;

use crate::SandboxError;
use crate::runner::{resolve_provider, safe_sandbox_rel_path};

/// Result returned when promoting a verified forked sandbox back into the real workspace.
#[derive(Debug, Clone)]
pub struct PromoteResult {
    pub sandbox_id: String,
    pub unified_diff: String,
    pub diffs: Vec<ProposedDiff>,
}

/// Manages disposable `git worktree` experiment sandboxes at `<repo>/.athena/sandboxes/<id>/`.
/// Sidecar metadata (`<id>.meta.json`) is stored outside the worktree so worktree diffs stay clean.
#[derive(Debug, Clone)]
pub struct SandboxManager {
    repo_root: PathBuf,
}

impl SandboxManager {
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
        }
    }

    pub fn sandboxes_dir(&self) -> PathBuf {
        self.repo_root.join(".athena").join("sandboxes")
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.sandboxes_dir().join(format!("{id}.meta.json"))
    }

    fn worktree_path(&self, id: &str) -> PathBuf {
        self.sandboxes_dir().join(id)
    }

    /// Creates an isolated detached `git worktree` reflecting `HEAD` plus any uncommitted
    /// tracked edits in the current workspace.
    pub fn fork(&self, label: Option<&str>) -> Result<SandboxInfo, SandboxError> {
        let base_out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&self.repo_root)
            .output()?;
        if !base_out.status.success() {
            return Err(SandboxError::Git(format!(
                "sandbox_fork requires a git repository with at least one commit: {}",
                String::from_utf8_lossy(&base_out.stderr).trim()
            )));
        }
        let base_commit = String::from_utf8_lossy(&base_out.stdout).trim().to_string();

        let id = format!("sb-{}", &Uuid::new_v4().to_string()[..8]);
        let dir = self.sandboxes_dir();
        std::fs::create_dir_all(&dir)?;
        let wt_path = self.worktree_path(&id);

        let add_out = Command::new("git")
            .args([
                "worktree",
                "add",
                "--detach",
                &wt_path.display().to_string(),
                &base_commit,
            ])
            .current_dir(&self.repo_root)
            .output()?;
        if !add_out.status.success() {
            return Err(SandboxError::Git(format!(
                "failed to create sandbox worktree: {}",
                String::from_utf8_lossy(&add_out.stderr).trim()
            )));
        }

        // Propagate current uncommitted workspace diff into the forked sandbox if any.
        if let Ok(diff_out) = Command::new("git")
            .args(["diff", "HEAD"])
            .current_dir(&self.repo_root)
            .output()
            && diff_out.status.success()
            && !diff_out.stdout.is_empty()
        {
            let patch_path = dir.join(format!("{id}.seed.patch"));
            if std::fs::write(&patch_path, &diff_out.stdout).is_ok() {
                let _ = Command::new("git")
                    .args(["apply", &patch_path.display().to_string()])
                    .current_dir(&wt_path)
                    .output();
                let _ = std::fs::remove_file(&patch_path);
            }
        }

        let canon_wt = wt_path.canonicalize().unwrap_or(wt_path);
        let info = SandboxInfo {
            id: id.clone(),
            kind: SandboxKind::GitWorktree,
            path: canon_wt,
            base_commit: Some(base_commit),
            label: label.map(String::from),
            created_at: Utc::now(),
        };
        std::fs::write(self.meta_path(&id), serde_json::to_string_pretty(&info)?)?;
        Ok(info)
    }

    /// Writes files safely inside a forked sandbox worktree.
    pub fn write_files(
        &self,
        id: &str,
        files: &BTreeMap<String, String>,
    ) -> Result<(), SandboxError> {
        validate_sandbox_id(id)?;
        let wt = self.worktree_path(id);
        if !wt.is_dir() {
            return Err(SandboxError::NotFound(format!("sandbox `{id}` not found")));
        }
        for (rel, content) in files {
            let target = safe_sandbox_rel_path(&wt, rel)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(target, content)?;
        }
        Ok(())
    }

    /// Executes a shell command inside the forked sandbox worktree via the configured provider.
    pub async fn exec(
        &self,
        id: &str,
        command: &str,
        network: bool,
        cfg: &SandboxConfig,
    ) -> Result<SandboxExecResult, SandboxError> {
        validate_sandbox_id(id)?;
        let wt = self.worktree_path(id);
        if !wt.is_dir() {
            return Err(SandboxError::NotFound(format!("sandbox `{id}` not found")));
        }
        let provider = resolve_provider(cfg);
        provider
            .exec(&wt, command, network, cfg.timeout_secs, cfg.memory_mb)
            .await
    }

    /// Computes a unified diff (including newly added files) relative to the fork's `HEAD`.
    pub fn diff(&self, id: &str) -> Result<String, SandboxError> {
        validate_sandbox_id(id)?;
        let wt = self.worktree_path(id);
        if !wt.is_dir() {
            return Err(SandboxError::NotFound(format!("sandbox `{id}` not found")));
        }
        // Intent-to-add so newly created files appear in standard unified diff output.
        let _ = Command::new("git")
            .args(["add", "-N", "."])
            .current_dir(&wt)
            .output();
        let out = Command::new("git")
            .args(["diff", "HEAD"])
            .current_dir(&wt)
            .output()?;
        if !out.status.success() {
            return Err(SandboxError::Git(format!(
                "git diff failed in sandbox `{id}`: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Applies the sandbox's unified diff onto the real workspace (after `git apply --check`)
    /// and cleans up the sandbox worktree.
    pub fn promote(&self, id: &str) -> Result<PromoteResult, SandboxError> {
        validate_sandbox_id(id)?;
        let unified_diff = self.diff(id)?;
        let diffs = parse_unified_diffs(&unified_diff);

        if !unified_diff.trim().is_empty() {
            let patch_path = self.sandboxes_dir().join(format!("{id}.promote.patch"));
            std::fs::write(&patch_path, &unified_diff)?;
            let patch_str = patch_path.display().to_string();

            let check = Command::new("git")
                .args(["apply", "--check", &patch_str])
                .current_dir(&self.repo_root)
                .output()?;
            if !check.status.success() {
                let _ = std::fs::remove_file(&patch_path);
                return Err(SandboxError::Git(format!(
                    "sandbox patch failed clean-apply check: {}",
                    String::from_utf8_lossy(&check.stderr).trim()
                )));
            }

            let apply = Command::new("git")
                .args(["apply", &patch_str])
                .current_dir(&self.repo_root)
                .output()?;
            let _ = std::fs::remove_file(&patch_path);
            if !apply.status.success() {
                return Err(SandboxError::Git(format!(
                    "failed to apply sandbox patch: {}",
                    String::from_utf8_lossy(&apply.stderr).trim()
                )));
            }
        }

        self.discard(id)?;
        Ok(PromoteResult {
            sandbox_id: id.to_string(),
            unified_diff,
            diffs,
        })
    }

    /// Discards the sandbox worktree and metadata cleanly without touching the real workspace.
    pub fn discard(&self, id: &str) -> Result<(), SandboxError> {
        validate_sandbox_id(id)?;
        let wt = self.worktree_path(id);
        let meta = self.meta_path(id);

        if wt.exists() {
            let rm_out = Command::new("git")
                .args(["worktree", "remove", "--force", &wt.display().to_string()])
                .current_dir(&self.repo_root)
                .output();
            if !rm_out.is_ok_and(|o| o.status.success()) {
                let _ = std::fs::remove_dir_all(&wt);
                let _ = Command::new("git")
                    .args(["worktree", "prune"])
                    .current_dir(&self.repo_root)
                    .output();
            }
        }
        if meta.exists() {
            let _ = std::fs::remove_file(&meta);
        }
        Ok(())
    }

    /// Lists all active worktree sandboxes tracked in `.athena/sandboxes/`.
    pub fn list(&self) -> Vec<SandboxInfo> {
        let dir = self.sandboxes_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".meta.json"))
                && let Ok(raw) = std::fs::read_to_string(&p)
                && let Ok(info) = serde_json::from_str::<SandboxInfo>(&raw)
            {
                out.push(info);
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        out
    }

    /// Removes all tracked sandboxes and returns how many were cleaned.
    pub fn clean_all(&self) -> usize {
        let items = self.list();
        let mut count = 0usize;
        for info in items {
            if self.discard(&info.id).is_ok() {
                count += 1;
            }
        }
        count
    }
}

pub fn validate_sandbox_id(id: &str) -> Result<(), SandboxError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(SandboxError::InvalidId(format!(
            "invalid sandbox id `{id}`"
        )));
    }
    Ok(())
}

/// Splits a multi-file git unified diff into per-file `ProposedDiff` entries.
pub fn parse_unified_diffs(unified: &str) -> Vec<ProposedDiff> {
    let mut diffs = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_buf = String::new();
    let mut added = 0usize;
    let mut removed = 0usize;

    let flush = |diffs: &mut Vec<ProposedDiff>,
                 path: &mut Option<String>,
                 buf: &mut String,
                 a: &mut usize,
                 r: &mut usize| {
        if let Some(p) = path.take() {
            diffs.push(ProposedDiff {
                path: p,
                unified_diff: std::mem::take(buf),
                added: *a,
                removed: *r,
            });
            *a = 0;
            *r = 0;
        }
    };

    for line in unified.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(
                &mut diffs,
                &mut current_path,
                &mut current_buf,
                &mut added,
                &mut removed,
            );
            let path = rest
                .split_whitespace()
                .nth(1)
                .map(|b| b.strip_prefix("b/").unwrap_or(b).to_string())
                .unwrap_or_else(|| "unknown".to_string());
            current_path = Some(path);
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
        if current_path.is_some() {
            current_buf.push_str(line);
        }
    }
    flush(
        &mut diffs,
        &mut current_path,
        &mut current_buf,
        &mut added,
        &mut removed,
    );
    diffs
}

/// Convenience helper checking whether `sandbox_dir` exists on disk.
pub fn sandbox_exists(workspace_root: &Path, id: &str) -> bool {
    validate_sandbox_id(id).is_ok()
        && workspace_root
            .join(".athena")
            .join("sandboxes")
            .join(id)
            .is_dir()
}
