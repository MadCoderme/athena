use std::path::{Path, PathBuf};

use async_trait::async_trait;
use ignore::WalkBuilder;
use serde_json::{Value, json};
use tree_sitter::{Language, Node, Parser};

use crate::sensitive::is_ignored_dir_name;
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolEntry {
    pub kind: &'static str,
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Python,
    TypeScript,
    Tsx,
}

impl Lang {
    fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            _ => None,
        }
    }

    fn ts_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        }
    }
}

/// Extracts top-level and nested structural symbols (functions, structs, enums, traits,
/// impls, classes, methods, interfaces, type aliases) with 1-based line ranges.
pub fn extract_outline(path: &Path, source: &str) -> Vec<SymbolEntry> {
    let Some(lang) = Lang::from_path(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    collect_symbols(tree.root_node(), source, lang, &mut out);
    out
}

fn collect_symbols(node: Node<'_>, source: &str, lang: Lang, out: &mut Vec<SymbolEntry>) {
    let kind_label = match (lang, node.kind()) {
        (Lang::Rust, "function_item") => Some("fn"),
        (Lang::Rust, "struct_item") => Some("struct"),
        (Lang::Rust, "enum_item") => Some("enum"),
        (Lang::Rust, "trait_item") => Some("trait"),
        (Lang::Rust, "impl_item") => Some("impl"),
        (Lang::Rust, "type_item") => Some("type"),
        (Lang::Python, "function_definition") => Some("def"),
        (Lang::Python, "class_definition") => Some("class"),
        (Lang::TypeScript | Lang::Tsx, "function_declaration") => Some("function"),
        (Lang::TypeScript | Lang::Tsx, "class_declaration") => Some("class"),
        (Lang::TypeScript | Lang::Tsx, "interface_declaration") => Some("interface"),
        (Lang::TypeScript | Lang::Tsx, "type_alias_declaration") => Some("type"),
        (Lang::TypeScript | Lang::Tsx, "method_definition") => Some("method"),
        _ => None,
    };

    if let Some(label) = kind_label {
        let name = extract_symbol_name(node, source, lang);
        let sig = compact_signature(node, source);
        out.push(SymbolEntry {
            kind: label,
            name,
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            signature: sig,
        });
    }

    // Recurse into container nodes so methods inside impls/classes are captured cleanly.
    let should_recurse = matches!(
        node.kind(),
        "source_file"
            | "module"
            | "program"
            | "impl_item"
            | "trait_item"
            | "declaration_list"
            | "mod_item"
            | "class_definition"
            | "class_declaration"
            | "class_body"
            | "block"
            | "export_statement"
    );
    if should_recurse {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_symbols(child, source, lang, out);
        }
    }
}

fn extract_symbol_name(node: Node<'_>, source: &str, lang: Lang) -> String {
    if let Some(name_node) = node.child_by_field_name("name")
        && let Ok(text) = name_node.utf8_text(source.as_bytes())
    {
        return text.trim().to_string();
    }
    if lang == Lang::Rust
        && node.kind() == "impl_item"
        && let Some(ty_node) = node.child_by_field_name("type")
        && let Ok(text) = ty_node.utf8_text(source.as_bytes())
    {
        return text.trim().to_string();
    }
    compact_signature(node, source)
}

fn compact_signature(node: Node<'_>, source: &str) -> String {
    let text = node.utf8_text(source.as_bytes()).unwrap_or("");
    let first = text.lines().next().unwrap_or("").trim();
    let trimmed = first.trim_end_matches('{').trim_end_matches(':').trim_end();
    if trimmed.chars().count() > 100 {
        format!("{}...", trimmed.chars().take(97).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

/// Builds a deterministic sorted AST repository map capped to `max_chars`.
pub fn build_repo_map(root: &Path, max_chars: usize) -> String {
    let mut walker = WalkBuilder::new(root);
    walker.hidden(false).git_ignore(true).git_global(false);
    walker.filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let name = entry.file_name().to_string_lossy();
        !is_ignored_dir_name(&name)
    });

    let mut files: Vec<PathBuf> = walker
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|ft| ft.is_file()))
        .map(|e| e.into_path())
        .filter(|p| Lang::from_path(p).is_some())
        .collect();
    files.sort();

    let mut out = String::new();
    for file in files {
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let symbols = extract_outline(&file, &src);
        if symbols.is_empty() {
            continue;
        }
        let rel = file.strip_prefix(root).unwrap_or(&file).display();
        let mut section = format!("{rel}\n");
        for sym in symbols {
            section.push_str(&format!(
                "  L{}-{}: {}\n",
                sym.start_line, sym.end_line, sym.signature
            ));
        }
        if out.len() + section.len() > max_chars && max_chars > 0 {
            out.push_str("[... repo map truncated ...]\n");
            break;
        }
        out.push_str(&section);
    }
    out
}

