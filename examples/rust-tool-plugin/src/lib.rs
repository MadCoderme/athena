use athena_plugin_sdk::{AthenaTool, HostContext, PluginToolOutput, ToolSpec};
use serde_json::{Value, json};

/// Example read-only tool computing line/word/char counts and a deterministic FNV-1a digest.
pub struct TextStatsTool;

impl AthenaTool for TextStatsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "text_stats".to_string(),
            description:
                "Compute line, word, character counts and an FNV-1a 64-bit hash for input text."
                    .to_string(),
            schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to analyze" }
                },
                "required": ["text"]
            }),
            is_read_only: true,
        }
    }

    fn execute(&self, _ctx: &HostContext, args: Value) -> Result<PluginToolOutput, String> {
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return Err("missing required string argument `text`".to_string());
        };
        let lines = text.lines().count();
        let words = text.split_whitespace().count();
        let chars = text.chars().count();
        let hash = fnv1a_64(text.as_bytes());
        Ok(PluginToolOutput::ok(format!(
            "lines={lines} words={words} chars={chars} fnv1a={hash:016x}"
        )))
    }
}

pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_stats_counts_and_hashes() {
        let out = TextStatsTool
            .execute(
                &HostContext::default(),
                json!({ "text": "hello world\nsecond line" }),
            )
            .expect("ok");
        assert!(out.content.starts_with("lines=2 words=4 chars=23 fnv1a="));
    }
}
