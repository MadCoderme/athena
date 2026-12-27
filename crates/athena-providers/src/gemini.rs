use std::time::Duration;

use async_trait::async_trait;
use athena_types::{ContentPart, MessageRole, ProviderKind, TokenUsage, ToolDefinition};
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

pub struct GeminiAdapter {
    client: Client,
    base_url: String,
    api_key: String,
    pricing: PricingTable,
}

impl GeminiAdapter {
    pub fn new(client: Client, base_url: String, api_key: String, pricing: PricingTable) -> Self {
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            pricing,
        }
    }

    fn build_payload(&self, req: &ChatRequest) -> Value {
        let mut system_parts: Vec<Value> = Vec::new();
        let mut contents: Vec<Value> = Vec::new();

        for msg in &req.messages {
            match msg.role {
                MessageRole::System => {
                    system_parts.push(json!({ "text": msg.text_concat() }));
                }
                MessageRole::User => {
                    let parts: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => Some(json!({ "text": text })),
                            ContentPart::ImageBase64 { mime_type, data } => Some(json!({
                                "inlineData": {
                                    "mimeType": mime_type,
                                    "data": data,
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "user", "parts": parts }));
                    }
                }
                MessageRole::Assistant => {
                    let parts: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => Some(json!({ "text": text })),
                            ContentPart::ToolUse { name, input, .. } => Some(json!({
                                "functionCall": {
                                    "name": name,
                                    "args": input,
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "model", "parts": parts }));
                    }
                }
                MessageRole::Tool => {
                    let parts: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::ToolResult { name, content, .. } => Some(json!({
                                "functionResponse": {
                                    "name": name,
                                    "response": { "content": content },
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "user", "parts": parts }));
                    }
                }
            }
        }

        let mut body = json!({ "contents": contents });
        if !system_parts.is_empty() {
            body["systemInstruction"] = json!({ "parts": system_parts });
        }
        if !req.tools.is_empty() {
            let decls: Vec<Value> = req.tools.iter().map(map_tool).collect();
            body["tools"] = json!([{ "functionDeclarations": decls }]);
        }
        let mut gen_cfg = serde_json::Map::new();
        if let Some(max_tokens) = req.max_tokens {
            gen_cfg.insert("maxOutputTokens".to_string(), json!(max_tokens));
        }
        if let Some(temp) = req.temperature {
            gen_cfg.insert("temperature".to_string(), json!(temp));
        }
        if !gen_cfg.is_empty() {
            body["generationConfig"] = Value::Object(gen_cfg);
        }
        body
    }
}

fn map_tool(tool: &ToolDefinition) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.parameters,
    })
}

#[async_trait]
impl ProviderAdapter for GeminiAdapter {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let url = format!(
            "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
            self.base_url, req.model
        );
        let payload = self.build_payload(&req);
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let model = req.model.clone();
        let pricing = self.pricing.clone();

        let resp = send_with_retry(
            || {
                client
                    .post(&url)
                    .header("x-goog-api-key", &api_key)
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
            let mut call_counter: u64 = 0;
            let mut saw_tool_call = false;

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
                    if !process_gemini_frame(
                        &frame.data,
                        &model,
                        &pricing,
                        &mut call_counter,
                        &mut saw_tool_call,
                        &tx,
                    )
                    .await
                    {
                        return;
                    }
                }
            }

            let stop_reason = if saw_tool_call {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            };
            let _ = tx.send(Ok(ProviderEvent::Done { stop_reason })).await;
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Gemini
    }
}

async fn process_gemini_frame(
    data: &str,
    model: &str,
    pricing: &PricingTable,
    call_counter: &mut u64,
    saw_tool_call: &mut bool,
    tx: &mpsc::Sender<Result<ProviderEvent, ProviderError>>,
) -> bool {
    let val: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(e) => {
            let _ = tx
                .send(Err(ProviderError::Parse(format!(
                    "invalid Gemini SSE JSON: {e}"
                ))))
                .await;
            return false;
        }
    };

    if let Some(parts) = val
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                let _ = tx
                    .send(Ok(ProviderEvent::TextDelta(text.to_string())))
                    .await;
            }
            if let Some(fc) = part.get("functionCall") {
                *call_counter += 1;
                *saw_tool_call = true;
                let id = format!("gemini_call_{call_counter}");
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = fc
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let _ = tx
                    .send(Ok(ProviderEvent::ToolCallStart {
                        id: id.clone(),
                        name,
                    }))
                    .await;
                let _ = tx
                    .send(Ok(ProviderEvent::ToolCallArgsDelta {
                        id: id.clone(),
                        delta: args.to_string(),
                    }))
                    .await;
                let _ = tx.send(Ok(ProviderEvent::ToolCallEnd { id })).await;
            }
        }
    }

    if let Some(u) = val.get("usageMetadata") {
        let prompt = u
            .get("promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cached = u
            .get("cachedContentTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = u
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mut usage = TokenUsage {
            input: prompt.saturating_sub(cached),
            output,
            cache_read: cached,
            cache_write: 0,
            cost_usd: 0.0,
        };
        usage.cost_usd = pricing.estimate_cost(&format!("gemini/{model}"), &usage);
        let _ = tx.send(Ok(ProviderEvent::Usage(usage))).await;
    }

    true
}
