use async_trait::async_trait;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use serde_json::{Value, json};

use crate::sensitive::{is_ignored_dir_name, is_sensitive_path};
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

const DEFAULT_MAX_MATCHES: usize = 100;
const HARD_MAX_MATCHES: usize = 500;

pub struct SearchTool;

#[async_trait]
impl ToolPlugin for SearchTool {
    fn name(&self) -> &str {
        "search"
    }

    fn description(&self) -> &str {
        "In-process ripgrep regex search across the workspace (respects .gitignore)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regex pattern to search for" },
                "path": { "type": "string", "description": "Optional relative subdirectory or file" },
                "glob": { "type": "string", "description": "Optional glob filter (e.g. *.rs)" },
                "case_insensitive": { "type": "boolean", "default": false },
                "max_matches": { "type": "integer", "default": 100 }
            },
            "required": ["pattern"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let pattern = args
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required string `pattern`".into()))?;
        let rel_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let glob = args.get("glob").and_then(Value::as_str);
        let case_insensitive = args
            .get("case_insensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_matches = args
            .get("max_matches")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MAX_MATCHES)
            .clamp(1, HARD_MAX_MATCHES);

        let search_root = ctx.runtime.resolve_safe_path(rel_path)?;
        let workspace_root = ctx.runtime.root().to_path_buf();

        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(case_insensitive)
            .build(pattern)
            .map_err(|e| ToolError::InvalidArgs(format!("invalid regex `{pattern}`: {e}")))?;

        let mut walker = WalkBuilder::new(&search_root);
        walker.hidden(false).git_ignore(true).git_global(false);
        walker.filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            if entry.depth() > 0 && is_ignored_dir_name(&name) {
                return false;
            }
            !is_sensitive_path(entry.path())
        });
        if let Some(g) = glob {
            let mut ov = OverrideBuilder::new(&search_root);
            ov.add(g)
                .map_err(|e| ToolError::InvalidArgs(format!("invalid glob `{g}`: {e}")))?;
            if let Ok(built) = ov.build() {
                walker.overrides(built);
            }
        }

        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .build();

        let mut results: Vec<String> = Vec::new();
        let mut truncated = false;

        for entry in walker.build().flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let file_path = entry.path();
            if is_sensitive_path(file_path) {
                continue;
            }
            let display_path = file_path
                .strip_prefix(&workspace_root)
                .unwrap_or(file_path)
                .display()
                .to_string();

            let _ = searcher.search_path(
                &matcher,
                file_path,
                UTF8(|line_num, line| {
                    if results.len() >= max_matches {
                        truncated = true;
                        return Ok(false);
                    }
                    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                    let clipped = if trimmed.len() > 240 {
                        let end = trimmed
                            .char_indices()
                            .take_while(|(i, _)| *i < 240)
                            .last()
                            .map(|(i, c)| i + c.len_utf8())
                            .unwrap_or(240);
                        format!("{}...", &trimmed[..end])
                    } else {
                        trimmed.to_string()
                    };
                    results.push(format!("{display_path}:{line_num}:{clipped}"));
                    Ok(true)
                }),
            );
            if truncated {
                break;
            }
        }

        if results.is_empty() {
            return Ok(ToolOutput::ok("No matches found."));
        }
        let mut out = results.join("\n");
        if truncated {
            out.push_str(&format!(
                "\n[... truncated at {max_matches} matches; narrow `path` or `glob` ...]"
            ));
        }
        Ok(ToolOutput::ok(out))
    }
}
