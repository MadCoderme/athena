use std::collections::BTreeMap;

use async_trait::async_trait;
use athena_types::{ContentPart, Message, MessageRole, ProviderKind, TokenUsage, ToolDefinition};
use reqwest::Client;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::pricing::PricingTable;
use crate::sse::SseFrame;
use crate::standard::{AuthScheme, ProviderCodec, StandardProvider, StandardProviderConfig};
use crate::{
    ChatRequest, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream, StopReason,
};

/// Mutable per-stream state for [`OpenAiChatCodec`].
#[derive(Debug)]
pub struct OpenAiStreamState {
    active_calls: BTreeMap<u64, String>,
    stop_reason: StopReason,
}

impl Default for OpenAiStreamState {
    fn default() -> Self {
        Self {
            active_calls: BTreeMap::new(),
            stop_reason: StopReason::EndTurn,
        }
    }
}

/// Reusable OpenAI Chat Completions SSE codec shared by OpenAI-compatible endpoints,
/// Ollama, OpenRouter, Groq, and custom OpenAI-compatible providers.
#[derive(Debug, Clone)]
pub struct OpenAiChatCodec {
    pub include_stream_options: bool,
    pub extra_body_fields: BTreeMap<String, Value>,
}

impl Default for OpenAiChatCodec {
    fn default() -> Self {
        Self {
            include_stream_options: true,
            extra_body_fields: BTreeMap::new(),
        }
    }
}

impl OpenAiChatCodec {
    pub fn new(include_stream_options: bool) -> Self {
        Self {
            include_stream_options,
            extra_body_fields: BTreeMap::new(),
        }
    }

    pub fn with_body_field(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra_body_fields.insert(key.into(), value);
        self
    }
}

impl ProviderCodec for OpenAiChatCodec {
    type StreamState = OpenAiStreamState;

    fn endpoint_url(&self, base_url: &str, _req: &ChatRequest) -> String {
        format!("{}/chat/completions", base_url.trim_end_matches('/'))
    }

    fn build_request_body(&self, req: &ChatRequest) -> Value {
        let messages: Vec<Value> = req.messages.iter().flat_map(map_message).collect();
        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
        });
        if self.include_stream_options {
            body["stream_options"] = json!({ "include_usage": true });
        }
        if let Some(max_tokens) = req.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = json!(temp);
        }
        if !req.tools.is_empty() {
            let mut tools = req.tools.clone();
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            body["tools"] = Value::Array(tools.iter().map(map_tool).collect());
        }
        if let Some(obj) = body.as_object_mut() {
            for (k, v) in &self.extra_body_fields {
                obj.insert(k.clone(), v.clone());
            }
        }
        body
    }

    fn fallback_request_body(&self, req: &ChatRequest, status: u16, body: &str) -> Option<Value> {
        if self.include_stream_options
            && status == 400
            && body.to_lowercase().contains("stream_options")
        {
            let mut fallback = self.build_request_body(req);
            if let Some(obj) = fallback.as_object_mut() {
                obj.remove("stream_options");
            }
            return Some(fallback);
        }
        None
    }

    fn parse_sse_frame(
        &self,
        frame: &SseFrame,
        model: &str,
        kind: &ProviderKind,
        pricing: &PricingTable,
        state: &mut Self::StreamState,
    ) -> Result<(Vec<ProviderEvent>, bool), ProviderError> {
        let mut events = Vec::new();
        if frame.data.trim() == "[DONE]" {
            for id in std::mem::take(&mut state.active_calls).into_values() {
                events.push(ProviderEvent::ToolCallEnd { id });
            }
            events.push(ProviderEvent::Done {
                stop_reason: state.stop_reason.clone(),
            });
            return Ok((events, true));
        }

        let val: Value = serde_json::from_str(&frame.data)
            .map_err(|e| ProviderError::Parse(format!("invalid OpenAI SSE JSON: {e}")))?;

        // Standard `usage`, with Groq `x_groq.usage` fallback.
        let usage_obj = val.get("usage").and_then(Value::as_object).or_else(|| {
            val.get("x_groq")
                .and_then(|g| g.get("usage"))
                .and_then(Value::as_object)
        });
        let timings_cache_n = val
            .get("timings")
            .and_then(|t| t.get("cache_n"))
            .and_then(Value::as_u64);

        if let Some(u) = usage_obj {
            let prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
            let completion_tokens = u
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cached = extract_cached_tokens(u, timings_cache_n);
            let uncached_input = prompt_tokens.saturating_sub(cached);
            let mut usage = TokenUsage {
                input: uncached_input,
                output: completion_tokens,
                cache_read: cached,
                cache_write: 0,
                cost_usd: 0.0,
            };
            // Prefer provider-reported cost when available (e.g. OpenRouter `usage.cost`).
            let reported_cost = u.get("cost").and_then(Value::as_f64).filter(|c| *c > 0.0);
            usage.cost_usd = match reported_cost {
                Some(cost) => cost,
                None => {
                    let lookup_id = format!("{}/{}", kind.as_str(), model);
                    pricing.estimate_cost(&lookup_id, &usage)
                }
            };
            events.push(ProviderEvent::Usage(usage));
        } else if let Some(cached) = timings_cache_n.filter(|c| *c > 0) {
            events.push(ProviderEvent::Usage(TokenUsage {
                input: 0,
                output: 0,
                cache_read: cached,
                cache_write: 0,
                cost_usd: 0.0,
            }));
        }

        let Some(choice) = val
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return Ok((events, false));
        };

        if let Some(delta) = choice.get("delta") {
            let reasoning = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str);
            if let Some(r) = reasoning
                && !r.is_empty()
            {
                events.push(ProviderEvent::ThinkingDelta(r.to_string()));
            }
            if let Some(content) = delta.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                events.push(ProviderEvent::TextDelta(content.to_string()));
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0);
                    if let Some(id) = tc.get("id").and_then(Value::as_str) {
                        let name = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        state.active_calls.insert(index, id.to_string());
                        events.push(ProviderEvent::ToolCallStart {
                            id: id.to_string(),
                            name,
                        });
                    }
                    if let Some(args) = tc
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(Value::as_str)
                        && !args.is_empty()
                    {
                        let id = state
                            .active_calls
                            .get(&index)
                            .cloned()
                            .unwrap_or_else(|| format!("call_{index}"));
                        events.push(ProviderEvent::ToolCallArgsDelta {
                            id,
                            delta: args.to_string(),
                        });
                    }
                }
            }
        }

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            state.stop_reason = match reason {
                "stop" => StopReason::EndTurn,
                "tool_calls" => StopReason::ToolUse,
                "length" => StopReason::MaxTokens,
                other => StopReason::Other(other.to_string()),
            };
        }

        Ok((events, false))
    }

    fn finish_stream(&self, state: &mut Self::StreamState) -> Vec<ProviderEvent> {
        let mut events: Vec<ProviderEvent> = std::mem::take(&mut state.active_calls)
            .into_values()
            .map(|id| ProviderEvent::ToolCallEnd { id })
            .collect();
        events.push(ProviderEvent::Done {
            stop_reason: state.stop_reason.clone(),
        });
        events
    }
}

