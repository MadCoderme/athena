use async_trait::async_trait;
use serde_json::{Value, json};

use crate::edit_file::compute_unified_diff;
use crate::path_jail::display_rel_path;
use crate::sensitive::{is_sensitive_path, sensitive_block_message};
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

pub struct WriteFileTool;

#[async_trait]
impl ToolPlugin for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Create a new file or overwrite a complete small file with `content`. Use `edit_file` for surgical in-place replacements in existing files."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" },
                "content": { "type": "string", "description": "Complete file contents to write" }
            },
            "required": ["path", "content"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let rel_path = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::InvalidArgs(
                    "missing required string `path` (or `file_path`). Expected JSON: {\"path\": \"...\", \"content\": \"...\"}".into(),
                )
            })?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::InvalidArgs(
                    "missing required string `content`. Expected JSON: {\"path\": \"...\", \"content\": \"...\"}".into(),
                )
            })?;

        let abs_path = ctx.runtime.resolve_safe_path(rel_path)?;
        let display_path = display_rel_path(ctx.runtime.root(), &abs_path, rel_path);
        if is_sensitive_path(std::path::Path::new(rel_path)) || is_sensitive_path(&abs_path) {
            return Ok(ToolOutput::err(sensitive_block_message(&display_path)));
        }

        let existed = abs_path.exists();
        let old_content = if existed {
            let existing_bytes = tokio::fs::read(&abs_path).await?;
            if !ctx.is_file_seen_unchanged(&abs_path, &existing_bytes) {
                return Ok(ToolOutput::err(format!(
                    "Refusing blind overwrite of existing file {display_path}: read the file first with read_file or use edit_file for surgical edits."
                )));
            }
            String::from_utf8_lossy(&existing_bytes).into_owned()
        } else {
            if let Some(parent) = abs_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            String::new()
        };

        tokio::fs::write(&abs_path, content).await?;
        ctx.record_file_hash(&abs_path, content.as_bytes());
        let diff = compute_unified_diff(&display_path, &old_content, content);
        let mut summary = if existed {
            format!(
                "Wrote {display_path} (+{} / -{} lines).",
                diff.added, diff.removed
            )
        } else {
            format!("Created {display_path} (+{} lines).", diff.added)
        };
        if let Some(ref lsp) = ctx.lsp_manager
            && let Some(diag) = lsp
                .notify_and_format_inline_diagnostics(&abs_path, content)
                .await
        {
            summary.push('\n');
            summary.push_str(&diag);
        }
        Ok(ToolOutput::ok_with_diff(summary, diff))
    }
}
