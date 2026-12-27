use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

const DEFAULT_TIMEOUT_SECS: u64 = 60;

pub struct BashTool;

#[async_trait]
impl ToolPlugin for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Run a shell command inside the workspace root with timeout and normalized PATH/PYTHONPATH. Working directory does not persist across calls."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command to execute" },
                "cwd": { "type": "string", "description": "Optional workspace-relative working directory" },
                "timeout_secs": { "type": "integer", "default": 60, "description": "Command timeout in seconds (max 300)" }
            },
            "required": ["command"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let cmd = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required string `command`".into()))?;
        let cwd = args.get("cwd").and_then(Value::as_str);
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_SECS);

        let output = ctx.runtime.run_command(cmd, cwd, timeout_secs).await?;
        let mut text = output.combined();
        if output.timed_out {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("[timed out after {timeout_secs}s]"));
            return Ok(ToolOutput::err(text));
        }
        if output.exit_code != 0 {
            if text.is_empty() {
                text = format!("[exit code {}]", output.exit_code);
            } else {
                text.push_str(&format!("\n[exit code {}]", output.exit_code));
            }
            return Ok(ToolOutput::err(text));
        }
        if text.is_empty() {
            text = "(no output)".to_string();
        }
        Ok(ToolOutput::ok(text))
    }
}
