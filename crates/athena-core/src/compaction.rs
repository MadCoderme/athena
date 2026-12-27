use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use athena_types::{ContentPart, Message, MessageRole};

use crate::CoreError;
use crate::blobs::BlobStore;

/// Structured state captured in `.athena/sessions/<id>/checkpoint.md` during
/// high-water threshold compaction, auto-413 recovery, or explicit `/compact`.
#[derive(Debug, Clone, Default)]
pub struct CheckpointMetadata {
    pub original_goal: String,
    pub modified_files: BTreeSet<String>,
    pub file_summaries: BTreeMap<String, String>,
    pub touched_symbols: BTreeSet<String>,
    pub decisions: Vec<String>,
    pub verifier_status: Option<String>,
    pub error_signatures: Vec<String>,
    pub blob_handles: BTreeSet<String>,
    pub next_steps: Vec<String>,
    pub missing_items: Vec<String>,
    pub workspace_files: Vec<String>,
    pub ast_symbol_map: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompactionOutcome {
    pub before_tokens: u64,
    pub after_tokens: u64,
    pub checkpoint_path: PathBuf,
    pub compacted_history: Vec<Message>,
}

/// Fast deterministic token estimate (`~4 chars / token`) used when provider usage
/// is unavailable or for measuring post-compaction message size.
pub fn estimate_messages_tokens(messages: &[Message]) -> u64 {
    let mut chars = 0usize;
    for msg in messages {
        for part in &msg.content {
            match part {
                ContentPart::Text { text } => chars += text.len(),
                ContentPart::Thinking { thinking } => chars += thinking.len(),
                ContentPart::ToolUse { name, input, .. } => {
                    chars += name.len() + input.to_string().len();
                }
                ContentPart::ToolResult { name, content, .. } => {
                    chars += name.len() + content.len();
                }
                ContentPart::ImageBase64 { .. } => chars += 1_000,
            }
        }
    }
    (chars as u64).div_ceil(4)
}

/// Formats the structured anchor checkpoint markdown document.
pub fn format_checkpoint_markdown(
    meta: &CheckpointMetadata,
    evicted_messages: &[Message],
) -> String {
    let mut md = String::new();
    md.push_str("# Athena Session Checkpoint\n\n");

    md.push_str("## Original User Task\n");
    if meta.original_goal.trim().is_empty() {
        md.push_str("(not specified)\n");
    } else {
        md.push_str(meta.original_goal.trim());
        md.push('\n');
    }

    md.push_str("\n## Files Already Created / Modified\n");
    if meta.modified_files.is_empty() {
        md.push_str("- (none yet)\n");
    } else {
        for f in &meta.modified_files {
            if let Some(summary) = meta.file_summaries.get(f).filter(|s| !s.trim().is_empty()) {
                let first = summary.lines().next().unwrap_or(summary).trim();
                md.push_str(&format!("- `{f}` — {first}\n"));
            } else {
                md.push_str(&format!("- `{f}`\n"));
            }
        }
    }

    md.push_str("\n## What Is Still Missing / Immediate Next Step\n");
    if meta.missing_items.is_empty() && meta.next_steps.is_empty() {
        md.push_str(
            "- Continue fulfilling the original user task using the files and handles above.\n",
        );
    } else {
        for item in &meta.missing_items {
            md.push_str(&format!("- Missing: {item}\n"));
        }
        for step in &meta.next_steps {
            md.push_str(&format!("- Next: {step}\n"));
        }
    }
    md.push_str("- Do NOT re-read already-verified files unless editing them.\n");

    if !meta.touched_symbols.is_empty() {
        md.push_str("\n## Touched Symbols\n");
        for sym in &meta.touched_symbols {
            md.push_str(&format!("- `{sym}`\n"));
        }
    }

    if !meta.decisions.is_empty() {
        md.push_str("\n## Key Decisions & HITL Clarifications\n");
        for d in &meta.decisions {
            md.push_str(&format!("- {d}\n"));
        }
    }

    md.push_str("\n## Verifier Status\n");
    if let Some(status) = &meta.verifier_status {
        md.push_str(&format!("- {status}\n"));
    } else {
        md.push_str("- (not run yet)\n");
    }
    if !meta.error_signatures.is_empty() {
        md.push_str("- Unresolved error signatures:\n");
        for sig in &meta.error_signatures {
            md.push_str(&format!("  - `{sig}`\n"));
        }
    }

    if !meta.blob_handles.is_empty() {
        md.push_str("\n## Artifact Blob Handles\n");
        for id in &meta.blob_handles {
            md.push_str(&format!(
                "- `blob:{id}` (call `read_blob(id=\"{id}\", ...)` for exact lines)\n"
            ));
        }
    }

    md.push_str("\n## Next Steps\n");
    if meta.next_steps.is_empty() {
        md.push_str(
            "- Continue fulfilling the original goal using the modified files and handles above.\n",
        );
    } else {
        for step in &meta.next_steps {
            md.push_str(&format!("- {step}\n"));
        }
    }

    if !meta.workspace_files.is_empty() {
        md.push_str("\n## Workspace Files\n");
        for f in &meta.workspace_files {
            md.push_str(&format!("- `{f}`\n"));
        }
    }

    if let Some(ast_map) = &meta.ast_symbol_map
        && !ast_map.trim().is_empty()
    {
        md.push_str("\n## AST Symbol Map\n```\n");
        md.push_str(ast_map.trim());
        md.push_str("\n```\n");
    }

    // Include concise excerpts of recent evicted assistant/user turns for continuity.
    let excerpts: Vec<String> = evicted_messages
        .iter()
        .filter(|m| matches!(m.role, MessageRole::User | MessageRole::Assistant))
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|m| {
            let txt = m.text_concat();
            let trimmed = txt.trim();
            if trimmed.is_empty() {
                return None;
            }
            let snippet = if trimmed.chars().count() > 280 {
                format!("{}...", trimmed.chars().take(277).collect::<String>())
            } else {
                trimmed.to_string()
            };
            let role = match m.role {
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
                _ => "note",
            };
            Some(format!("- **{role}**: {snippet}"))
        })
        .collect();
    if !excerpts.is_empty() {
        md.push_str("\n## Compacted Turn Highlights\n");
        for line in excerpts {
            md.push_str(&line);
            md.push('\n');
        }
    }

