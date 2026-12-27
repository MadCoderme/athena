use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use athena_types::{ExtensionHookSpec, ExtensionPermissions, HookEvent};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5_000;

/// Single registered lifecycle hook belonging to an enabled extension.
#[derive(Debug, Clone)]
pub struct RegisteredHook {
    pub ext_id: String,
    pub ext_root: PathBuf,
    pub spec: ExtensionHookSpec,
    pub permissions: ExtensionPermissions,
}

/// Structured outcome parsed from a hook's stdout JSON (or exit code).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookOutcome {
    #[serde(default = "default_true")]
    pub allow: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub annotation: Option<String>,
}

fn default_true() -> bool {
    true
}

impl HookOutcome {
    pub fn allowed() -> Self {
        Self {
            allow: true,
            reason: None,
            annotation: None,
        }
    }
}

/// Executes registered extension lifecycle hooks with strict timeouts and JSON stdin/stdout.
#[derive(Debug, Clone, Default)]
pub struct HookRunner {
    hooks: Vec<RegisteredHook>,
}

impl HookRunner {
    pub fn new(hooks: Vec<RegisteredHook>) -> Self {
        Self { hooks }
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    pub fn merged(&self, other: &HookRunner) -> HookRunner {
        let mut combined = self.hooks.clone();
        combined.extend(other.hooks.clone());
        HookRunner { hooks: combined }
    }

    pub async fn run_pre_tool(
        &self,
        workspace_root: &Path,
        tool_name: &str,
        args: &Value,
    ) -> HookOutcome {
        let payload = json!({
            "event": HookEvent::PreTool.as_str(),
            "workspace": workspace_root.display().to_string(),
            "tool": tool_name,
            "args": args,
        });
        self.dispatch(HookEvent::PreTool, workspace_root, &payload, true)
            .await
    }

    pub async fn run_post_tool(
        &self,
        workspace_root: &Path,
        tool_name: &str,
        output: &str,
        is_error: bool,
    ) -> Vec<String> {
        let payload = json!({
            "event": HookEvent::PostTool.as_str(),
            "workspace": workspace_root.display().to_string(),
            "tool": tool_name,
            "is_error": is_error,
            "output": truncate_for_hook(output, 4_000),
        });
        let outcome = self
            .dispatch(HookEvent::PostTool, workspace_root, &payload, false)
            .await;
        outcome.annotation.into_iter().collect()
    }

    pub async fn run_post_edit(
        &self,
        workspace_root: &Path,
        path: &str,
        tool_name: &str,
    ) -> Vec<String> {
        let payload = json!({
            "event": HookEvent::PostEdit.as_str(),
            "workspace": workspace_root.display().to_string(),
            "path": path,
            "tool": tool_name,
        });
        let outcome = self
            .dispatch(HookEvent::PostEdit, workspace_root, &payload, false)
            .await;
        outcome.annotation.into_iter().collect()
    }

    pub async fn run_post_verify(
        &self,
        workspace_root: &Path,
        command: &str,
        passed: bool,
        output: &str,
    ) -> Vec<String> {
        let payload = json!({
            "event": HookEvent::PostVerify.as_str(),
            "workspace": workspace_root.display().to_string(),
            "command": command,
            "passed": passed,
            "output": truncate_for_hook(output, 4_000),
        });
        let outcome = self
            .dispatch(HookEvent::PostVerify, workspace_root, &payload, false)
            .await;
        outcome.annotation.into_iter().collect()
    }

    pub async fn run_on_compact(
        &self,
        workspace_root: &Path,
        before_tokens: u64,
        after_tokens: u64,
    ) -> Vec<String> {
        let payload = json!({
            "event": HookEvent::OnCompact.as_str(),
            "workspace": workspace_root.display().to_string(),
            "before_tokens": before_tokens,
            "after_tokens": after_tokens,
        });
        let outcome = self
            .dispatch(HookEvent::OnCompact, workspace_root, &payload, false)
            .await;
        outcome.annotation.into_iter().collect()
    }

    async fn dispatch(
        &self,
        event: HookEvent,
        workspace_root: &Path,
        payload: &Value,
        blocking: bool,
    ) -> HookOutcome {
        let mut annotations = Vec::new();
        for hook in self.hooks.iter().filter(|h| h.spec.event == event) {
            let outcome = run_single_hook(hook, workspace_root, payload, blocking).await;
            if blocking && !outcome.allow {
                return outcome;
            }
            if let Some(note) = outcome.annotation.filter(|s| !s.trim().is_empty()) {
                annotations.push(note);
            }
        }
        HookOutcome {
            allow: true,
            reason: None,
            annotation: if annotations.is_empty() {
                None
            } else {
                Some(annotations.join("\n"))
            },
        }
    }
}

async fn run_single_hook(
    hook: &RegisteredHook,
    workspace_root: &Path,
    payload: &Value,
    blocking: bool,
) -> HookOutcome {
    let Some((raw_bin, args)) = hook.spec.command.split_first() else {
        return HookOutcome::allowed();
    };

    // Resolve relative script paths inside the extension directory.
    let bin = if raw_bin.contains('/') && !raw_bin.starts_with('/') {
        let candidate = hook.ext_root.join(raw_bin);
        if candidate.is_file() {
            candidate.display().to_string()
        } else {
            raw_bin.clone()
        }
    } else {
        raw_bin.clone()
    };

    let timeout = Duration::from_millis(
        hook.spec
            .timeout_ms
            .unwrap_or(DEFAULT_HOOK_TIMEOUT_MS)
            .clamp(100, 30_000),
    );

    let mut cmd = Command::new(&bin);
    cmd.args(args)
        .current_dir(workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    cmd.env_clear();
    for safe_key in ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"] {
        if let Ok(val) = std::env::var(safe_key) {
            cmd.env(safe_key, val);
        }
    }
    for key in &hook.permissions.env {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return HookOutcome {
                allow: !blocking,
                reason: Some(format!(
                    "Hook `{}` ({}) failed to spawn: {e}",
                    hook.ext_id, bin
                )),
                annotation: None,
            };
        }
    };

    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let payload_bytes = format!("{payload}\n").into_bytes();

