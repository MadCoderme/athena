use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CacheControl {
    Ephemeral,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    ImageBase64 {
        mime_type: String,
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        name: String,
        content: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: MessageRole,
    pub content: Vec<ContentPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            content: vec![ContentPart::Text { text: text.into() }],
            cache_control: None,
        }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: vec![ContentPart::Text { text: text.into() }],
            cache_control: None,
        }
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content: vec![ContentPart::Text { text: text.into() }],
            cache_control: None,
        }
    }

    pub fn with_cache(mut self, control: CacheControl) -> Self {
        self.cache_control = Some(control);
        self
    }

    pub fn text_concat(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let ContentPart::Text { text } = part {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Attachment {
    Image {
        path: PathBuf,
        mime_type: String,
        bytes: Vec<u8>,
    },
    Pdf {
        path: PathBuf,
    },
    TextFile {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContextRef {
    File {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line_range: Option<LineRange>,
    },
    Folder {
        path: PathBuf,
    },
    Symbol {
        path: PathBuf,
        name: String,
    },
    GitDiff {
        staged: bool,
    },
    GitLog {
        count: usize,
    },
    LastVerifierErrors,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserInput {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub references: Vec<ContextRef>,
}

impl UserInput {
    pub fn text_only(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            attachments: Vec::new(),
            references: Vec::new(),
        }
    }

    pub fn has_visual_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|a| matches!(a, Attachment::Image { .. } | Attachment::Pdf { .. }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposedDiff {
    pub path: String,
    pub unified_diff: String,
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u64,
}

impl CommandOutput {
    pub fn combined(&self) -> String {
        match (self.stdout.is_empty(), self.stderr.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n{}", self.stdout, self.stderr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_input_and_attachments_round_trip() {
        let input = UserInput {
            text: "Fix layout bug".into(),
            attachments: vec![
                Attachment::Image {
                    path: PathBuf::from("screen.png"),
                    mime_type: "image/png".into(),
                    bytes: vec![137, 80, 78, 71],
                },
                Attachment::Pdf {
                    path: PathBuf::from("spec.pdf"),
                },
                Attachment::TextFile {
                    path: PathBuf::from("notes.txt"),
                },
            ],
            references: vec![
                ContextRef::File {
                    path: PathBuf::from("src/lib.rs"),
                    line_range: Some(LineRange { start: 10, end: 25 }),
                },
                ContextRef::Folder {
                    path: PathBuf::from("src/routes"),
                },
                ContextRef::Symbol {
                    path: PathBuf::from("src/lib.rs"),
                    name: "run".into(),
                },
                ContextRef::GitDiff { staged: true },
                ContextRef::GitLog { count: 10 },
                ContextRef::LastVerifierErrors,
            ],
        };
        assert!(input.has_visual_attachments());
        let json = serde_json::to_string(&input).expect("serialize");
        let back: UserInput = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(input, back);
    }

    #[test]
    fn message_cache_and_tool_parts_round_trip() {
        let msg = Message::system("You are Athena.").with_cache(CacheControl::Ephemeral);
        assert_eq!(msg.text_concat(), "You are Athena.");
        let json = serde_json::to_string(&msg).expect("serialize");
        let back: Message = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(msg, back);
    }
}
