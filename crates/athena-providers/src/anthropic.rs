use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use athena_types::{
    CacheControl, ContentPart, MessageRole, ProviderKind, TokenUsage, ToolDefinition,
};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::pricing::PricingTable;
use crate::sse::{SseParser, send_with_retry};
use crate::{
    ChatRequest, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream, StopReason,
};

pub struct AnthropicAdapter {
    client: Client,
    base_url: String,
    api_key: String,
    pricing: PricingTable,
}

impl AnthropicAdapter {
    pub fn new(client: Client, base_url: String, api_key: String, pricing: PricingTable) -> Self {
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            pricing,
        }
    }

    fn build_payload(&self, req: &ChatRequest) -> Value {
        let mut system_blocks: Vec<Value> = Vec::new();
        let mut messages: Vec<Value> = Vec::new();

        for msg in &req.messages {
            match msg.role {
                MessageRole::System => {
                    let mut block = json!({
                        "type": "text",
                        "text": msg.text_concat(),
                    });
                    if req.prompt_cache_align && msg.cache_control == Some(CacheControl::Ephemeral)
                    {
                        block["cache_control"] = json!({ "type": "ephemeral" });
                    }
                    system_blocks.push(block);
                }
                MessageRole::User => {
                    let mut blocks: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => {
                                Some(json!({ "type": "text", "text": text }))
                            }
                            ContentPart::ImageBase64 { mime_type, data } => Some(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": mime_type,
                                    "data": data,
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    if req.prompt_cache_align
                        && msg.cache_control == Some(CacheControl::Ephemeral)
                        && let Some(last) = blocks.last_mut()
                    {
                        last["cache_control"] = json!({ "type": "ephemeral" });
                    }
                    if !blocks.is_empty() {
                        messages.push(json!({ "role": "user", "content": blocks }));
                    }
                }
                MessageRole::Assistant => {
                    let blocks: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => {
                                Some(json!({ "type": "text", "text": text }))
                            }
                            ContentPart::Thinking { thinking } => {
                                Some(json!({ "type": "thinking", "thinking": thinking }))
                            }
                            ContentPart::ToolUse { id, name, input } => Some(json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": input,
                            })),
                            _ => None,
                        })
                        .collect();
                    if !blocks.is_empty() {
                        messages.push(json!({ "role": "assistant", "content": blocks }));
                    }
                }
                MessageRole::Tool => {
                    let blocks: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::ToolResult {
                                tool_use_id,
                                content,
                                is_error,
                                ..
                            } => Some(json!({
                                "type": "tool_result",
                                "tool_use_id": tool_use_id,
                                "content": content,
                                "is_error": is_error,
                            })),
                            _ => None,
                        })
                        .collect();
                    if !blocks.is_empty() {
                        messages.push(json!({ "role": "user", "content": blocks }));
                    }
                }
            }
        }

        // If cache alignment is enabled and no system block was explicitly marked, pin the last one.
        if req.prompt_cache_align
            && let Some(last) = system_blocks.last_mut()
            && last.get("cache_control").is_none()
        {
            last["cache_control"] = json!({ "type": "ephemeral" });
        }

        let mut body = json!({
            "model": req.model,
            "max_tokens": req.max_tokens.unwrap_or(8192),
            "stream": true,
            "messages": messages,
        });
        if !system_blocks.is_empty() {
            body["system"] = Value::Array(system_blocks);
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = json!(temp);
        }
        if !req.tools.is_empty() {
            let mut tools: Vec<Value> = req.tools.iter().map(map_tool).collect();
            if req.prompt_cache_align
                && let Some(last) = tools.last_mut()
            {
                last["cache_control"] = json!({ "type": "ephemeral" });
            }
            body["tools"] = Value::Array(tools);
        }
        body
    }
}

fn map_tool(tool: &ToolDefinition) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    })
}

#[async_trait]
impl ProviderAdapter for AnthropicAdapter {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let url = format!("{}/v1/messages", self.base_url);
        let payload = self.build_payload(&req);
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let model = req.model.clone();
        let pricing = self.pricing.clone();

        let resp = send_with_retry(
            || {
                client
                    .post(&url)
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", "2023-06-01")
                    .json(&payload)
            },
            &cancel,
            3,
            Duration::from_millis(250),
        )
        .await?;

