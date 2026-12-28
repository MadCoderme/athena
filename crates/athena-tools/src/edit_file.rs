use async_trait::async_trait;
use athena_types::ProposedDiff;
use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};

use crate::path_jail::display_rel_path;
use crate::sensitive::{is_sensitive_path, sensitive_block_message};
use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

pub struct EditFileTool;

#[async_trait]
impl ToolPlugin for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn description(&self) -> &str {
        "Apply surgical in-place replacement(s) to an existing file (supports single `old_str`/`new_str` OR atomic multi-hunk `edits: [{old_str, new_str}]` in one call, with whitespace-normalized retry and fuzzy snippet hints). Use `write_file` for new files or complete small files."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path" },
                "old_str": { "type": "string", "description": "Exact text to replace for single-hunk edit (empty to create new file)" },
                "new_str": { "type": "string", "description": "Replacement text for single-hunk edit" },
                "replace_all": { "type": "boolean", "default": false },
                "start_line": { "type": "integer", "description": "Optional 1-based start line to scope single-hunk replacement" },
                "end_line": { "type": "integer", "description": "Optional 1-based end line to scope single-hunk replacement" },
                "edits": {
                    "type": "array",
                    "description": "Atomic multi-hunk replacements applied sequentially in memory; preferred over multiple edit_file calls on the same file",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_str": { "type": "string", "description": "Exact text to replace" },
                            "new_str": { "type": "string", "description": "Replacement text" },
                            "replace_all": { "type": "boolean", "default": false }
                        },
                        "required": ["old_str", "new_str"]
                    }
                }
            },
            "required": ["path"]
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
                    "missing required string `path` (or `file_path`). Expected JSON: {\"path\": \"...\", \"old_str\": \"...\", \"new_str\": \"...\"} or {\"path\": \"...\", \"edits\": [{\"old_str\": \"...\", \"new_str\": \"...\"}]}".into(),
                )
            })?;

        let abs_path = ctx.runtime.resolve_safe_path(rel_path)?;
        let display_path = display_rel_path(ctx.runtime.root(), &abs_path, rel_path);
        if is_sensitive_path(std::path::Path::new(rel_path)) || is_sensitive_path(&abs_path) {
            return Ok(ToolOutput::err(sensitive_block_message(&display_path)));
        }

        // Multi-hunk atomic mode when `edits` array is supplied.
        if let Some(edits_val) = args.get("edits") {
            let arr = edits_val.as_array().ok_or_else(|| {
                ToolError::InvalidArgs(
                    "`edits` must be a non-empty array of {old_str, new_str} objects.".into(),
                )
            })?;
            if arr.is_empty() {
                return Ok(ToolOutput::err(
                    "`edits` array must contain at least one {old_str, new_str} hunk.",
                ));
            }
            struct Hunk {
                old_str: String,
                new_str: String,
                replace_all: bool,
            }
            let mut hunks = Vec::with_capacity(arr.len());
            for (i, item) in arr.iter().enumerate() {
                let old_s = item
                    .get("old_str")
                    .or_else(|| item.get("old_string"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::InvalidArgs(format!(
                            "edits[{i}] missing required string `old_str`"
                        ))
                    })?;
                let new_s = item
                    .get("new_str")
                    .or_else(|| item.get("new_string"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::InvalidArgs(format!(
                            "edits[{i}] missing required string `new_str`"
                        ))
                    })?;
                if old_s.is_empty() {
                    return Ok(ToolOutput::err(format!(
                        "Multi-hunk edit aborted: edits[{i}].old_str must be non-empty."
                    )));
                }
                if old_s == new_s {
                    return Ok(ToolOutput::err(format!(
                        "No-op edit rejected: edits[{i}] has identical `old_str` and `new_str`."
                    )));
                }
                let rep_all = item
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                hunks.push(Hunk {
                    old_str: old_s.to_string(),
                    new_str: new_s.to_string(),
                    replace_all: rep_all,
                });
            }

            if !abs_path.exists() {
                return Ok(ToolOutput::err(format!(
                    "File not found: {display_path}. Use `write_file` to create a new file."
                )));
            }
            let original = tokio::fs::read_to_string(&abs_path).await?;
            let mut updated = original.clone();
            for (i, hunk) in hunks.iter().enumerate() {
                match apply_edit(&updated, &hunk.old_str, &hunk.new_str, hunk.replace_all, 1) {
                    Ok(next) => updated = next,
                    Err(msg) => {
                        return Ok(ToolOutput::err(format!(
                            "Multi-hunk edit aborted at hunk {}/{} (file unchanged): {msg}",
                            i + 1,
                            hunks.len()
                        )));
                    }
                }
            }

            tokio::fs::write(&abs_path, &updated).await?;
            ctx.record_file_hash(&abs_path, updated.as_bytes());
            let diff = compute_unified_diff(&display_path, &original, &updated);
            let snippet = format_post_edit_snippet(&original, &updated);
            let mut summary = if snippet.is_empty() {
                format!(
                    "Updated {display_path} ({} hunks, +{} / -{} lines).",
                    hunks.len(),
                    diff.added,
                    diff.removed
                )
            } else {
                format!(
                    "Updated {display_path} ({} hunks, +{} / -{} lines).\n{snippet}",
                    hunks.len(),
                    diff.added,
                    diff.removed
                )
            };
            if let Some(ref lsp) = ctx.lsp_manager
                && let Some(diag) = lsp
                    .notify_and_format_inline_diagnostics(&abs_path, &updated)
                    .await
            {
                summary.push('\n');
                summary.push_str(&diag);
            }
            return Ok(ToolOutput::ok_with_diff(summary, diff));
        }

        let old_str = args
            .get("old_str")
            .or_else(|| args.get("old_string"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::InvalidArgs(
                    "missing required string `old_str` (or `old_string`). Expected JSON: {\"path\": \"...\", \"old_str\": \"...\", \"new_str\": \"...\"}".into(),
                )
            })?;
        let new_str = args
            .get("new_str")
            .or_else(|| args.get("new_string"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::InvalidArgs(
                    "missing required string `new_str` (or `new_string`). Expected JSON: {\"path\": \"...\", \"old_str\": \"...\", \"new_str\": \"...\"}".into(),
                )
            })?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let start_line = args
            .get("start_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let end_line = args
            .get("end_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize);

        if old_str == new_str {
            return Ok(ToolOutput::err(
                "No-op edit rejected: `old_str` and `new_str` are identical.",
            ));
        }

        // Creating a brand-new file with empty `old_str`.
        if !abs_path.exists() {
            if !old_str.is_empty() {
                return Ok(ToolOutput::err(format!(
                    "File not found: {display_path}. Pass empty `old_str` to create a new file."
                )));
            }
            if let Some(parent) = abs_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::write(&abs_path, new_str).await?;
            ctx.record_file_hash(&abs_path, new_str.as_bytes());
            let diff = compute_unified_diff(&display_path, "", new_str);
            let mut summary = format!("Created {display_path} (+{} lines).", diff.added);
            if let Some(ref lsp) = ctx.lsp_manager
                && let Some(diag) = lsp
                    .notify_and_format_inline_diagnostics(&abs_path, new_str)
                    .await
            {
                summary.push('\n');
                summary.push_str(&diag);
            }
            return Ok(ToolOutput::ok_with_diff(summary, diff));
        }

        let original = tokio::fs::read_to_string(&abs_path).await?;
        if old_str.is_empty() {
            return Ok(ToolOutput::err(format!(
                "File {display_path} already exists; provide a non-empty `old_str` to edit it."
            )));
        }

        let (prefix, scoped, suffix, base_line) = split_line_range(&original, start_line, end_line);
        let updated_scoped = match apply_edit(scoped, old_str, new_str, replace_all, base_line) {
            Ok(updated) => updated,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let updated = format!("{prefix}{updated_scoped}{suffix}");
        tokio::fs::write(&abs_path, &updated).await?;
        ctx.record_file_hash(&abs_path, updated.as_bytes());
        let diff = compute_unified_diff(&display_path, &original, &updated);
        let snippet = format_post_edit_snippet(&original, &updated);
        let mut summary = if snippet.is_empty() {
            format!(
                "Updated {display_path} (+{} / -{} lines).",
                diff.added, diff.removed
            )
        } else {
            format!(
                "Updated {display_path} (+{} / -{} lines).\n{snippet}",
                diff.added, diff.removed
            )
        };
        if let Some(ref lsp) = ctx.lsp_manager
            && let Some(diag) = lsp
                .notify_and_format_inline_diagnostics(&abs_path, &updated)
                .await
        {
            summary.push('\n');
            summary.push_str(&diag);
        }
        Ok(ToolOutput::ok_with_diff(summary, diff))
    }
}

/// Returns a lean numbered snippet (`±2` lines around each changed hunk, capped at
/// 14 snippet lines so header + snippet stays `<= 15` lines total).
pub fn format_post_edit_snippet(old: &str, new: &str) -> String {
    const CONTEXT: usize = 2;
    const MAX_SNIPPET_LINES: usize = 14;

    let lines: Vec<&str> = new.lines().collect();
    if lines.is_empty() {
        return "(empty file)".to_string();
    }

    // Collect changed line ranges (0-based half-open) in `new`.
    let diff = TextDiff::from_lines(old, new);
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for op in diff.ops() {
        if op.tag() != similar::DiffTag::Equal {
            let new_range = op.new_range();
            let start = new_range.start.saturating_sub(CONTEXT);
            let end = (new_range.end + CONTEXT).min(lines.len());
            if start < end {
                if let Some(last) = ranges.last_mut()
                    && start <= last.1 + 1
                {
                    last.1 = last.1.max(end);
                } else {
                    ranges.push((start, end));
                }
            }
        }
    }

    if ranges.is_empty() {
        return String::new();
    }

    let mut rendered: Vec<String> = Vec::new();
    for (i, (start, end)) in ranges.iter().enumerate() {
        if i > 0 {
            rendered.push("  ...".to_string());
        }
        for (idx, line) in lines.iter().enumerate().take(*end).skip(*start) {
            rendered.push(format!("{:>4} | {line}", idx + 1));
        }
    }

    if rendered.len() > MAX_SNIPPET_LINES {
        let omitted = rendered.len() - (MAX_SNIPPET_LINES - 1);
        rendered.truncate(MAX_SNIPPET_LINES - 1);
        rendered.push(format!("  [... +{omitted} more lines ...]"));
    }

    rendered.join("\n")
}

fn split_line_range(
    content: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> (&str, &str, &str, usize) {
    if start_line.is_none() && end_line.is_none() {
        return ("", content, "", 1);
    }
    let mut offsets = vec![0usize];
    for (idx, b) in content.bytes().enumerate() {
        if b == b'\n' {
            offsets.push(idx + 1);
        }
    }
    let total_lines = offsets.len().max(1);
    let s_line = start_line.unwrap_or(1).clamp(1, total_lines);
    let e_line = end_line.unwrap_or(total_lines).clamp(s_line, total_lines);

    let start_byte = offsets[s_line - 1];
    let end_byte = if e_line < offsets.len() {
        offsets[e_line]
    } else {
        content.len()
    };

    (
        &content[..start_byte],
        &content[start_byte..end_byte],
        &content[end_byte..],
        s_line,
    )
}

fn apply_edit(
    haystack: &str,
    old_str: &str,
    new_str: &str,
    replace_all: bool,
    base_line: usize,
) -> Result<String, String> {
    let matches: Vec<usize> = haystack.match_indices(old_str).map(|(i, _)| i).collect();
    if matches.len() == 1 {
        return Ok(haystack.replacen(old_str, new_str, 1));
    }
    if matches.len() > 1 {
        if replace_all {
            return Ok(haystack.replace(old_str, new_str));
        }
        let line_nums: Vec<String> = matches
            .iter()
            .map(|&idx| (base_line + haystack[..idx].matches('\n').count()).to_string())
            .collect();
        return Err(format!(
            "Ambiguous edit: `old_str` matched {} times at lines [{}]. Narrow with `start_line`/`end_line`, include more context, or set `replace_all: true`.",
            matches.len(),
            line_nums.join(", ")
        ));
    }

    // One automatic whitespace/indentation-normalized retry.
    if let Some(updated) = try_whitespace_normalized_replace(haystack, old_str, new_str) {
        return Ok(updated);
    }

    // Fuzzy closest-match snippet hint using `similar`.
    let hint = find_closest_snippet(haystack, old_str, base_line);
    Err(format!(
        "`old_str` not found in file (exact and whitespace-normalized match failed).\n{hint}"
    ))
}

fn try_whitespace_normalized_replace(
    haystack: &str,
    old_str: &str,
    new_str: &str,
) -> Option<String> {
    let target_lines: Vec<&str> = old_str.lines().collect();
    if target_lines.is_empty() {
        return None;
    }
    let hay_lines: Vec<&str> = haystack.split_inclusive('\n').collect();
    let norm_target: Vec<String> = target_lines.iter().map(|l| normalize_ws(l)).collect();
    let norm_hay: Vec<String> = hay_lines
        .iter()
        .map(|l| normalize_ws(l.trim_end_matches(&['\r', '\n'][..])))
        .collect();

    if norm_target.len() > norm_hay.len() {
        return None;
    }

    let mut found: Option<usize> = None;
    for start in 0..=(norm_hay.len() - norm_target.len()) {
        if norm_hay[start..start + norm_target.len()] == norm_target[..] {
            if found.is_some() {
                // Ambiguous even after normalization; refuse to guess.
                return None;
            }
            found = Some(start);
        }
    }

    let start = found?;
    let end = start + norm_target.len();
    let ends_with_newline = hay_lines[end - 1].ends_with('\n');

    // Compute base indentation delta from first non-empty line.
    let hay_indent = hay_lines
        .iter()
        .skip(start)
        .take(norm_target.len())
        .find(|l| !l.trim().is_empty())
        .map(|l| leading_ws(l))
        .unwrap_or("");
    let old_indent = target_lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| leading_ws(l))
        .unwrap_or("");

    let mut replacement = String::new();
    for line in new_str.lines() {
        if line.is_empty() {
            replacement.push('\n');
        } else if let Some(stripped) = line.strip_prefix(old_indent) {
            replacement.push_str(hay_indent);
            replacement.push_str(stripped);
            replacement.push('\n');
        } else {
            replacement.push_str(line);
            replacement.push('\n');
        }
    }
    if !ends_with_newline && replacement.ends_with('\n') && !new_str.ends_with('\n') {
        replacement.pop();
    }

    let mut out = String::new();
    for l in &hay_lines[..start] {
        out.push_str(l);
    }
    out.push_str(&replacement);
    for l in &hay_lines[end..] {
        out.push_str(l);
    }
    Some(out)
}

fn normalize_ws(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn leading_ws(line: &str) -> &str {
    let trimmed = line.trim_start_matches([' ', '\t']);
    &line[..line.len() - trimmed.len()]
}

fn find_closest_snippet(haystack: &str, needle: &str, base_line: usize) -> String {
    let hay_lines: Vec<&str> = haystack.lines().collect();
    let needle_lines: Vec<&str> = needle.lines().collect();
    if hay_lines.is_empty() || needle_lines.is_empty() {
        return "Closest match: (empty file or query)".to_string();
    }
    let window = needle_lines.len().min(hay_lines.len());
    let mut best_score = -1.0_f32;
    let mut best_start = 0usize;

    for start in 0..=(hay_lines.len() - window) {
        let candidate = hay_lines[start..start + window].join("\n");
        let score = TextDiff::from_chars(candidate.as_str(), needle).ratio();
        if score > best_score {
            best_score = score;
            best_start = start;
        }
    }

    let ctx_start = best_start.saturating_sub(1);
    let ctx_end = (best_start + window + 1).min(hay_lines.len());
    let mut out = format!(
        "Closest match (similarity {:.0}%, lines {}-{}):",
        best_score * 100.0,
        base_line + ctx_start,
        base_line + ctx_end.saturating_sub(1)
    );
    for (idx, line) in hay_lines[ctx_start..ctx_end].iter().enumerate() {
        out.push_str(&format!("\n{:>4} | {line}", base_line + ctx_start + idx));
    }
    out
}

pub fn compute_unified_diff(path: &str, old: &str, new: &str) -> ProposedDiff {
    let diff = TextDiff::from_lines(old, new);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    let unified_diff = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    ProposedDiff {
        path: path.to_string(),
        unified_diff,
        added,
        removed,
    }
}
