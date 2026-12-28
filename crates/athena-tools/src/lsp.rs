use async_trait::async_trait;
use athena_lsp::DiagnosticSeverity;
use serde_json::{Value, json};

use crate::path_jail::display_rel_path;
use crate::sensitive::{is_sensitive_path, sensitive_block_message};
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

fn read_snippet(path: &std::path::Path, target_line: u32, radius: usize) -> String {
    let Ok(content) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let idx = (target_line.saturating_sub(1) as usize).min(lines.len().saturating_sub(1));
    let start = idx.saturating_sub(radius);
    let end = (idx + radius + 1).min(lines.len());
    lines[start..end]
        .iter()
        .enumerate()
        .map(|(off, line)| format!("{:>4} | {line}", start + off + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

pub struct LspDiagnosticsTool;

#[async_trait]
impl ToolPlugin for LspDiagnosticsTool {
    fn name(&self) -> &str {
        "lsp_diagnostics"
    }

    fn description(&self) -> &str {
        "Return LSP diagnostics (errors/warnings) for one file or all currently opened workspace files."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Optional workspace-relative file path" },
                "severity": { "type": "string", "enum": ["error", "warning"], "description": "Optional severity filter" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let Some(ref lsp) = ctx.lsp_manager else {
            return Ok(ToolOutput::ok("LSP is disabled or unavailable."));
        };
        let path_filter = if let Some(rel) = args.get("path").and_then(Value::as_str) {
            let abs = ctx.runtime.resolve_safe_path(rel)?;
            let disp = display_rel_path(ctx.runtime.root(), &abs, rel);
            if is_sensitive_path(std::path::Path::new(rel)) || is_sensitive_path(&abs) {
                return Ok(ToolOutput::err(sensitive_block_message(&disp)));
            }
            Some(abs)
        } else {
            None
        };
        let sev_filter = match args.get("severity").and_then(Value::as_str) {
            Some("error") => Some(DiagnosticSeverity::Error),
            Some("warning") => Some(DiagnosticSeverity::Warning),
            _ => None,
        };
        match lsp.diagnostics(path_filter.as_deref(), sev_filter).await {
            Ok(diags) if diags.is_empty() => Ok(ToolOutput::ok("LSP diagnostics: 0 issues.")),
            Ok(diags) => {
                let mut out = format!("LSP diagnostics ({}):\n", diags.len());
                for d in diags.iter().take(40) {
                    let rel = d
                        .path
                        .strip_prefix(ctx.runtime.root())
                        .unwrap_or(&d.path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let code = d
                        .code
                        .as_deref()
                        .map(|c| format!(" {c}"))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  {rel}:{}:{} {}{code}: {}\n",
                        d.line,
                        d.character,
                        d.severity.as_str(),
                        d.message
                    ));
                }
                if diags.len() > 40 {
                    out.push_str(&format!("  … (+{} more)\n", diags.len() - 40));
                }
                Ok(ToolOutput::ok(out.trim_end()))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct LspDefinitionTool;

#[async_trait]
impl ToolPlugin for LspDefinitionTool {
    fn name(&self) -> &str {
        "lsp_definition"
    }

    fn description(&self) -> &str {
        "Jump to symbol definition via LSP and return target path, line, and ±3-line snippet."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" },
                "line": { "type": "integer", "minimum": 1, "description": "1-indexed line number" },
                "character": { "type": "integer", "minimum": 1, "description": "1-indexed column number" }
            },
            "required": ["path", "line", "character"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let Some(ref lsp) = ctx.lsp_manager else {
            return Ok(ToolOutput::ok("LSP is disabled or unavailable."));
        };
        let rel = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `path`".into()))?;
        let line =
            args.get("line")
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolError::InvalidArgs("missing `line`".into()))? as u32;
        let character = args
            .get("character")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolError::InvalidArgs("missing `character`".into()))?
            as u32;
        let abs = ctx.runtime.resolve_safe_path(rel)?;
        let disp = display_rel_path(ctx.runtime.root(), &abs, rel);
        if is_sensitive_path(std::path::Path::new(rel)) || is_sensitive_path(&abs) {
            return Ok(ToolOutput::err(sensitive_block_message(&disp)));
        }
        match lsp.definition(&abs, line, character).await {
            Ok(locs) if locs.is_empty() => Ok(ToolOutput::ok("No definition found.")),
            Ok(locs) => {
                let mut out = String::new();
                for loc in locs.iter().take(5) {
                    let target_rel = loc
                        .path
                        .strip_prefix(ctx.runtime.root())
                        .unwrap_or(&loc.path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push_str(&format!("{target_rel}:{}:{}\n", loc.line, loc.character));
                    let snippet = read_snippet(&loc.path, loc.line, 3);
                    if !snippet.is_empty() {
                        out.push_str(&snippet);
                        out.push('\n');
                    }
                }
                Ok(ToolOutput::ok(out.trim_end()))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct LspReferencesTool;

#[async_trait]
impl ToolPlugin for LspReferencesTool {
    fn name(&self) -> &str {
        "lsp_references"
    }

    fn description(&self) -> &str {
        "Find cross-file symbol references via LSP and return compact `file:line: snippet` entries."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" },
                "line": { "type": "integer", "minimum": 1, "description": "1-indexed line number" },
                "character": { "type": "integer", "minimum": 1, "description": "1-indexed column number" },
                "max_results": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Max references (default 30)" }
            },
            "required": ["path", "line", "character"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let Some(ref lsp) = ctx.lsp_manager else {
            return Ok(ToolOutput::ok("LSP is disabled or unavailable."));
        };
        let rel = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `path`".into()))?;
        let line =
            args.get("line")
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolError::InvalidArgs("missing `line`".into()))? as u32;
        let character = args
            .get("character")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolError::InvalidArgs("missing `character`".into()))?
            as u32;
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(30);
        let abs = ctx.runtime.resolve_safe_path(rel)?;
        let disp = display_rel_path(ctx.runtime.root(), &abs, rel);
        if is_sensitive_path(std::path::Path::new(rel)) || is_sensitive_path(&abs) {
            return Ok(ToolOutput::err(sensitive_block_message(&disp)));
        }
        match lsp.references(&abs, line, character, max_results).await {
            Ok(locs) if locs.is_empty() => Ok(ToolOutput::ok("No references found.")),
            Ok(locs) => {
                let mut out = format!("References ({}):\n", locs.len());
                for loc in locs {
                    let target_rel = loc
                        .path
                        .strip_prefix(ctx.runtime.root())
                        .unwrap_or(&loc.path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let snippet = std::fs::read_to_string(&loc.path)
                        .ok()
                        .and_then(|s| {
                            s.lines()
                                .nth(loc.line.saturating_sub(1) as usize)
                                .map(|l| l.trim().to_string())
                        })
                        .unwrap_or_default();
                    out.push_str(&format!("  {target_rel}:{}: {snippet}\n", loc.line));
                }
                Ok(ToolOutput::ok(out.trim_end()))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct LspHoverTool;

#[async_trait]
impl ToolPlugin for LspHoverTool {
    fn name(&self) -> &str {
        "lsp_hover"
    }

    fn description(&self) -> &str {
        "Get inferred type signature and concise doc comment at a file position via LSP."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" },
                "line": { "type": "integer", "minimum": 1, "description": "1-indexed line number" },
                "character": { "type": "integer", "minimum": 1, "description": "1-indexed column number" }
            },
            "required": ["path", "line", "character"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let Some(ref lsp) = ctx.lsp_manager else {
            return Ok(ToolOutput::ok("LSP is disabled or unavailable."));
        };
        let rel = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `path`".into()))?;
        let line =
            args.get("line")
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolError::InvalidArgs("missing `line`".into()))? as u32;
        let character = args
            .get("character")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolError::InvalidArgs("missing `character`".into()))?
            as u32;
        let abs = ctx.runtime.resolve_safe_path(rel)?;
        let disp = display_rel_path(ctx.runtime.root(), &abs, rel);
        if is_sensitive_path(std::path::Path::new(rel)) || is_sensitive_path(&abs) {
            return Ok(ToolOutput::err(sensitive_block_message(&disp)));
        }
        match lsp.hover(&abs, line, character).await {
            Ok(Some(text)) => Ok(ToolOutput::ok(text)),
            Ok(None) => Ok(ToolOutput::ok("No hover information available.")),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}
