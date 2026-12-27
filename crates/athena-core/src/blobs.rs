use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::CoreError;
use crate::minify::{head_tail_clip, minify_tool_output};

/// Handle referencing a persisted full tool output inside `.athena/sessions/<id>/blobs/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobHandle {
    pub id: String,
    pub path: PathBuf,
    pub total_lines: usize,
    pub total_chars: usize,
}

#[derive(Debug, Clone)]
pub struct BatchEntry {
    pub call_id: String,
    pub name: String,
    pub content: String,
    pub raw_content: String,
    pub duration_ms: u64,
    pub truncated_chars: usize,
    pub is_error: bool,
}

/// Reversible artifact blob store preserving full raw tool/verifier outputs outside the
/// active prompt window so inline context stays compact without losing exact details.
#[derive(Debug, Clone)]
pub struct BlobStore {
    dir: PathBuf,
}

impl BlobStore {
    pub fn for_session(workspace_root: &Path, session_id: &str) -> Self {
        let dir = workspace_root
            .join(".athena")
            .join("sessions")
            .join(session_id)
            .join("blobs");
        Self { dir }
    }

    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes `raw` to `<dir>/<12-hex-sha256>.txt` and returns its retrieval handle.
    pub fn write_raw(&self, raw: &str) -> Result<BlobHandle, CoreError> {
        std::fs::create_dir_all(&self.dir)?;
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        let id = format!("{:x}", hasher.finalize())[..12].to_string();
        let path = self.dir.join(format!("{id}.txt"));
        if !path.exists() {
            std::fs::write(&path, raw)?;
        }
        Ok(BlobHandle {
            id,
            path,
            total_lines: raw.lines().count(),
            total_chars: raw.chars().count(),
        })
    }

    /// Minifies (for noisy tools) and, if the output exceeds `max_inline_chars`, stores
    /// the **full raw output** in the blob store and returns a compact summary with a
    /// `blob:<id>` retrieval handle.
    ///
    /// Returns `(inline_text, hidden_chars, optional_blob_id)`.
    pub fn compress_output(
        &self,
        tool_name: &str,
        raw: &str,
        rtk_minify: bool,
        max_inline_chars: usize,
    ) -> Result<(String, usize, Option<String>), CoreError> {
        // Never re-spill reads coming directly out of the blob store itself.
        if tool_name == "read_blob" {
            let (clipped, trunc) = head_tail_clip(raw, max_inline_chars.max(4_000));
            return Ok((clipped, trunc, None));
        }

        let should_minify =
            rtk_minify && matches!(tool_name, "bash" | "verifier" | "git_diff" | "search");
        let minified = if should_minify {
            let (m, _) = minify_tool_output(raw, usize::MAX / 2);
            m
        } else {
            raw.to_string()
        };

        let raw_chars = raw.chars().count();
        let min_chars = minified.chars().count();
        if min_chars <= max_inline_chars {
            return Ok((minified, 0, None));
        }

        let handle = self.write_raw(raw)?;
        let (summary, _) = head_tail_clip(&minified, max_inline_chars);
        let summary_chars = summary.chars().count();
        let hidden_chars = raw_chars.saturating_sub(summary_chars);
        let hidden_lines = handle.total_lines.saturating_sub(summary.lines().count());
        let inline = format!(
            "{summary}\n[Output compressed: {hidden_lines} lines / {hidden_chars} chars hidden. Full output saved at blob:{id}. Call read_blob(id=\"{id}\", start_line=1, end_line=100) if exact lines are needed.]",
            id = handle.id
        );
        Ok((inline, hidden_chars, Some(handle.id)))
    }

    /// Computes the effective combined character cap across all tool results in one
    /// parallel batch, factoring in `model.max_request_tokens` when configured.
    pub fn effective_batch_cap(
        max_batch_tool_chars: usize,
        max_request_tokens: Option<u64>,
    ) -> usize {
        if let Some(tok) = max_request_tokens
            && tok > 0
        {
            let from_model = ((tok as f64) * 4.0 * 0.45) as usize;
            return max_batch_tool_chars.min(from_model.max(1_500));
        }
        max_batch_tool_chars
    }

    /// Enforces a per-batch total character cap across a parallel read-only tool batch.
    /// Keeps smaller/highest-priority outputs inline and overflows the largest outputs
    /// into blob files, returning any newly created blob IDs.
    pub fn enforce_batch_budget(
        &self,
        entries: &mut [BatchEntry],
        max_batch_tool_chars: usize,
        max_request_tokens: Option<u64>,
    ) -> Result<Vec<String>, CoreError> {
        let cap = Self::effective_batch_cap(max_batch_tool_chars, max_request_tokens);
        let mut spilled_indices = std::collections::BTreeSet::new();
        let mut new_ids = Vec::new();

        loop {
            let total: usize = entries.iter().map(|e| e.content.chars().count()).sum();
            if total <= cap {
                break;
            }
            let Some((idx, _)) = entries
                .iter()
                .enumerate()
                .filter(|(i, e)| !spilled_indices.contains(i) && e.name != "read_blob")
                .max_by_key(|(_, e)| e.content.chars().count())
            else {
                break;
            };
            let current_len = entries[idx].content.chars().count();
            if current_len <= 400 {
                break;
            }

            spilled_indices.insert(idx);
            let handle = self.write_raw(&entries[idx].raw_content)?;
            let preview_cap = (cap / entries.len().max(1)).clamp(300, 1_200);
            let preview = first_lines_preview(&entries[idx].raw_content, 30, preview_cap);
            let prev_len = entries[idx].raw_content.chars().count();
            let kept_len = preview.chars().count();
            entries[idx].truncated_chars = prev_len.saturating_sub(kept_len);
            entries[idx].content = format!(
                "{preview}\n[Batch budget overflow: {} lines / {prev_len} chars saved at blob:{id}. Call read_blob(id=\"{id}\", start_line=1, end_line=100) if exact lines are needed.]",
                handle.total_lines,
                id = handle.id
            );
            new_ids.push(handle.id);
        }

        Ok(new_ids)
    }
}

fn first_lines_preview(raw: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, line) in raw.lines().enumerate() {
        if idx >= max_lines {
            break;
        }
        let add = if idx == 0 {
            line.to_string()
        } else {
            format!("\n{line}")
        };
        if out.chars().count() + add.chars().count() > max_chars {
            let remain = max_chars.saturating_sub(out.chars().count());
            if remain > 3 {
                out.extend(add.chars().take(remain));
            }
            break;
        }
        out.push_str(&add);
    }
    out
}