    md
}

/// Writes `.athena/sessions/<session_id>/checkpoint.md` and replaces older history with
/// `[Anchor Checkpoint Message] + [Last keep_recent_turns * 2 Messages]`.
pub fn compact_session_history(
    workspace_root: &Path,
    session_id: &str,
    history: &[Message],
    meta: &CheckpointMetadata,
    keep_recent_turns: usize,
    reported_before_tokens: Option<u64>,
) -> Result<CompactionOutcome, CoreError> {
    let keep_msgs = keep_recent_turns.saturating_mul(2).min(history.len());
    let mut split_at = history.len().saturating_sub(keep_msgs);

    // Avoid splitting an Assistant ToolUse message from its following Tool result message.
    while split_at > 0
        && history
            .get(split_at)
            .is_some_and(|m| m.role == MessageRole::Tool)
    {
        split_at -= 1;
    }

    let (evicted, kept) = history.split_at(split_at);
    let mut enriched_meta = meta.clone();
    if enriched_meta.workspace_files.is_empty() {
        enriched_meta.workspace_files = collect_workspace_source_files(workspace_root, 60);
    }
    if enriched_meta.ast_symbol_map.is_none() {
        let map = athena_tools::ast::build_repo_map(workspace_root, 1_500);
        if !map.trim().is_empty() {
            enriched_meta.ast_symbol_map = Some(map);
        }
    }
    let md = format_checkpoint_markdown(&enriched_meta, evicted);

    let dir = workspace_root
        .join(".athena")
        .join("sessions")
        .join(session_id);
    std::fs::create_dir_all(&dir)?;
    let checkpoint_path = dir.join("checkpoint.md");
    std::fs::write(&checkpoint_path, &md)?;

    let before_tokens = reported_before_tokens
        .filter(|t| *t > 0)
        .unwrap_or_else(|| estimate_messages_tokens(history));

    let anchor_msg = Message::user_text(format!(
        "[Compacted Session Anchor — saved at {}]\n\n{md}",
        checkpoint_path.display()
    ));
    let mut compacted_history = Vec::with_capacity(kept.len() + 1);
    compacted_history.push(anchor_msg);
    compacted_history.extend(kept.iter().cloned());

    let after_tokens = estimate_messages_tokens(&compacted_history);

    Ok(CompactionOutcome {
        before_tokens,
        after_tokens,
        checkpoint_path,
        compacted_history,
    })
}