pub struct AstOutlineTool;

#[async_trait]
impl ToolPlugin for AstOutlineTool {
    fn name(&self) -> &str {
        "ast_outline"
    }

    fn description(&self) -> &str {
        "Extract AST symbol outline with 1-based line ranges for a Rust, Python, or TypeScript/TSX file."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" }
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
        let abs = ctx.runtime.resolve_safe_path(rel_path)?;
        if Lang::from_path(&abs).is_none() {
            return Ok(ToolOutput::err(format!(
                "Unsupported language for AST outline: {rel_path} (supported: .rs, .py, .ts, .tsx)"
            )));
        }
        let src = tokio::fs::read_to_string(&abs).await?;
        let symbols = extract_outline(&abs, &src);
        if symbols.is_empty() {
            return Ok(ToolOutput::ok(format!("No symbols found in {rel_path}.")));
        }
        let mut out = format!("{rel_path}\n");
        for sym in symbols {
            out.push_str(&format!(
                "  L{}-{:<4} [{}] {}\n",
                sym.start_line, sym.end_line, sym.kind, sym.signature
            ));
        }
        Ok(ToolOutput::ok(out))
    }
}

pub struct ReadSymbolTool;

#[async_trait]
impl ToolPlugin for ReadSymbolTool {
    fn name(&self) -> &str {
        "read_symbol"
    }

    fn description(&self) -> &str {
        "Read the exact source code of a named symbol (function, struct, class, interface, etc.) with 1-based line numbers."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Symbol name to read" },
                "path": { "type": "string", "description": "Optional workspace-relative file path to narrow search" }
            },
            "required": ["name"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let target_name = args
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required string `name`".into()))?;
        let root = ctx.runtime.root().to_path_buf();

        let candidates: Vec<PathBuf> = if let Some(rel) = args.get("path").and_then(Value::as_str) {
            vec![ctx.runtime.resolve_safe_path(rel)?]
        } else {
            let mut walker = WalkBuilder::new(&root);
            walker.hidden(false).git_ignore(true).git_global(false);
            walker.filter_entry(|entry| {
                let name = entry.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    ".git" | ".athena" | "target" | "node_modules" | ".venv" | "__pycache__"
                )
            });
            let mut files: Vec<PathBuf> = walker
                .build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|ft| ft.is_file()))
                .map(|e| e.into_path())
                .filter(|p| Lang::from_path(p).is_some())
                .collect();
            files.sort();
            files
        };

        let mut matches = Vec::new();
        for file in candidates {
            let Ok(src) = std::fs::read_to_string(&file) else {
                continue;
            };
            let symbols = extract_outline(&file, &src);
            let lines: Vec<&str> = src.lines().collect();
            for sym in symbols {
                if sym.name == target_name {
                    let rel = file.strip_prefix(&root).unwrap_or(&file).display();
                    let mut snippet = format!(
                        "{rel} (lines {}..={}) [{}]\n",
                        sym.start_line, sym.end_line, sym.kind
                    );
                    let end = sym.end_line.min(lines.len());
                    for (idx, line) in lines
                        .iter()
                        .enumerate()
                        .take(end)
                        .skip(sym.start_line.saturating_sub(1))
                    {
                        snippet.push_str(&format!("{:>4} | {line}\n", idx + 1));
                    }
                    matches.push(snippet);
                }
            }
        }

        if matches.is_empty() {
            return Ok(ToolOutput::err(format!(
                "Symbol `{target_name}` not found."
            )));
        }
        Ok(ToolOutput::ok(matches.join("\n")))
    }
}

pub struct AstRepoMapTool;

#[async_trait]
impl ToolPlugin for AstRepoMapTool {
    fn name(&self) -> &str {
        "ast_repo_map"
    }

    fn description(&self) -> &str {
        "Generate a compact, deterministic AST symbol map across Rust, Python, and TypeScript/TSX files."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "max_chars": { "type": "integer", "default": 4000 }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(4_000)
            .clamp(256, 32_000);
        let map = build_repo_map(ctx.runtime.root(), max_chars);
        if map.is_empty() {
            Ok(ToolOutput::ok(
                "No supported source files found for repo map.",
            ))
        } else {
            Ok(ToolOutput::ok(map))
        }
    }
}