        let (tx, rx) = mpsc::channel::<Result<ProviderEvent, ProviderError>>(64);
        tokio::spawn(async move {
            let mut parser = SseParser::default();
            let mut byte_stream = resp.bytes_stream();
            let mut tool_ids: BTreeMap<u64, String> = BTreeMap::new();
            let mut usage = TokenUsage::default();
            let mut stop_reason = StopReason::EndTurn;

            loop {
                let next = tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(ProviderError::Cancelled)).await;
                        return;
                    }
                    chunk = byte_stream.next() => chunk,
                };
                let Some(chunk_res) = next else {
                    break;
                };
                let chunk = match chunk_res {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(ProviderError::Http(e))).await;
                        return;
                    }
                };
                for frame in parser.push_chunk(&chunk) {
                    if process_anthropic_frame(
                        frame.event.as_deref(),
                        &frame.data,
                        &model,
                        &pricing,
                        &mut tool_ids,
                        &mut usage,
                        &mut stop_reason,
                        &tx,
                    )
                    .await
                    {
                        return;
                    }
                }
            }

            let _ = tx.send(Ok(ProviderEvent::Done { stop_reason })).await;
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_anthropic_frame(
    event: Option<&str>,
    data: &str,
    model: &str,
    pricing: &PricingTable,
    tool_ids: &mut BTreeMap<u64, String>,
    usage: &mut TokenUsage,
    stop_reason: &mut StopReason,
    tx: &mpsc::Sender<Result<ProviderEvent, ProviderError>>,
) -> bool {
    let val: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(e) => {
            let _ = tx
                .send(Err(ProviderError::Parse(format!(
                    "invalid Anthropic SSE JSON: {e}"
                ))))
                .await;
            return true;
        }
    };

    let kind = event
        .or_else(|| val.get("type").and_then(Value::as_str))
        .unwrap_or("");

    match kind {
        "message_start" => {
            if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
                usage.input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                usage.cache_write = u
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                usage.cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
            }
        }
        "content_block_start" => {
            let index = val.get("index").and_then(Value::as_u64).unwrap_or(0);
            if let Some(cb) = val.get("content_block")
                && cb.get("type").and_then(Value::as_str) == Some("tool_use")
            {
                let id = cb
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = cb
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                tool_ids.insert(index, id.clone());
                let _ = tx.send(Ok(ProviderEvent::ToolCallStart { id, name })).await;
            }
        }
        "content_block_delta" => {
            let index = val.get("index").and_then(Value::as_u64).unwrap_or(0);
            if let Some(delta) = val.get("delta") {
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            let _ = tx
                                .send(Ok(ProviderEvent::TextDelta(text.to_string())))
                                .await;
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                            let _ = tx
                                .send(Ok(ProviderEvent::ThinkingDelta(thinking.to_string())))
                                .await;
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            && let Some(id) = tool_ids.get(&index)
                        {
                            let _ = tx
                                .send(Ok(ProviderEvent::ToolCallArgsDelta {
                                    id: id.clone(),
                                    delta: partial.to_string(),
                                }))
                                .await;
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_stop" => {
            let index = val.get("index").and_then(Value::as_u64).unwrap_or(0);
            if let Some(id) = tool_ids.remove(&index) {
                let _ = tx.send(Ok(ProviderEvent::ToolCallEnd { id })).await;
            }
        }
        "message_delta" => {
            if let Some(reason) = val
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .and_then(Value::as_str)
            {
                *stop_reason = match reason {
                    "end_turn" => StopReason::EndTurn,
                    "tool_use" => StopReason::ToolUse,
                    "max_tokens" => StopReason::MaxTokens,
                    "stop_sequence" => StopReason::StopSequence,
                    other => StopReason::Other(other.to_string()),
                };
            }
            if let Some(out) = val
                .get("usage")
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
            {
                usage.output = out;
            }
            usage.cost_usd = pricing.estimate_cost(&format!("anthropic/{model}"), usage);
            let _ = tx.send(Ok(ProviderEvent::Usage(*usage))).await;
        }
        "message_stop" => {
            let _ = tx
                .send(Ok(ProviderEvent::Done {
                    stop_reason: stop_reason.clone(),
                }))
                .await;
            return true;
        }
        "error" => {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("unknown Anthropic stream error")
                .to_string();
            let _ = tx
                .send(Err(ProviderError::Api {
                    status: 500,
                    message: msg,
                }))
                .await;
            return true;
        }
        _ => {}
    }

    false
}