/// Checks whether the last reported input tokens crossed either the high-water
/// context-window percentage threshold or the absolute soft token cap.
pub fn should_compact(
    last_input_tokens: u64,
    context_window: u64,
    threshold_pct: u8,
    compaction_max_tokens: u64,
) -> bool {
    if last_input_tokens == 0 {
        return false;
    }
    let pct_trigger = if context_window > 0 && threshold_pct > 0 {
        Some(context_window.saturating_mul(threshold_pct.min(100) as u64) / 100)
    } else {
        None
    };
    let abs_trigger = (compaction_max_tokens > 0).then_some(compaction_max_tokens);
    let trigger = match (pct_trigger, abs_trigger) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return false,
    };
    trigger > 0 && last_input_tokens >= trigger
}

/// Aggressive checkpoint compaction triggered automatically on HTTP `413` / TPM overflow.
/// Spills large `ToolResult` entries in kept turns to `blob_store` and reduces history
/// until it fits comfortably under `limit_tokens * 0.75` (or `4_500` tokens if unknown).
pub fn aggressive_compact_for_413(
    workspace_root: &Path,
    session_id: &str,
    history: &[Message],
    meta: &CheckpointMetadata,
    blob_store: &BlobStore,
    limit_tokens: Option<u64>,
) -> Result<CompactionOutcome, CoreError> {
    let target_tokens = limit_tokens
        .filter(|l| *l > 0)
        .map(|l| (l.saturating_mul(3) / 4).max(800))
        .unwrap_or(4_500);
    let before_tokens = estimate_messages_tokens(history);

    // First spill any large ToolResult (> 600 chars) in history to blobs.
    let mut shrunk = history.to_vec();
    let mut meta_copy = meta.clone();
    for msg in &mut shrunk {
        for part in &mut msg.content {
            if let ContentPart::ToolResult { content, .. } = part
                && content.chars().count() > 600
                && let Ok(handle) = blob_store.write_raw(content)
            {
                let snippet: String = content.chars().take(240).collect();
                *content = format!(
                    "{snippet}...\n[Auto-413 compacted: {} lines saved at blob:{}. Use read_blob if needed.]",
                    handle.total_lines, handle.id
                );
                meta_copy.blob_handles.insert(handle.id);
            }
        }
    }

    // Try keeping 1 recent turn first; drop to 0 if still over target budget.
    let mut outcome = compact_session_history(
        workspace_root,
        session_id,
        &shrunk,
        &meta_copy,
        1,
        Some(before_tokens),
    )?;
    if outcome.after_tokens > target_tokens {
        outcome = compact_session_history(
            workspace_root,
            session_id,
            &shrunk,
            &meta_copy,
            0,
            Some(before_tokens),
        )?;
    }

    // If the anchor itself still exceeds the target budget, clip its body safely.
    if outcome.after_tokens > target_tokens
        && let Some(first) = outcome.compacted_history.first_mut()
        && let Some(ContentPart::Text { text }) = first.content.first_mut()
    {
        let max_chars = (target_tokens.saturating_mul(3)) as usize;
        if text.chars().count() > max_chars {
            let clipped: String = text.chars().take(max_chars).collect();
            *text = format!("{clipped}\n[... checkpoint clipped to fit 413 limit ...]");
            outcome.after_tokens = estimate_messages_tokens(&outcome.compacted_history);
        }
    }

    Ok(outcome)
}

fn collect_workspace_source_files(workspace_root: &Path, max_files: usize) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>, max_files: usize) {
        if depth > 5 || out.len() >= max_files {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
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
                if !athena_tools::DEFAULT_IGNORED_DIRS.contains(&name_str.as_ref()) {
                    walk(root, &path, depth + 1, out, max_files);
                }
            } else if path.is_file()
                && !athena_tools::is_sensitive_path(&path)
                && let Ok(rel) = path.strip_prefix(root)
            {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut files = Vec::new();
    walk(workspace_root, workspace_root, 0, &mut files, max_files);
    files.sort();
    files
}