    let run_fut = async {
        if let Some(mut s) = stdin.take() {
            let _ = s.write_all(&payload_bytes).await;
            let _ = s.flush().await;
            drop(s);
        }
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        if let Some(ref mut o) = stdout {
            let _ = o.read_to_end(&mut out_buf).await;
        }
        if let Some(ref mut e) = stderr {
            let _ = e.read_to_end(&mut err_buf).await;
        }
        let status = child.wait().await;
        (status, out_buf, err_buf)
    };

    let (status, out_buf, err_buf) = match tokio::time::timeout(timeout, run_fut).await {
        Ok(r) => r,
        Err(_) => {
            let _ = child.kill().await;
            return HookOutcome {
                allow: !blocking,
                reason: Some(format!(
                    "Hook `{}` timed out after {}ms",
                    hook.ext_id,
                    timeout.as_millis()
                )),
                annotation: None,
            };
        }
    };

    let out_str = String::from_utf8_lossy(&out_buf).trim().to_string();
    let err_str = String::from_utf8_lossy(&err_buf).trim().to_string();

    if let Ok(parsed) = serde_json::from_str::<HookOutcome>(&out_str) {
        return parsed;
    }

    let ok = status.is_ok_and(|s| s.success());
    if !ok {
        return HookOutcome {
            allow: !blocking,
            reason: Some(if err_str.is_empty() {
                format!("Hook `{}` exited non-zero", hook.ext_id)
            } else {
                format!("Hook `{}`: {err_str}", hook.ext_id)
            }),
            annotation: None,
        };
    }

    HookOutcome {
        allow: true,
        reason: None,
        annotation: (!out_str.is_empty()).then_some(out_str),
    }
}

fn truncate_for_hook(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}
