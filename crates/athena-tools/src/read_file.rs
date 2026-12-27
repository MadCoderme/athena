use async_trait::async_trait;
use serde_json::{Value, json};

use crate::path_jail::display_rel_path;
use crate::sensitive::{is_sensitive_path, sensitive_block_message};
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

const MAX_LINES: usize = 400;
const MAX_CHARS: usize = 24_000;

pub struct ReadFileTool;

#[async_trait]
impl ToolPlugin for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a file inside the workspace with 1-based line numbers. Prefer specifying start_line/end_line for large files."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" },
                "start_line": { "type": "integer", "description": "1-based starting line (inclusive)" },
                "end_line": { "type": "integer", "description": "1-based ending line (inclusive)" }
            },
            "required": ["path"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let rel_path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required string `path`".into()))?;
        let path = ctx.runtime.resolve_safe_path(rel_path)?;
        if is_sensitive_path(std::path::Path::new(rel_path)) || is_sensitive_path(&path) {
            return Ok(ToolOutput::err(sensitive_block_message(rel_path)));
        }

        let display_path = display_rel_path(ctx.runtime.root(), &path, rel_path);
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ToolOutput::err(format!("File not found: {display_path}")));
            }
            Err(e) => return Err(ToolError::Io(e)),
        };

        ctx.record_file_hash(&path, content.as_bytes());

        let lines: Vec<&str> = content.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return Ok(ToolOutput::ok(format!("{display_path} (empty file)")));
        }

        let start = args
            .get("start_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(1)
            .max(1);
        let requested_end = args
            .get("end_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(total_lines)
            .min(total_lines);

        if start > total_lines {
            return Ok(ToolOutput::err(format!(
                "start_line {start} exceeds file length ({total_lines} lines)"
            )));
        }

        let mut out =
            format!("{display_path} (lines {start}..={requested_end} of {total_lines})\n");
        let mut emitted = 0usize;
        let mut truncated = false;

        for (idx, line) in lines.iter().enumerate().take(requested_end).skip(start - 1) {
            if emitted >= MAX_LINES {
                truncated = true;
                break;
            }
            let formatted = format!("{:>4} | {line}\n", idx + 1);
            if out.len() + formatted.len() > MAX_CHARS {
                truncated = true;
                break;
            }
            out.push_str(&formatted);
            emitted += 1;
        }

        if truncated {
            out.push_str(&format!(
                "[... truncated after {emitted} lines; specify `start_line`/`end_line` or use `ast_outline`/`read_symbol` ...]"
            ));
        }
        Ok(ToolOutput::ok(out))
    }
}
