use std::io::Write;
use std::process::{Command, Stdio};

use crate::tui::app::TranscriptEntry;

/// Copies `text` to the system clipboard using native OS CLIs in priority order,
/// and also emits OSC-52 as fallback for SSH/remote terminals.
/// Returns a human-readable label of the method that succeeded.
pub fn copy_to_clipboard(text: &str) -> String {
    let mut method = None;

    #[cfg(not(target_os = "windows"))]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];
    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[("clip", &[])];

    for (bin, args) in candidates {
        if try_pipe_stdin(bin, args, text.as_bytes()) {
            method = Some((*bin).to_string());
            break;
        }
    }

    emit_osc52(text);
    method.unwrap_or_else(|| "OSC-52".to_string())
}

fn try_pipe_stdin(bin: &str, args: &[&str], bytes: &[u8]) -> bool {
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(bytes).is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    child.wait().is_ok_and(|s| s.success())
}

fn emit_osc52(text: &str) {
    let encoded = base64_encode(text.as_bytes());
    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "\x1b]52;c;{encoded}\x07");
    let _ = stdout.flush();
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Extracts the body of the last fenced code block (```` ``` ````) from Markdown.
pub fn extract_last_code_block(markdown: &str) -> Option<String> {
    let mut in_fence = false;
    let mut current = Vec::new();
    let mut last_block: Option<String> = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_fence {
                last_block = Some(current.join("\n"));
                current.clear();
                in_fence = false;
            } else {
                in_fence = true;
                current.clear();
            }
            continue;
        }
        if in_fence {
            current.push(line);
        }
    }
    last_block
}

/// Exports the visible TUI transcript as clean plain Markdown with zero ANSI
/// escape sequences or box-drawing borders. Returns `(markdown, message_count)`.
pub fn export_transcript_markdown(entries: &[TranscriptEntry]) -> (String, usize) {
    let mut out = String::new();
    let mut msg_count = 0usize;

    for entry in entries {
        match entry {
            TranscriptEntry::User { text, chips } => {
                msg_count += 1;
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str("## You\n\n");
                out.push_str(text.trim_end());
                out.push('\n');
                if !chips.is_empty() {
                    let labels: Vec<String> = chips
                        .iter()
                        .map(|(l, _)| {
                            if l.starts_with('@') {
                                l.clone()
                            } else {
                                format!("@{l}")
                            }
                        })
                        .collect();
                    out.push_str(&format!("\nContext: {}\n", labels.join(" ")));
                }
            }
            TranscriptEntry::Assistant { text } => {
                if text.trim().is_empty() {
                    continue;
                }
                msg_count += 1;
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str("## Athena\n\n");
                out.push_str(text.trim_end());
                out.push('\n');
            }
            TranscriptEntry::ToolBatch { tools, .. } => {
                for t in tools {
                    let mark = match t.ok {
                        Some(true) => "ok",
                        Some(false) => "error",
                        None => "pending",
                    };
                    let args = t.args_preview.trim();
                    if args.is_empty() {
                        out.push_str(&format!("- `{}` ({mark})\n", t.name));
                    } else {
                        out.push_str(&format!("- `{}` `{args}` ({mark})\n", t.name));
                    }
                }
            }
            TranscriptEntry::Diff {
                path,
                unified_diff,
                added,
                removed,
            } => {
                out.push_str(&format!("\n### Diff: `{path}` (+{added} / -{removed})\n\n"));
                out.push_str("```diff\n");
                out.push_str(unified_diff.trim_end());
                out.push_str("\n```\n");
            }
            TranscriptEntry::BtwCard { question, answer } => {
                out.push_str(&format!("\n### /btw: {question}\n\n"));
                out.push_str(answer.trim_end());
                out.push('\n');
            }
            TranscriptEntry::Verifier {
                command, passed, ..
            } => {
                let status = if *passed { "passed" } else { "failed" };
                out.push_str(&format!("- verify `{command}`: {status}\n"));
            }
            TranscriptEntry::NodeBanner { .. }
            | TranscriptEntry::Thinking { .. }
            | TranscriptEntry::Timing { .. }
            | TranscriptEntry::Notice { .. }
            | TranscriptEntry::TurnHud { .. } => {}
        }
    }

    (out.trim_end().to_string() + "\n", msg_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::ToolItemState;

    #[test]
    fn extract_last_code_block_returns_final_fenced_body() {
        let md =
            "Intro\n```rust\nlet a = 1;\n```\nMiddle\n```ts\nconst b = 2;\nreturn b;\n```\nOutro";
        assert_eq!(
            extract_last_code_block(md).as_deref(),
            Some("const b = 2;\nreturn b;")
        );
        assert_eq!(extract_last_code_block("no code here"), None);
    }

    #[test]
    fn export_transcript_markdown_is_clean_and_has_zero_ansi_or_box_chars() {
        let entries = vec![
            TranscriptEntry::User {
                text: "Add HMAC signing".into(),
                chips: vec![("@src/app.ts".into(), 200)],
            },
            TranscriptEntry::ToolBatch {
                parallel: true,
                tools: vec![ToolItemState {
                    call_id: "1".into(),
                    name: "read_file".into(),
                    args_preview: "src/app.ts".into(),
                    duration_ms: Some(2),
                    truncated_chars: 0,
                    ok: Some(true),
                    summary: "ok".into(),
                }],
            },
            TranscriptEntry::Assistant {
                text: "Done:\n```ts\nconst sig = sign(body);\n```".into(),
            },
        ];

        let (md, count) = export_transcript_markdown(&entries);
        assert_eq!(count, 2);
        assert!(md.contains("## You\n\nAdd HMAC signing"));
        assert!(md.contains("Context: @src/app.ts"));
        assert!(md.contains("- `read_file` `src/app.ts` (ok)"));
        assert!(md.contains("## Athena\n\nDone:"));
        assert!(md.contains("```ts\nconst sig = sign(body);\n```"));
        assert!(!md.contains('\x1b'));
        assert!(!md.contains('┃'));
        assert!(!md.contains('┌'));
        assert!(!md.contains('│'));
    }
}
