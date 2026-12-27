use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};

use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

const MAX_LINES_PER_READ: usize = 300;
const MAX_OUTPUT_CHARS: usize = 16_000;

/// Read-only tool to inspect reversible artifact blobs written by context compression.
/// Supports line ranges and optional regex filtering while strictly blocking path traversal.
pub struct ReadBlobTool;

pub fn validate_blob_id(id: &str) -> Result<&str, ToolError> {
    let trimmed = id.trim();
    let trimmed = trimmed.strip_prefix("blob:").unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(ToolError::InvalidArgs(
            "blob `id` must be 1..=64 ASCII hexadecimal characters".to_string(),
        ));
    }
    if !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ToolError::InvalidArgs(format!(
            "invalid blob id `{id}`: only ASCII hex characters are allowed"
        )));
    }
    Ok(trimmed)
}

#[async_trait]
impl ToolPlugin for ReadBlobTool {
    fn name(&self) -> &str {
        "read_blob"
    }

    fn description(&self) -> &str {
        "Read a compressed tool-output artifact saved at `blob:<id>` by line range or optional regex pattern."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Hexadecimal blob handle (without or with `blob:` prefix)."
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based starting line (default 1)."
                },
                "end_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based inclusive ending line (default start_line + 99)."
                },
                "pattern": {
                    "type": "string",
                    "description": "Optional regex pattern to grep matching lines (with 1-based line numbers) inside the blob."
                }
            },
            "required": ["id"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let raw_id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing required `id`".to_string()))?;
        let id = validate_blob_id(raw_id)?;

        let Some(blob_dir) = &ctx.blob_dir else {
            return Ok(ToolOutput::err(
                "Blob store is not configured for this tool context.".to_string(),
            ));
        };

        let path = blob_dir.join(format!("{id}.txt"));
        if !path.is_file() {
            return Ok(ToolOutput::err(format!("Blob `{id}` not found.")));
        }

        let content = tokio::fs::read_to_string(&path).await?;
        let lines: Vec<&str> = content.lines().collect();
        let total_lines = lines.len();

        if let Some(pattern) = args
            .get("pattern")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let re = Regex::new(pattern)
                .map_err(|e| ToolError::InvalidArgs(format!("invalid regex `{pattern}`: {e}")))?;
            let mut matches = Vec::new();
            let mut total_matches = 0usize;
            for (idx, line) in lines.iter().enumerate() {
                if re.is_match(line) {
                    total_matches += 1;
                    if matches.len() < MAX_LINES_PER_READ {
                        matches.push(format!("{}| {line}", idx + 1));
                    }
                }
            }
            if matches.is_empty() {
                return Ok(ToolOutput::ok(format!(
                    "blob:{id} ({total_lines} lines): no matches for /{pattern}/"
                )));
            }
            let mut body = format!(
                "blob:{id} ({total_matches} matches across {total_lines} lines for /{pattern}/):\n{}",
                matches.join("\n")
            );
            if total_matches > matches.len() {
                body.push_str(&format!(
                    "\n[... {} more matches omitted; narrow pattern]",
                    total_matches - matches.len()
                ));
            }
            if body.len() > MAX_OUTPUT_CHARS {
                body.truncate(MAX_OUTPUT_CHARS);
                body.push_str("\n[... output truncated]");
            }
            return Ok(ToolOutput::ok(body));
        }

        let start = args
            .get("start_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(1)
            .max(1);
        let default_end = start.saturating_add(99);
        let requested_end = args
            .get("end_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(default_end)
            .max(start);
        let capped_end = requested_end
            .min(start.saturating_add(MAX_LINES_PER_READ - 1))
            .min(total_lines);

        if total_lines == 0 {
            return Ok(ToolOutput::ok(format!("blob:{id} is empty.")));
        }
        if start > total_lines {
            return Ok(ToolOutput::ok(format!(
                "blob:{id} has {total_lines} lines; start_line {start} is past EOF."
            )));
        }

        let mut out_lines = Vec::with_capacity(capped_end - start + 1);
        for (i, line) in lines[start - 1..capped_end].iter().enumerate() {
            out_lines.push(format!("{}| {line}", start + i));
        }
        let mut body = format!(
            "blob:{id} (lines {start}-{capped_end} of {total_lines}):\n{}",
            out_lines.join("\n")
        );
        if capped_end < total_lines {
            body.push_str(&format!(
                "\n[... lines {}-{total_lines} remain in blob:{id}]",
                capped_end + 1
            ));
        }
        if body.len() > MAX_OUTPUT_CHARS {
            let mut cut = MAX_OUTPUT_CHARS;
            while cut > 0 && !body.is_char_boundary(cut) {
                cut -= 1;
            }
            body.truncate(cut);
            body.push_str("\n[... output truncated; request a smaller line range]");
        }
        Ok(ToolOutput::ok(body))
    }
}
