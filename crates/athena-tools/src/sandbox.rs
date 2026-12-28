use std::collections::BTreeMap;

use async_trait::async_trait;
use athena_sandbox::{SandboxManager, run_ephemeral};
use athena_types::{SandboxLanguage, SandboxRunRequest};
use serde_json::{Value, json};

use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

/// Runs throwaway code/commands in a disposable isolated sandbox (`network = false` default).
/// Leaves zero files in the real workspace.
pub struct SandboxRunTool;

#[async_trait]
impl ToolPlugin for SandboxRunTool {
    fn name(&self) -> &str {
        "sandbox_run"
    }

    fn description(&self) -> &str {
        "Execute throwaway code or commands in an isolated disposable sandbox (leaves zero files in the workspace). Network is disabled by default; enabling network requires confirmation."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "language": {
                    "type": "string",
                    "enum": ["rust", "python", "ts", "js", "c", "go", "bash"],
                    "description": "Language/runtime for the experiment"
                },
                "code": {
                    "type": "string",
                    "description": "Source code written to the default entrypoint (e.g. main.py, main.c, main.ts)"
                },
                "files": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "Optional additional relative files to create in the sandbox"
                },
                "command": {
                    "type": "string",
                    "description": "Optional custom command overriding the language default"
                },
                "network": {
                    "type": "boolean",
                    "description": "Enable outbound network access (default false; requires HITL confirmation when true)"
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 300,
                    "description": "Optional timeout override in seconds"
                }
            },
            "required": ["language"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let lang_val = args
            .get("language")
            .cloned()
            .ok_or_else(|| ToolError::InvalidArgs("missing required `language` argument".into()))?;
        let language: SandboxLanguage = serde_json::from_value(lang_val)
            .map_err(|e| ToolError::InvalidArgs(format!("invalid `language`: {e}")))?;
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let files = parse_string_map(args.get("files"))?;
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .map(String::from);
        let network = args
            .get("network")
            .and_then(Value::as_bool)
            .unwrap_or(ctx.sandbox_config.default_network);
        let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64);

        let req = SandboxRunRequest {
            language,
            code,
            files,
            command,
            network,
            timeout_secs,
            memory_mb: None,
        };

        let res = run_ephemeral(ctx.runtime.root(), &ctx.sandbox_config, &req)
            .await
            .map_err(|e| ToolError::Failed(e.to_string()))?;

        let formatted = format_exec_result(&res);
        if res.timed_out {
            Ok(ToolOutput::err(formatted))
        } else {
            Ok(ToolOutput::ok(formatted))
        }
    }
}

/// Forks the current git repo into an isolated worktree sandbox for risky experiments.
pub struct SandboxForkTool;

#[async_trait]
impl ToolPlugin for SandboxForkTool {
    fn name(&self) -> &str {
        "sandbox_fork"
    }

    fn description(&self) -> &str {
        "Fork the current git repository into an isolated worktree sandbox to test risky refactors or hypotheses safely. Optionally writes files and runs a command inside the fork."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "label": { "type": "string", "description": "Short label for this experiment" },
                "files": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "Optional relative file writes applied inside the forked sandbox"
                },
                "command": { "type": "string", "description": "Optional command to run inside the forked sandbox" },
                "network": { "type": "boolean", "description": "Enable outbound network access (default false)" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let label = args.get("label").and_then(Value::as_str);
        let files = parse_string_map(args.get("files"))?;
        let command = args.get("command").and_then(Value::as_str);
        let network = args
            .get("network")
            .and_then(Value::as_bool)
            .unwrap_or(ctx.sandbox_config.default_network);

        let mgr = SandboxManager::new(ctx.runtime.root());
        let info = mgr
            .fork(label)
            .map_err(|e| ToolError::Failed(e.to_string()))?;

        if !files.is_empty() {
            mgr.write_files(&info.id, &files)
                .map_err(|e| ToolError::Failed(e.to_string()))?;
        }

        let mut out = format!("Created sandbox `{}` at `{}`", info.id, info.path.display());
        if let Some(lbl) = info.label {
            out.push_str(&format!(" ({lbl})"));
        }
        out.push('.');

        if let Some(cmd) = command.filter(|s| !s.trim().is_empty()) {
            let res = mgr
                .exec(&info.id, cmd, network, &ctx.sandbox_config)
                .await
                .map_err(|e| ToolError::Failed(e.to_string()))?;
            out.push_str("\n\n");
            out.push_str(&format_exec_result(&res));
        }

        Ok(ToolOutput::ok(out))
    }
}

/// Inspects the unified diff (and optionally runs a verifier command) inside a forked sandbox.
pub struct SandboxDiffTool;

#[async_trait]
impl ToolPlugin for SandboxDiffTool {
    fn name(&self) -> &str {
        "sandbox_diff"
    }

