use std::path::Path;

use athena_tools::ast::extract_outline;
use athena_tools::{
    DEFAULT_IGNORED_DIRS, ToolContext, display_rel_path, is_sensitive_path, sensitive_block_message,
};
use athena_types::ContextRef;

use crate::CoreError;
use crate::backend::ExecutionBackend;
use crate::blobs::BlobStore;

const MAX_FILE_INLINE_CHARS: usize = 16_000;
const MAX_FOLDER_INLINE_CHARS: usize = 8_000;
const MAX_DIFF_INLINE_CHARS: usize = 8_000;
const MAX_FOLDER_FILES: usize = 80;

#[derive(Debug, Clone)]
pub struct ResolvedContext {
    pub label: String,
    pub content: String,
    pub est_tokens: u64,
    pub blob_id: Option<String>,
}

pub struct ContextResolver<'a> {
    pub backend: &'a dyn ExecutionBackend,
    pub tool_ctx: &'a ToolContext,
    pub blob_store: Option<&'a BlobStore>,
    pub last_verifier_errors: Option<&'a str>,
}

impl<'a> ContextResolver<'a> {
    /// Resolves structured `@` context references securely:
    /// - Strictly rejects sensitive secret paths (`.env`, `*.pem`, `*.key`, `.git/`, etc.).
    /// - Unconditionally ignores vendor/build directories (`node_modules/`, `target/`, `.athena/`, etc.).
    /// - Spills large payloads to the session `BlobStore` with retrieval handles.
    /// - Records SHA-256 hashes of resolved files in `tool_ctx` so `write_file`'s stale guard knows they were seen.
    pub async fn resolve(&self, refs: &[ContextRef]) -> Result<Vec<ResolvedContext>, CoreError> {
        let mut out = Vec::with_capacity(refs.len());
        for cref in refs {
            out.push(self.resolve_one(cref).await?);
        }
        Ok(out)
    }