pub struct OpenAiCompatAdapter {
    inner: StandardProvider<OpenAiChatCodec>,
}

impl OpenAiCompatAdapter {
    pub fn new(
        client: Client,
        base_url: String,
        api_key: Option<String>,
        pricing: PricingTable,
        kind: ProviderKind,
        include_stream_options: bool,
    ) -> Self {
        let auth = if api_key.is_some() {
            AuthScheme::Bearer
        } else {
            AuthScheme::None
        };
        let cfg = StandardProviderConfig::new(kind, base_url)
            .with_api_key(api_key)
            .with_auth(auth)
            .with_pricing(pricing);
        Self {
            inner: StandardProvider::new(client, cfg, OpenAiChatCodec::new(include_stream_options)),
        }
    }

    pub fn with_headers(
        client: Client,
        base_url: String,
        api_key: Option<String>,
        pricing: PricingTable,
        kind: ProviderKind,
        include_stream_options: bool,
        headers: BTreeMap<String, String>,
    ) -> Self {
        let auth = if api_key.is_some() {
            AuthScheme::Bearer
        } else {
            AuthScheme::None
        };
        let cfg = StandardProviderConfig::new(kind, base_url)
            .with_api_key(api_key)
            .with_auth(auth)
            .with_headers(headers)
            .with_pricing(pricing);
        Self {
            inner: StandardProvider::new(client, cfg, OpenAiChatCodec::new(include_stream_options)),
        }
    }

    pub fn into_standard(self) -> StandardProvider<OpenAiChatCodec> {
        self.inner
    }
}

#[async_trait]
impl ProviderAdapter for OpenAiCompatAdapter {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.inner.stream_chat(req, cancel).await
    }

    fn kind(&self) -> ProviderKind {
        self.inner.kind()
    }
}

/// Extracts cached prompt tokens in priority order across OpenAI-compat providers:
/// 1. `usage.prompt_tokens_details.cached_tokens` (OpenAI, OpenRouter, vLLM, SGLang)
/// 2. `usage.prompt_cache_hit_tokens` (DeepSeek)
/// 3. `timings.cache_n` (llama.cpp server)
/// 4. `usage.cached_tokens` (generic OpenAI-compat fallback)
pub fn extract_cached_tokens(
    usage: &serde_json::Map<String, Value>,
    timings_cache_n: Option<u64>,
) -> u64 {
    let candidates = [
        usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64),
        usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64),
        timings_cache_n,
        usage.get("cached_tokens").and_then(Value::as_u64),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|n| *n > 0)
        .unwrap_or(0)
}

fn map_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": canonicalize_json(&tool.parameters),
        }
    })
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect();
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn map_message(msg: &Message) -> Vec<Value> {
    match msg.role {
        MessageRole::System => vec![json!({ "role": "system", "content": msg.text_concat() })],
        MessageRole::User => {
            let has_images = msg
                .content
                .iter()
                .any(|p| matches!(p, ContentPart::ImageBase64 { .. }));
            if has_images {
                let parts: Vec<Value> = msg
                    .content
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text { text } => Some(json!({ "type": "text", "text": text })),
                        ContentPart::ImageBase64 { mime_type, data } => Some(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime_type};base64,{data}") }
                        })),
                        _ => None,
                    })
                    .collect();
                vec![json!({ "role": "user", "content": parts })]
            } else {
                vec![json!({ "role": "user", "content": msg.text_concat() })]
            }
        }
        MessageRole::Assistant => {
            let text = msg.text_concat();
            let tool_calls: Vec<Value> = msg
                .content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::ToolUse { id, name, input } => Some(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": input.to_string(),
                        }
                    })),
                    _ => None,
                })
                .collect();
            let mut obj = json!({ "role": "assistant" });
            if !text.is_empty() {
                obj["content"] = json!(text);
            } else if !tool_calls.is_empty() {
                obj["content"] = Value::Null;
            } else {
                obj["content"] = json!("");
            }
            if !tool_calls.is_empty() {
                obj["tool_calls"] = Value::Array(tool_calls);
            }
            vec![obj]
        }
        MessageRole::Tool => msg
            .content
            .iter()
            .filter_map(|p| match p {
                ContentPart::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => Some(json!({
                    "role": "tool",
                    "tool_call_id": tool_use_id,
                    "content": content,
                })),
                _ => None,
            })
            .collect(),
    }
}
