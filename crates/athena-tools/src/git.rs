use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

pub struct GitStatusTool;

#[async_trait]
impl ToolPlugin for GitStatusTool {
    fn name(&self) -> &str {
        "git_status"
    }

    fn description(&self) -> &str {
        "Show concise git status for the workspace."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, _args: Value) -> Result<ToolOutput, ToolError> {
        let out = ctx
            .runtime
            .run_command("git status --porcelain -- .", None, 15)
            .await?;
        if out.exit_code != 0 {
            return Ok(ToolOutput::err(out.combined()));
        }
        let filtered: Vec<&str> = out
            .stdout
            .lines()
            .filter(|line| {
                // Strip the 3-char porcelain status prefix (e.g. " M ", "?? ")
                let path_part = if line.len() > 3 { &line[3..] } else { line };
                let candidate = path_part
                    .split(" -> ")
                    .next()
                    .unwrap_or(path_part)
                    .trim_matches('"');
                !candidate.starts_with("../") && candidate != ".."
            })
            .collect();
        Ok(ToolOutput::ok(if filtered.is_empty() {
            "Clean working tree.".to_string()
        } else {
            filtered.join("\n")
        }))
    }
}

pub struct GitDiffTool;

#[async_trait]
impl ToolPlugin for GitDiffTool {
    fn name(&self) -> &str {
        "git_diff"
    }

    fn description(&self) -> &str {
        "Show git diff (optionally staged or filtered to a path)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "staged": { "type": "boolean", "default": false },
                "path": { "type": "string", "description": "Optional workspace-relative path" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
        let path = args.get("path").and_then(Value::as_str);

        let mut cmd = String::from("git diff");
        if staged {
            cmd.push_str(" --staged");
        }
        if let Some(rel) = path {
            let _ = ctx.runtime.resolve_safe_path(rel)?;
            let escaped = rel.replace('\'', "'\\''");
            cmd.push_str(&format!(" -- '{escaped}'"));
        }

        let out = ctx.runtime.run_command(&cmd, None, 20).await?;
        if out.exit_code != 0 {
            return Ok(ToolOutput::err(out.combined()));
        }
        let text = out.combined();
        Ok(ToolOutput::ok(if text.trim().is_empty() {
            "No diff.".to_string()
        } else {
            text
        }))
    }
}