    async fn resolve_one(&self, cref: &ContextRef) -> Result<ResolvedContext, CoreError> {
        match cref {
            ContextRef::File { path, line_range } => {
                let rel = path.to_string_lossy();
                let abs = self.backend.resolve_safe_path(&rel)?;
                let display = display_rel_path(self.backend.root(), &abs, &rel);
                if is_sensitive_path(path) || is_sensitive_path(&abs) {
                    return Err(CoreError::Backend(sensitive_block_message(&display)));
                }
                let bytes = tokio::fs::read(&abs).await?;
                self.tool_ctx.record_file_hash(&abs, &bytes);
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text.lines().collect();
                let (label, body) = if let Some(lr) = line_range {
                    let s = lr.start.max(1);
                    let e = lr.end.min(lines.len());
                    if lines.is_empty() || s > lines.len() || e < s {
                        (
                            format!("{display}:{s}-{e}"),
                            format!(
                                "(line range {s}..={e} out of bounds; file has {} lines)",
                                lines.len()
                            ),
                        )
                    } else {
                        let numbered = lines[s - 1..e]
                            .iter()
                            .enumerate()
                            .map(|(i, l)| format!("{:>4} | {l}", s + i))
                            .collect::<Vec<_>>()
                            .join("\n");
                        (format!("{display}:{s}-{e}"), numbered)
                    }
                } else if lines.is_empty() {
                    (display.clone(), "(empty file)".to_string())
                } else {
                    let numbered = lines
                        .iter()
                        .enumerate()
                        .map(|(i, l)| format!("{:>4} | {l}", i + 1))
                        .collect::<Vec<_>>()
                        .join("\n");
                    (display.clone(), numbered)
                };
                let (content, blob_id) = maybe_spill(
                    "context_file",
                    &body,
                    self.blob_store,
                    MAX_FILE_INLINE_CHARS,
                );
                let est_tokens = (content.len() as u64).div_ceil(4);
                Ok(ResolvedContext {
                    label: format!("@{label}"),
                    content,
                    est_tokens,
                    blob_id,
                })
            }

            ContextRef::Folder { path } => {
                let rel = path.to_string_lossy();
                let abs = self.backend.resolve_safe_path(&rel)?;
                let display = display_rel_path(self.backend.root(), &abs, &rel);
                if is_sensitive_path(path) || is_sensitive_path(&abs) {
                    return Err(CoreError::Backend(sensitive_block_message(&display)));
                }
                if !abs.is_dir() {
                    return Err(CoreError::Backend(format!(
                        "Context reference @{display} is not a directory."
                    )));
                }

                let files = collect_folder_files(self.backend.root(), &abs, 4, MAX_FOLDER_FILES);
                let mut tree_and_outline = String::new();
                tree_and_outline.push_str(&format!(
                    "Directory `{display}/` ({} files):\n",
                    files.len()
                ));
                for (f_rel, _) in &files {
                    tree_and_outline.push_str(&format!("- {f_rel}\n"));
                }

                let mut outline_buf = String::new();
                for (f_rel, f_abs) in &files {
                    if let Ok(src) = tokio::fs::read_to_string(f_abs).await {
                        let syms = extract_outline(f_abs, &src);
                        if !syms.is_empty() {
                            outline_buf.push_str(&format!("\n{f_rel}\n"));
                            for s in syms.iter().take(20) {
                                outline_buf.push_str(&format!(
                                    "  L{}-{}: {}\n",
                                    s.start_line, s.end_line, s.signature
                                ));
                            }
                        }
                    }
                }

                // Inline full contents only when the entire folder fits comfortably inside MAX_FOLDER_INLINE_CHARS.
                let mut full_bundle = String::new();
                let mut total_inline_chars = tree_and_outline.len();
                let mut fits_all = !files.is_empty();
                for (f_rel, f_abs) in &files {
                    if let Ok(bytes) = tokio::fs::read(f_abs).await {
                        let txt = String::from_utf8_lossy(&bytes);
                        let chunk = format!("\n--- {f_rel} ---\n{txt}\n");
                        if total_inline_chars + chunk.len() > MAX_FOLDER_INLINE_CHARS {
                            fits_all = false;
                            break;
                        }
                        total_inline_chars += chunk.len();
                        full_bundle.push_str(&chunk);
                    }
                }

                let (content, blob_id) = if fits_all {
                    // Record seen hashes for files fully inlined so edits/writes don't trip stale-guard.
                    for (_, f_abs) in &files {
                        if let Ok(bytes) = tokio::fs::read(f_abs).await {
                            self.tool_ctx.record_file_hash(f_abs, &bytes);
                        }
                    }
                    (format!("{tree_and_outline}{full_bundle}"), None)
                } else {
                    // Keep tree + AST outline inline, and spill full folder contents to BlobStore if available.
                    let mut raw_overflow = format!("{tree_and_outline}{outline_buf}\n");
                    for (f_rel, f_abs) in &files {
                        if let Ok(bytes) = tokio::fs::read(f_abs).await {
                            raw_overflow.push_str(&format!(
                                "\n--- {f_rel} ---\n{}\n",
                                String::from_utf8_lossy(&bytes)
                            ));
                        }
                    }
                    let mut blob_id = None;
                    let mut summary = tree_and_outline;
                    let outline_budget =
                        MAX_FOLDER_INLINE_CHARS.saturating_sub(summary.len() + 240);
                    if !outline_buf.is_empty() && outline_budget > 100 {
                        let clipped_outline: String =
                            outline_buf.chars().take(outline_budget).collect();
                        summary.push_str(&clipped_outline);
                        if outline_buf.chars().count() > outline_budget {
                            summary.push_str("\n[... outline truncated ...]");
                        }
                    }
                    if let Some(store) = self.blob_store
                        && let Ok(handle) = store.write_raw(&raw_overflow)
                    {
                        summary.push_str(&format!(
                            "\n\n[Folder contents exceed {} chars ({} lines / {} chars total). Full dump saved at blob:{}. Call read_blob(id=\"{}\", ...) if exact lines are needed.]",
                            MAX_FOLDER_INLINE_CHARS,
                            handle.total_lines,
                            raw_overflow.chars().count(),
                            handle.id,
                            handle.id
                        ));
                        blob_id = Some(handle.id);
                    }
                    (summary, blob_id)
                };

                let est_tokens = (content.len() as u64).div_ceil(4);
                Ok(ResolvedContext {
                    label: format!("@{display}/"),
                    content,
                    est_tokens,
                    blob_id,
                })
            }

            ContextRef::Symbol { path, name } => {
                let rel = path.to_string_lossy();
                let abs = self.backend.resolve_safe_path(&rel)?;
                let display = display_rel_path(self.backend.root(), &abs, &rel);
                if is_sensitive_path(path) || is_sensitive_path(&abs) {
                    return Err(CoreError::Backend(sensitive_block_message(&display)));
                }
                let bytes = tokio::fs::read(&abs).await?;
                self.tool_ctx.record_file_hash(&abs, &bytes);
                let src = String::from_utf8_lossy(&bytes);
                let symbols = extract_outline(&abs, &src);
                let found = symbols
                    .iter()
                    .find(|s| s.name == *name)
                    .or_else(|| symbols.iter().find(|s| s.name.eq_ignore_ascii_case(name)))
                    .or_else(|| {
                        let needle = name.to_ascii_lowercase();
                        symbols
                            .iter()
                            .find(|s| s.name.to_ascii_lowercase().contains(&needle))
                    });
                let body = if let Some(sym) = found {
                    let lines: Vec<&str> = src.lines().collect();
                    let s_idx = sym.start_line.saturating_sub(1);
                    let e_idx = sym.end_line.min(lines.len());
                    let snippet = lines[s_idx..e_idx]
                        .iter()
                        .enumerate()
                        .map(|(i, l)| format!("{:>4} | {l}", s_idx + 1 + i))
                        .collect::<Vec<_>>()
                        .join("\n");
                    format!(
                        "{display} :: {} `{}` (lines {}-{}):\n{snippet}",
                        sym.kind, sym.name, sym.start_line, sym.end_line
                    )
                } else {
                    let available: Vec<&str> =
                        symbols.iter().take(15).map(|s| s.name.as_str()).collect();
                    if available.is_empty() {
                        format!("Symbol `{name}` not found in {display} (no AST symbols detected).")
                    } else {
                        format!(
                            "Symbol `{name}` not found in {display}. Available: {}",
                            available.join(", ")
                        )
                    }
                };
                let (content, blob_id) = maybe_spill(
                    "context_symbol",
                    &body,
                    self.blob_store,
                    MAX_FILE_INLINE_CHARS,
                );
                let est_tokens = (content.len() as u64).div_ceil(4);
                Ok(ResolvedContext {
                    label: format!("@{display}#{name}"),
                    content,
                    est_tokens,
                    blob_id,
                })
            }

            ContextRef::GitDiff { staged } => {
                let cmd = if *staged {
                    "git diff --cached"
                } else {
                    "git diff"
                };
                let out = self.backend.run_command(cmd, None, 15).await?;
                let raw = out.combined();
                let body = if raw.trim().is_empty() {
                    if *staged {
                        "(no staged changes)".to_string()
                    } else {
                        "(no unstaged changes)".to_string()
                    }
                } else {
                    raw
                };
                let (content, blob_id) = maybe_spill(
                    "context_diff",
                    &body,
                    self.blob_store,
                    MAX_DIFF_INLINE_CHARS,
                );
                let est_tokens = (content.len() as u64).div_ceil(4);
                Ok(ResolvedContext {
                    label: if *staged { "@staged" } else { "@diff" }.to_string(),
                    content,
                    est_tokens,
                    blob_id,
                })
            }

            ContextRef::GitLog { count } => {
                let n = (*count).clamp(1, 30);
                let cmd = format!("git log -n {n} --oneline --stat");
                let out = self.backend.run_command(&cmd, None, 15).await?;
                let raw = out.combined();
                let body = if raw.trim().is_empty() {
                    "(no git history available)".to_string()
                } else {
                    raw
                };
                let (content, blob_id) =
                    maybe_spill("context_git", &body, self.blob_store, MAX_DIFF_INLINE_CHARS);
                let est_tokens = (content.len() as u64).div_ceil(4);
                Ok(ResolvedContext {
                    label: "@git".to_string(),
                    content,
                    est_tokens,
                    blob_id,
                })
            }

            ContextRef::LastVerifierErrors => {
                let body = self
                    .last_verifier_errors
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "(no recent verifier errors recorded)".to_string());
                let (content, blob_id) = maybe_spill(
                    "context_errors",
                    &body,
                    self.blob_store,
                    MAX_DIFF_INLINE_CHARS,
                );
                let est_tokens = (content.len() as u64).div_ceil(4);
                Ok(ResolvedContext {
                    label: "@errors".to_string(),
                    content,
                    est_tokens,
                    blob_id,
                })
            }
        }
    }
}

