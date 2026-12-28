use std::path::PathBuf;

use async_trait::async_trait;
use athena_browser::{
    BrowserError, PageSummary, web_fetch, web_search, wrap_untrusted_web_content,
};
use athena_types::Attachment;
use serde_json::{Value, json};

use crate::{ToolContext, ToolError, ToolOutput, ToolPlugin};

fn format_page_summary(summary: &PageSummary) -> String {
    let mut header = format!(
        "URL: {}\nTitle: {}\nConsole errors: {} | Network errors: {}\n\n{}",
        summary.url,
        summary.title,
        summary.console_error_count,
        summary.network_error_count,
        summary.snapshot
    );
    if header.len() > 8_000 {
        header.truncate(8_000);
        header.push_str("\n…[snapshot truncated]");
    }
    wrap_untrusted_web_content(&summary.url, &header)
}

fn format_browser_err(err: BrowserError) -> ToolOutput {
    ToolOutput::err(err.to_string())
}

pub struct WebSearchTool;

#[async_trait]
impl ToolPlugin for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        "Search the web using the configured [browser.search] backend (default: DuckDuckGo)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search query" },
                "limit": { "type": "integer", "description": "Max results (default 5, max 10)" }
            },
            "required": ["query"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `query`".into()))?;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(5);
        match web_search(query, limit, &ctx.browser_config).await {
            Ok(results) if results.is_empty() => Ok(ToolOutput::ok(format!(
                "No search results found for `{query}`."
            ))),
            Ok(results) => {
                let mut body = String::new();
                for (i, r) in results.iter().enumerate() {
                    body.push_str(&format!("{}. **{}**\n   {}\n", i + 1, r.title, r.url));
                    if !r.snippet.trim().is_empty() {
                        body.push_str(&format!("   {}\n", r.snippet.trim()));
                    }
                }
                let framed =
                    wrap_untrusted_web_content(&format!("search:{query}"), body.trim_end());
                Ok(ToolOutput::ok(framed))
            }
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct WebFetchTool;

#[async_trait]
impl ToolPlugin for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetch a web page or HTTP resource cleanly as Markdown (SSRF-protected, 2MB cap, blob overflow)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "HTTP/HTTPS URL to fetch" },
                "max_chars": { "type": "integer", "description": "Max inline chars (default 8000)" }
            },
            "required": ["url"]
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `url`".into()))?;
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(8_000);
        match web_fetch(url, max_chars, &ctx.browser_config, ctx.blob_dir.as_deref()).await {
            Ok(out) => Ok(ToolOutput::ok(format!(
                "HTTP {} {}\n{}",
                out.status, out.url, out.content
            ))),
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserOpenTool;

#[async_trait]
impl ToolPlugin for BrowserOpenTool {
    fn name(&self) -> &str {
        "browser_open"
    }

    fn description(&self) -> &str {
        "Launch/reuse an isolated ephemeral Chromium session, navigate to URL, and return compact AX snapshot."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "URL to open" },
                "headless": { "type": "boolean", "description": "Override headless mode" },
                "viewport": { "type": "string", "description": "Viewport size e.g. \"1280x800\"" }
            },
            "required": ["url"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `url`".into()))?;
        let headless = args.get("headless").and_then(Value::as_bool);
        let viewport = args.get("viewport").and_then(Value::as_str);
        match ctx
            .browser_session
            .open(url, headless, viewport, &ctx.browser_config)
            .await
        {
            Ok(summary) => Ok(ToolOutput::ok(format_page_summary(&summary))),
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserSnapshotTool;

#[async_trait]
impl ToolPlugin for BrowserSnapshotTool {
    fn name(&self) -> &str {
        "browser_snapshot"
    }

    fn description(&self) -> &str {
        "Return compact accessibility snapshot with stable [e1], [e2] interactive refs."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "max_elements": { "type": "integer", "description": "Max interactive elements (default 80)" },
                "selector": { "type": "string", "description": "Optional CSS selector scope" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let max_elements = args
            .get("max_elements")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(80);
        let selector = args.get("selector").and_then(Value::as_str);
        match ctx.browser_session.snapshot(max_elements, selector).await {
            Ok(summary) => Ok(ToolOutput::ok(format_page_summary(&summary))),
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserActTool;

#[async_trait]
impl ToolPlugin for BrowserActTool {
    fn name(&self) -> &str {
        "browser_act"
    }

    fn description(&self) -> &str {
        "Interact with the active browser page using [eN] refs or CSS selectors, then return updated AX snapshot."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["click", "type", "fill", "press", "select", "hover", "scroll", "wait_for", "back", "reload"]
                },
                "target": { "type": "string", "description": "Ref like \"[e3]\" or CSS selector" },
                "value": { "type": "string", "description": "Text/key/scroll delta" },
                "timeout_ms": { "type": "integer", "description": "Timeout for wait_for (ms)" }
            },
            "required": ["action"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `action`".into()))?;
        let target = args.get("target").and_then(Value::as_str);
        let value = args.get("value").and_then(Value::as_str);
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(5_000);
        match ctx
            .browser_session
            .act(action, target, value, timeout_ms)
            .await
        {
            Ok(summary) => Ok(ToolOutput::ok(format_page_summary(&summary))),
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserScreenshotTool;

#[async_trait]
impl ToolPlugin for BrowserScreenshotTool {
    fn name(&self) -> &str {
        "browser_screenshot"
    }

    fn description(&self) -> &str {
        "Capture a PNG screenshot of the active page (scaled <= 1568px long edge) and save to session screenshots."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "full_page": { "type": "boolean", "description": "Capture beyond viewport" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let full_page = args
            .get("full_page")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let seq = ctx.browser_session.next_screenshot_seq();
        let screenshots_dir: PathBuf = ctx
            .blob_dir
            .as_deref()
            .and_then(|d| d.parent())
            .map(|p| p.join("screenshots"))
            .unwrap_or_else(|| ctx.runtime.root().join(".athena").join("screenshots"));
        let out_path = screenshots_dir.join(format!("{seq}.png"));
        match ctx.browser_session.screenshot(full_page, &out_path).await {
            Ok(shot) => {
                let bytes = std::fs::read(&shot.path).unwrap_or_default();
                let summary = format!(
                    "Saved screenshot: {} ({}x{}, {} bytes)",
                    shot.path.display(),
                    shot.width,
                    shot.height,
                    shot.bytes_len
                );
                Ok(ToolOutput::ok_with_attachment(
                    summary,
                    Attachment::Image {
                        path: shot.path,
                        mime_type: "image/png".to_string(),
                        bytes,
                    },
                ))
            }
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserLogsTool;

#[async_trait]
impl ToolPlugin for BrowserLogsTool {
    fn name(&self) -> &str {
        "browser_logs"
    }

    fn description(&self) -> &str {
        "Return buffered JS console errors, uncaught exceptions, and failed HTTP 4xx/5xx requests."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "clear": { "type": "boolean", "description": "Clear buffers after reading" }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
        match ctx.browser_session.logs(clear).await {
            Ok(logs) => Ok(ToolOutput::ok(logs)),
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserEvalTool;

#[async_trait]
impl ToolPlugin for BrowserEvalTool {
    fn name(&self) -> &str {
        "browser_eval"
    }

    fn description(&self) -> &str {
        "Evaluate JavaScript in the active browser page and return JSON value."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "expression": { "type": "string", "description": "JavaScript expression to evaluate" }
            },
            "required": ["expression"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let expr = args
            .get("expression")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `expression`".into()))?;
        match ctx.browser_session.eval(expr).await {
            Ok(val) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            )),
            Err(e) => Ok(format_browser_err(e)),
        }
    }
}

pub struct BrowserCloseTool;

#[async_trait]
impl ToolPlugin for BrowserCloseTool {
    fn name(&self) -> &str {
        "browser_close"
    }

    fn description(&self) -> &str {
        "Close the managed Chromium browser session and wipe its temporary profile."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, _args: Value) -> Result<ToolOutput, ToolError> {
        ctx.browser_session.close().await;
        Ok(ToolOutput::ok("Browser session closed."))
    }
}
