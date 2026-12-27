use std::path::{Path, PathBuf};

use athena_types::{Attachment, CacheControl, ContentPart, ContextConfig, Message, MessageRole};

use crate::CoreError;
use crate::minify::{head_tail_clip, minify_tool_output};

/// State passed to `ContextStrategy::prepare_messages` before each LLM call.
#[derive(Debug, Clone)]
pub struct ContextState {
    pub system_prompt: String,
    pub repo_map: Option<String>,
    pub task_spec: String,
    pub packet: Option<String>,
    pub attachments: Vec<Attachment>,
    pub history: Vec<Message>,
}

/// Composable context preparation & tool-output minification strategy.
pub trait ContextStrategy: Send + Sync {
    fn prepare_messages(&self, state: &mut ContextState) -> Vec<Message>;
    fn process_tool_output(&self, tool_name: &str, raw: &str) -> (String, usize);
}

/// Default prompt-cache aligned strategy with RTK log minification and head/tail clipping.
/// Message order is strictly:
/// `[System + Stable Repo Map (cache breakpoint)] -> [Task Spec + Packet + Attachments (cache breakpoint)] -> [Append-Only Turn History]`.
#[derive(Debug, Clone)]
pub struct DefaultContextStrategy {
    pub prompt_cache_align: bool,
    pub rtk_log_minify: bool,
    pub max_tool_output_chars: usize,
}

impl DefaultContextStrategy {
    pub fn from_config(cfg: &ContextConfig) -> Self {
        Self {
            prompt_cache_align: cfg.prompt_cache_align,
            rtk_log_minify: cfg.rtk_log_minify,
            max_tool_output_chars: cfg.max_tool_output_chars,
        }
    }
}

impl ContextStrategy for DefaultContextStrategy {
    fn prepare_messages(&self, state: &mut ContextState) -> Vec<Message> {
        let mut messages = Vec::with_capacity(state.history.len() + 2);

        // 1. Immutable system + stable repo map prefix (cache breakpoint #1).
        let mut system_text = state.system_prompt.clone();
        if let Some(repo_map) = &state.repo_map
            && !repo_map.trim().is_empty()
        {
            system_text.push_str("\n\n## Repository Map\n");
            system_text.push_str(repo_map);
        }
        let mut sys_msg = Message::system(system_text);
        if self.prompt_cache_align {
            sys_msg = sys_msg.with_cache(CacheControl::Ephemeral);
        }
        messages.push(sys_msg);

        // 2. Task spec + compact handoff packet + attachments (cache breakpoint #2).
        let mut user_parts = Vec::new();
        let mut task_text = format!("## Task\n{}", state.task_spec);
        if let Some(packet) = &state.packet
            && !packet.trim().is_empty()
        {
            task_text.push_str("\n\n## Handoff Packet\n");
            task_text.push_str(packet);
        }
        user_parts.push(ContentPart::Text { text: task_text });

        for att in &state.attachments {
            match att {
                Attachment::Image {
                    mime_type, bytes, ..
                } => {
                    user_parts.push(ContentPart::ImageBase64 {
                        mime_type: mime_type.clone(),
                        data: encode_base64(bytes),
                    });
                }
                Attachment::Pdf { path } => {
                    user_parts.push(ContentPart::Text {
                        text: format!("[Attached PDF: {}]", path.display()),
                    });
                }
                Attachment::TextFile { path } => {
                    if let Ok(content) = std::fs::read_to_string(path) {
                        let (clipped, _) = head_tail_clip(&content, 4_000);
                        user_parts.push(ContentPart::Text {
                            text: format!(
                                "### Attached File: {}\n```\n{clipped}\n```",
                                path.display()
                            ),
                        });
                    } else {
                        user_parts.push(ContentPart::Text {
                            text: format!("[Attached text file (unreadable): {}]", path.display()),
                        });
                    }
                }
            }
        }

        let mut task_msg = Message {
            role: MessageRole::User,
            content: user_parts,
            cache_control: None,
        };
        if self.prompt_cache_align {
            task_msg = task_msg.with_cache(CacheControl::Ephemeral);
        }
        messages.push(task_msg);

        // 3. Append-only turn history (never mutates earlier messages mid-node).
        messages.extend(state.history.iter().cloned());
        messages
    }

    fn process_tool_output(&self, tool_name: &str, raw: &str) -> (String, usize) {
        let should_minify =
            self.rtk_log_minify && matches!(tool_name, "bash" | "verifier" | "git_diff");
        if should_minify {
            minify_tool_output(raw, self.max_tool_output_chars)
        } else {
            head_tail_clip(raw, self.max_tool_output_chars)
        }
    }
}

/// Persists a compact handoff packet to `.athena/sessions/<session_id>/packet.md`.
pub fn write_handoff_packet(
    workspace_root: &Path,
    session_id: &str,
    content: &str,
) -> Result<PathBuf, CoreError> {
    let dir = workspace_root
        .join(".athena")
        .join("sessions")
        .join(session_id);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("packet.md");
    std::fs::write(&path, content)?;
    Ok(path)
}

/// Reads the persisted handoff packet if present.
pub fn read_handoff_packet(workspace_root: &Path, session_id: &str) -> Option<String> {
    let path = workspace_root
        .join(".athena")
        .join("sessions")
        .join(session_id)
        .join("packet.md");
    std::fs::read_to_string(path).ok()
}

/// Compact pure-Rust RFC 4648 base64 encoder (avoids pulling an extra dependency).
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_cache_aligned_prefix_and_base64() {
        let strategy = DefaultContextStrategy::from_config(&ContextConfig::default());
        let mut state = ContextState {
            system_prompt: "SYS".into(),
            repo_map: Some("fn main()".into()),
            task_spec: "Fix bug".into(),
            packet: Some("Relevant: src/main.rs".into()),
            attachments: Vec::new(),
            history: vec![Message::assistant_text("ok")],
        };
        let msgs = strategy.prepare_messages(&mut state);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].cache_control, Some(CacheControl::Ephemeral));
        assert!(msgs[0].text_concat().contains("fn main()"));
        assert_eq!(msgs[1].cache_control, Some(CacheControl::Ephemeral));
        assert!(msgs[1].text_concat().contains("Relevant: src/main.rs"));
        assert_eq!(msgs[2].cache_control, None);
        assert_eq!(encode_base64(b"hi!"), "aGkh");
        assert_eq!(encode_base64(b"a"), "YQ==");
    }
}
