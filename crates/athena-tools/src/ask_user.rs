use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

/// Read-only HITL tool allowing the agent to ask the user a structured clarifying question
/// when a requirement has genuinely ambiguous design choices.
///
/// Intercepted directly by `athena-core`'s `InteractionHandler::ask_user` loop.
pub struct AskUserTool;

#[async_trait]
impl ToolPlugin for AskUserTool {
    fn name(&self) -> &str {
        "ask_user"
    }

    fn description(&self) -> &str {
        "Ask the user a structured clarifying question with optional multiple-choice options when a requirement has genuinely ambiguous design choices."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "Clear, concise clarifying question for the user."
                },
                "options": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of concise choices (e.g. [\"REST\", \"GraphQL\"])."
                },
                "allow_freeform": {
                    "type": "boolean",
                    "description": "Whether the user may type a custom answer (default true)."
                }
            },
            "required": ["question"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, _ctx: &ToolContext, _args: Value) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::err(
            "ask_user must be executed through an interactive InteractionHandler loop.".to_string(),
        ))
    }
}
