use std::path::Path;

use async_trait::async_trait;
use ignore::WalkBuilder;
use serde_json::{Value, json};

use crate::sensitive::{is_ignored_dir_name, is_sensitive_path};
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

pub struct ListDirTool;

#[async_trait]
impl ToolPlugin for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "List files and directories inside the workspace (respects .gitignore and secret-file denylist). Directories end with '/'."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "default": ".", "description": "Workspace-relative directory path" },
                "max_depth": { "type": "integer", "default": 2, "description": "Maximum traversal depth (1..=4)" },
                "max_entries": { "type": "integer", "default": 100, "description": "Maximum entries to return" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let rel_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let max_depth = args
            .get("max_depth")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(2)
            .clamp(1, 4);
        let max_entries = args
            .get("max_entries")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(100)
            .clamp(1, 500);

        let target = ctx.runtime.resolve_safe_path(rel_path)?;
        if !target.exists() {
            return Ok(ToolOutput::err(format!("Directory not found: {rel_path}")));
        }
        if !target.is_dir() {
            return Ok(ToolOutput::err(format!("Not a directory: {rel_path}")));
        }

        let (entries, truncated) = list_entries(&target, max_depth, max_entries);
        if entries.is_empty() {
            return Ok(ToolOutput::ok("(empty directory)".to_string()));
        }

        let mut out = entries.join("\n");
        if truncated {
            out.push_str(&format!("\n[... truncated at {max_entries} entries ...]"));
        }
        Ok(ToolOutput::ok(out))
    }
}

/// Generates a compact workspace snapshot injected into the initial context message.
pub fn build_workspace_snapshot(root: &Path) -> String {
    let (entries, truncated) = list_entries(root, 2, 40);
    let listing = if entries.is_empty() {
        "(empty directory)".to_string()
    } else if truncated {
        format!("{}\n[... truncated at 40 entries ...]", entries.join("\n"))
    } else {
        entries.join("\n")
    };
    format!(
        "Working Directory: {}\nTop-level Files:\n{listing}",
        root.display()
    )
}

fn list_entries(root: &Path, max_depth: usize, max_entries: usize) -> (Vec<String>, bool) {
    let mut walker = WalkBuilder::new(root);
    walker
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .max_depth(Some(max_depth));
    walker.filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let name = entry.file_name().to_string_lossy();
        if is_ignored_dir_name(&name) {
            return false;
        }
        !is_sensitive_path(entry.path())
    });

    let mut entries: Vec<String> = Vec::new();
    for entry in walker.build().flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let rel = entry.path().strip_prefix(root).unwrap_or(entry.path());
        if is_sensitive_path(rel) {
            continue;
        }
        let mut display = rel.display().to_string();
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            display.push('/');
        }
        entries.push(display);
    }
    entries.sort();
    let truncated = entries.len() > max_entries;
    if truncated {
        entries.truncate(max_entries);
    }
    (entries, truncated)
}