/// Formats resolved `@` context items into a clean Markdown packet section.
pub fn format_resolved_contexts(items: &[ResolvedContext]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut out = String::from("### Attached Context\n");
    for item in items {
        out.push_str(&format!("\n#### {}\n{}\n", item.label, item.content));
    }
    out
}

fn maybe_spill(
    _label: &str,
    raw: &str,
    blob_store: Option<&BlobStore>,
    max_inline: usize,
) -> (String, Option<String>) {
    if raw.chars().count() <= max_inline {
        return (raw.to_string(), None);
    }
    if let Some(store) = blob_store
        && let Ok(handle) = store.write_raw(raw)
    {
        let head: String = raw.chars().take(max_inline.saturating_sub(240)).collect();
        let text = format!(
            "{head}\n\n[Output truncated at {max_inline} chars ({} lines / {} chars total). Full content saved at blob:{}. Call read_blob(id=\"{}\", ...) if exact lines are needed.]",
            handle.total_lines,
            raw.chars().count(),
            handle.id,
            handle.id
        );
        return (text, Some(handle.id));
    }
    let head: String = raw.chars().take(max_inline).collect();
    (format!("{head}\n[... truncated ...]"), None)
}

fn collect_folder_files(
    workspace_root: &Path,
    dir: &Path,
    max_depth: usize,
    max_files: usize,
) -> Vec<(String, std::path::PathBuf)> {
    fn walk(
        ws_root: &Path,
        current: &Path,
        depth: usize,
        max_depth: usize,
        max_files: usize,
        out: &mut Vec<(String, std::path::PathBuf)>,
    ) {
        if depth > max_depth || out.len() >= max_files {
            return;
        }
        let Ok(entries) = std::fs::read_dir(current) else {
            return;
        };
        let mut sorted: Vec<_> = entries.flatten().collect();
        sorted.sort_by_key(|e| e.file_name());
        for entry in sorted {
            if out.len() >= max_files {
                break;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if path.is_dir() {
                if !DEFAULT_IGNORED_DIRS.contains(&name_str.as_ref()) {
                    walk(ws_root, &path, depth + 1, max_depth, max_files, out);
                }
            } else if path.is_file() && !is_sensitive_path(&path) {
                let rel = path
                    .strip_prefix(ws_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, path));
            }
        }
    }
    let mut out = Vec::new();
    walk(workspace_root, dir, 0, max_depth, max_files, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