    fn description(&self) -> &str {
        "Inspect the unified diff of a forked sandbox worktree (optionally running a test/verify command inside it first)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "sandbox_id": { "type": "string", "description": "ID returned by sandbox_fork" },
                "command": { "type": "string", "description": "Optional command to run inside the sandbox before diffing" },
                "network": { "type": "boolean", "description": "Enable outbound network access for optional command (default false)" }
            },
            "required": ["sandbox_id"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let id = args
            .get("sandbox_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required `sandbox_id`".into()))?;
        let mgr = SandboxManager::new(ctx.runtime.root());

        let mut out = String::new();
        if let Some(cmd) = args
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let network = args
                .get("network")
                .and_then(Value::as_bool)
                .unwrap_or(ctx.sandbox_config.default_network);
            let res = mgr
                .exec(id, cmd, network, &ctx.sandbox_config)
                .await
                .map_err(|e| ToolError::Failed(e.to_string()))?;
            out.push_str(&format_exec_result(&res));
            out.push_str("\n\n");
        }

        let diff = mgr.diff(id).map_err(|e| ToolError::Failed(e.to_string()))?;
        if diff.trim().is_empty() {
            out.push_str(&format!("Sandbox `{id}` has no uncommitted changes."));
        } else {
            out.push_str(&format!("```diff\n{diff}\n```"));
        }
        Ok(ToolOutput::ok(out))
    }
}

/// Promotes a verified forked sandbox diff cleanly back into the real workspace (Tier 1 HITL).
pub struct SandboxPromoteTool;

#[async_trait]
impl ToolPlugin for SandboxPromoteTool {
    fn name(&self) -> &str {
        "sandbox_promote"
    }

    fn description(&self) -> &str {
        "Apply verified changes from a forked sandbox back into the real workspace and remove the sandbox. If `verify_command` is supplied, refuses promotion unless it exits 0."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "sandbox_id": { "type": "string", "description": "ID returned by sandbox_fork" },
                "verify_command": { "type": "string", "description": "Optional verification command that must pass before promoting" }
            },
            "required": ["sandbox_id"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let id = args
            .get("sandbox_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required `sandbox_id`".into()))?;
        let mgr = SandboxManager::new(ctx.runtime.root());

        if let Some(cmd) = args
            .get("verify_command")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let res = mgr
                .exec(id, cmd, false, &ctx.sandbox_config)
                .await
                .map_err(|e| ToolError::Failed(e.to_string()))?;
            if res.timed_out || res.exit_code != 0 {
                return Ok(ToolOutput::err(format!(
                    "Refusing to promote sandbox `{id}`: verify_command failed.\n\n{}",
                    format_exec_result(&res)
                )));
            }
        }

        let promoted = mgr
            .promote(id)
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        let summary = if promoted.diffs.is_empty() {
            format!("Sandbox `{id}` had no changes to promote; sandbox removed.")
        } else {
            let paths: Vec<&str> = promoted.diffs.iter().map(|d| d.path.as_str()).collect();
            format!(
                "Promoted sandbox `{id}` ({} file(s): {}) and removed sandbox.",
                promoted.diffs.len(),
                paths.join(", ")
            )
        };
        Ok(ToolOutput {
            content: summary,
            is_error: false,
            diffs: promoted.diffs,
            attachments: Vec::new(),
        })
    }
}

/// Discards a forked sandbox worktree without modifying the real workspace.
pub struct SandboxDiscardTool;

#[async_trait]
impl ToolPlugin for SandboxDiscardTool {
    fn name(&self) -> &str {
        "sandbox_discard"
    }

    fn description(&self) -> &str {
        "Discard a forked sandbox worktree and leave the real workspace untouched."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "sandbox_id": { "type": "string", "description": "ID returned by sandbox_fork" }
            },
            "required": ["sandbox_id"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let id = args
            .get("sandbox_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required `sandbox_id`".into()))?;
        let mgr = SandboxManager::new(ctx.runtime.root());
        mgr.discard(id)
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        Ok(ToolOutput::ok(format!(
            "Discarded sandbox `{id}`; workspace untouched."
        )))
    }
}

fn parse_string_map(val: Option<&Value>) -> Result<BTreeMap<String, String>, ToolError> {
    let Some(v) = val else {
        return Ok(BTreeMap::new());
    };
    let Some(obj) = v.as_object() else {
        return Err(ToolError::InvalidArgs("`files` must be an object".into()));
    };
    let mut out = BTreeMap::new();
    for (k, fv) in obj {
        let Some(s) = fv.as_str() else {
            return Err(ToolError::InvalidArgs(format!(
                "file content for `{k}` must be a string"
            )));
        };
        out.insert(k.clone(), s.to_string());
    }
    Ok(out)
}

fn format_exec_result(res: &athena_types::SandboxExecResult) -> String {
    let status = if res.timed_out {
        "timed_out".to_string()
    } else {
        format!("exit={}", res.exit_code)
    };
    let mut out = format!(
        "[sandbox: {} | {} | {}ms]",
        res.provider_used, status, res.duration_ms
    );
    if !res.stdout.trim().is_empty() {
        out.push_str("\nstdout:\n");
        out.push_str(res.stdout.trim_end());
    }
    if !res.stderr.trim().is_empty() {
        out.push_str("\nstderr:\n");
        out.push_str(res.stderr.trim_end());
    }
    out
}
