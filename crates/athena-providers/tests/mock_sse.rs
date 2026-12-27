use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use athena_providers::{
    AnthropicAdapter, AuthScheme, ChatRequest, GeminiAdapter, GroqAdapter, OpenAiCompatAdapter,
    OpenRouterAdapter, PricingTable, ProviderAdapter, ProviderCodec, ProviderError, ProviderEvent,
    ProviderRegistry, SseFrame, StandardProvider, StandardProviderConfig, StopReason,
};
use athena_types::{
    CacheControl, MapSecretResolver, Message, ModelConfig, ProviderKind, ToolDefinition,
};
use futures_util::StreamExt;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

async fn spawn_mock_server(
    responses: Vec<(u16, &'static str, &'static str)>,
) -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::new(AtomicUsize::new(0));
    let cap_clone = Arc::clone(&captured);
    let cnt_clone = Arc::clone(&counter);

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let cap = Arc::clone(&cap_clone);
            let cnt = Arc::clone(&cnt_clone);
            let idx = cnt.fetch_add(1, Ordering::SeqCst);
            let (status, ctype, body) = responses.get(idx).copied().unwrap_or((
                404,
                "text/plain",
                "no more mock responses",
            ));
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let mut total = 0;
                loop {
                    match socket.read(&mut buf[total..]).await {
                        Ok(0) => break,
                        Ok(n) => {
                            total += n;
                            let req_str = String::from_utf8_lossy(&buf[..total]);
                            if let Some(header_end) = req_str.find("\r\n\r\n") {
                                let content_len = req_str[..header_end]
                                    .lines()
                                    .find_map(|l| {
                                        let lower = l.to_lowercase();
                                        lower
                                            .strip_prefix("content-length:")
                                            .and_then(|v| v.trim().parse::<usize>().ok())
                                    })
                                    .unwrap_or(0);
                                if total >= header_end + 4 + content_len {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let raw = String::from_utf8_lossy(&buf[..total]).to_string();
                cap.lock().await.push(raw);

                let reason = match status {
                    200 => "OK",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://{addr}"), captured, counter)
}

fn sample_request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        messages: vec![
            Message::system("You are Athena.").with_cache(CacheControl::Ephemeral),
            Message::user_text("Read main.rs"),
        ],
        tools: vec![ToolDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }],
        max_tokens: Some(512),
        temperature: Some(0.0),
        prompt_cache_align: true,
    }
}

#[tokio::test]
async fn openai_compat_streams_text_tool_calls_and_cache_usage() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Let me \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"pa\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":\\\"src/main.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":50,\"prompt_tokens_details\":{\"cached_tokens\":800}}}\n\n",
        "data: [DONE]\n\n"
    );
    let (url, _captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;
    let adapter = OpenAiCompatAdapter::new(
        reqwest::Client::new(),
        url,
        Some("sk-test".into()),
        PricingTable::default(),
        ProviderKind::OpenAiCompat,
        true,
    );
    let mut stream = adapter
        .stream_chat(sample_request("gpt-5-mini"), CancellationToken::new())
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }

    assert!(events.contains(&ProviderEvent::TextDelta("Let me ".into())));
    assert!(events.contains(&ProviderEvent::ToolCallStart {
        id: "call_1".into(),
        name: "read_file".into()
    }));
    assert!(events.contains(&ProviderEvent::ToolCallArgsDelta {
        id: "call_1".into(),
        delta: "{\"pa".into()
    }));
    assert!(events.contains(&ProviderEvent::ToolCallArgsDelta {
        id: "call_1".into(),
        delta: "th\":\"src/main.rs\"}".into()
    }));
    assert!(events.contains(&ProviderEvent::ToolCallEnd {
        id: "call_1".into()
    }));
    let usage = events.iter().find_map(|e| match e {
        ProviderEvent::Usage(u) => Some(*u),
        _ => None,
    });
    let usage = usage.expect("usage event");
    assert_eq!(usage.input, 200);
    assert_eq!(usage.cache_read, 800);
    assert_eq!(usage.output, 50);
    assert!(usage.cost_usd > 0.0);
    assert_eq!(
        events.last(),
        Some(&ProviderEvent::Done {
            stop_reason: StopReason::ToolUse
        })
    );
}

#[tokio::test]
async fn anthropic_sends_cache_control_and_parses_thinking_and_tools() {
    let sse = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":500,\"cache_creation_input_tokens\":1000,\"cache_read_input_tokens\":4000}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Planning...\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":120}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let (url, captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;
    let adapter = AnthropicAdapter::new(
        reqwest::Client::new(),
        url,
        "sk-ant-test".into(),
        PricingTable::default(),
    );
    let mut stream = adapter
        .stream_chat(
            sample_request("claude-sonnet-4-6"),
            CancellationToken::new(),
        )
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }

    let reqs = captured.lock().await;
    assert!(reqs[0].contains("\"cache_control\":{\"type\":\"ephemeral\"}"));
    assert!(reqs[0].to_lowercase().contains("x-api-key: sk-ant-test"));

    assert!(events.contains(&ProviderEvent::ThinkingDelta("Planning...".into())));
    assert!(events.contains(&ProviderEvent::ToolCallStart {
        id: "toolu_1".into(),
        name: "read_file".into()
    }));
    let usage = events
        .iter()
        .find_map(|e| match e {
            ProviderEvent::Usage(u) => Some(*u),
            _ => None,
        })
        .expect("usage");
    assert_eq!(usage.input, 500);
    assert_eq!(usage.cache_write, 1000);
    assert_eq!(usage.cache_read, 4000);
    assert_eq!(usage.output, 120);
    assert!(usage.cost_usd > 0.0);
}

#[tokio::test]
async fn gemini_parses_text_function_call_and_cached_tokens() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Checking \"}]}}]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}}}]}}],\"usageMetadata\":{\"promptTokenCount\":900,\"cachedContentTokenCount\":600,\"candidatesTokenCount\":30}}\n\n"
    );
    let (url, captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;
    let adapter = GeminiAdapter::new(
        reqwest::Client::new(),
        url,
        "gem-test".into(),
        PricingTable::default(),
    );
    let mut stream = adapter
        .stream_chat(sample_request("gemini-2.5-flash"), CancellationToken::new())
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }

    let reqs = captured.lock().await;
    assert!(reqs[0].contains(":streamGenerateContent?alt=sse"));
    assert!(reqs[0].to_lowercase().contains("x-goog-api-key: gem-test"));

    assert!(events.contains(&ProviderEvent::TextDelta("Checking ".into())));
    assert!(events.contains(&ProviderEvent::ToolCallStart {
        id: "gemini_call_1".into(),
        name: "read_file".into()
    }));
    let usage = events
        .iter()
        .find_map(|e| match e {
            ProviderEvent::Usage(u) => Some(*u),
            _ => None,
        })
        .expect("usage");
    assert_eq!(usage.input, 300);
    assert_eq!(usage.cache_read, 600);
    assert_eq!(usage.output, 30);
}

#[tokio::test]
async fn retries_on_429_and_respects_cancellation() {
    let ok_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, _captured, count) = spawn_mock_server(vec![
        (429, "application/json", "{\"error\":\"rate limit\"}"),
        (200, "text/event-stream", ok_sse),
    ])
    .await;
    let adapter = OpenAiCompatAdapter::new(
        reqwest::Client::new(),
        url.clone(),
        None,
        PricingTable::default(),
        ProviderKind::Ollama,
        false,
    );
    let mut stream = adapter
        .stream_chat(sample_request("qwen2.5-coder:3b"), CancellationToken::new())
        .await
        .expect("should succeed after retry");
    let mut got_ok = false;
    while let Some(ev) = stream.next().await {
        if matches!(ev.expect("ev"), ProviderEvent::TextDelta(t) if t == "ok") {
            got_ok = true;
        }
    }
    assert!(got_ok);
    assert_eq!(count.load(Ordering::SeqCst), 2);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let res = adapter
        .stream_chat(sample_request("qwen2.5-coder:3b"), cancelled)
        .await;
    assert!(matches!(res, Err(ProviderError::Cancelled)));
}

#[tokio::test]
async fn openrouter_sends_attribution_headers_and_parses_usage_cost() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello from OpenRouter\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":100,\"cost\":0.0123,\"prompt_tokens_details\":{\"cached_tokens\":600}}}\n\n",
        "data: [DONE]\n\n"
    );
    let (url, captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;
    let mut headers = BTreeMap::new();
    headers.insert("X-Title".to_string(), "CustomAthena".to_string());
    headers.insert("X-Custom".to_string(), "yes".to_string());

    let adapter = OpenRouterAdapter::new(
        reqwest::Client::new(),
        url,
        "sk-or-test".into(),
        PricingTable::default(),
        headers,
    );
    assert_eq!(adapter.kind(), ProviderKind::OpenRouter);
    let mut stream = adapter
        .stream_chat(
            sample_request("anthropic/claude-sonnet-4-6"),
            CancellationToken::new(),
        )
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }

    let req_lower = captured.lock().await[0].to_lowercase();
    assert!(req_lower.contains("authorization: bearer sk-or-test"));
    assert!(req_lower.contains("http-referer: https://github.com/athena-dev/athena"));
    assert!(req_lower.contains("x-title: customathena"));
    assert!(req_lower.contains("x-custom: yes"));

    assert!(events.contains(&ProviderEvent::TextDelta("Hello from OpenRouter".into())));
    let usage = events
        .iter()
        .find_map(|e| match e {
            ProviderEvent::Usage(u) => Some(*u),
            _ => None,
        })
        .expect("usage");
    assert_eq!(usage.input, 400);
    assert_eq!(usage.cache_read, 600);
    assert_eq!(usage.output, 100);
    assert!((usage.cost_usd - 0.0123).abs() < 1e-9);
}

#[tokio::test]
async fn groq_streams_tools_and_parses_x_groq_usage() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"gq_1\",\"function\":{\"name\":\"search\",\"arguments\":\"{\\\"pattern\\\":\\\"main\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"x_groq\":{\"usage\":{\"prompt_tokens\":500,\"completion_tokens\":50}}}\n\n",
        "data: [DONE]\n\n"
    );
    let (url, captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;
    let adapter = GroqAdapter::new(
        reqwest::Client::new(),
        url,
        "gsk-test".into(),
        PricingTable::default(),
        BTreeMap::new(),
    );
    assert_eq!(adapter.kind(), ProviderKind::Groq);
    let mut stream = adapter
        .stream_chat(
            sample_request("llama-3.3-70b-versatile"),
            CancellationToken::new(),
        )
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }

    let req_lower = captured.lock().await[0].to_lowercase();
    assert!(req_lower.contains("authorization: bearer gsk-test"));
    assert!(events.contains(&ProviderEvent::ToolCallStart {
        id: "gq_1".into(),
        name: "search".into(),
    }));
    let usage = events
        .iter()
        .find_map(|e| match e {
            ProviderEvent::Usage(u) => Some(*u),
            _ => None,
        })
        .expect("usage");
    assert_eq!(usage.input, 500);
    assert_eq!(usage.output, 50);
    assert!(usage.cost_usd > 0.0);
}

struct AcmeCodec;

impl ProviderCodec for AcmeCodec {
    type StreamState = ();

    fn endpoint_url(&self, base_url: &str, _req: &ChatRequest) -> String {
        format!("{}/v1/acme/stream", base_url.trim_end_matches('/'))
    }

    fn build_request_body(&self, req: &ChatRequest) -> serde_json::Value {
        json!({ "acme_model": req.model, "prompt": req.messages.len() })
    }

    fn parse_sse_frame(
        &self,
        frame: &SseFrame,
        _model: &str,
        _kind: &ProviderKind,
        _pricing: &PricingTable,
        _state: &mut Self::StreamState,
    ) -> Result<(Vec<ProviderEvent>, bool), ProviderError> {
        let val: serde_json::Value =
            serde_json::from_str(&frame.data).map_err(|e| ProviderError::Parse(e.to_string()))?;
        if val.get("done").and_then(serde_json::Value::as_bool) == Some(true) {
            return Ok((
                vec![ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }],
                true,
            ));
        }
        let chunk = val
            .get("chunk")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((vec![ProviderEvent::TextDelta(chunk)], false))
    }
}

#[tokio::test]
async fn custom_provider_via_standard_provider_and_registry() {
    let sse = "data: {\"chunk\":\"acme-ok\"}\n\ndata: {\"done\":true}\n\n";
    let (url, captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;

    let mut registry = ProviderRegistry::with_defaults();
    registry.register_fn("acme", |cfg, secrets, pricing| {
        let key = cfg.resolve_api_key(secrets);
        let std_cfg = StandardProviderConfig::new(cfg.provider.clone(), cfg.default_base_url())
            .with_api_key(key)
            .with_auth(AuthScheme::Header("X-Acme-Key".to_string()))
            .with_headers(cfg.extra_headers.clone())
            .with_pricing(pricing);
        Ok(Arc::new(StandardProvider::with_default_client(
            std_cfg, AcmeCodec,
        )?))
    });

    let cfg = ModelConfig {
        provider: ProviderKind::Custom("acme".into()),
        model: "acme-coder-1".into(),
        base_url: Some(url),
        api_key_env: Some("ACME_KEY".into()),
        supports_vision: false,
        max_tokens: None,
        temperature: None,
        extra_headers: BTreeMap::new(),
        fallback_provider: None,
        fallback_model: None,
        context_window: None,
        max_request_tokens: None,
    };
    let secrets = MapSecretResolver::new([("ACME_KEY", "acme-secret-42")]);
    let adapter = registry
        .create(&cfg, &secrets, PricingTable::default())
        .expect("create custom provider");
    assert_eq!(adapter.kind(), ProviderKind::Custom("acme".into()));

    let mut stream = adapter
        .stream_chat(sample_request("acme-coder-1"), CancellationToken::new())
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("event"));
    }

    let req = &captured.lock().await[0];
    assert!(req.starts_with("POST /v1/acme/stream "));
    assert!(req.to_lowercase().contains("x-acme-key: acme-secret-42"));
    assert!(events.contains(&ProviderEvent::TextDelta("acme-ok".into())));
    assert_eq!(
        events.last(),
        Some(&ProviderEvent::Done {
            stop_reason: StopReason::EndTurn
        })
    );
}

#[tokio::test]
async fn custom_openai_compat_provider_one_liner_registration() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi together\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, captured, _count) = spawn_mock_server(vec![(200, "text/event-stream", sse)]).await;

    let mut registry = ProviderRegistry::with_defaults();
    let mut default_headers = BTreeMap::new();
    default_headers.insert("X-Provider-Tag".to_string(), "together-v1".to_string());
    registry.register_openai_compat(
        "together",
        &url,
        Some("TOGETHER_API_KEY".to_string()),
        default_headers,
    );

    let cfg = ModelConfig {
        provider: ProviderKind::Custom("together".into()),
        model: "meta-llama/Llama-3.3-70B-Instruct-Turbo".into(),
        base_url: None,
        api_key_env: None,
        supports_vision: false,
        max_tokens: None,
        temperature: None,
        extra_headers: BTreeMap::new(),
        fallback_provider: None,
        fallback_model: None,
        context_window: None,
        max_request_tokens: None,
    };
    let secrets = MapSecretResolver::new([("TOGETHER_API_KEY", "tog-key")]);
    let adapter = registry
        .create(&cfg, &secrets, PricingTable::default())
        .expect("create together");
    let mut stream = adapter
        .stream_chat(sample_request(&cfg.model), CancellationToken::new())
        .await
        .expect("stream");
    let mut got = false;
    while let Some(item) = stream.next().await {
        if matches!(item.expect("ev"), ProviderEvent::TextDelta(t) if t == "hi together") {
            got = true;
        }
    }
    assert!(got);
    let req_lower = captured.lock().await[0].to_lowercase();
    assert!(req_lower.contains("authorization: bearer tog-key"));
    assert!(req_lower.contains("x-provider-tag: together-v1"));
}

#[tokio::test]
async fn retry_emits_provider_retry_event_before_succeeding() {
    let ok_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, _captured, count) = spawn_mock_server(vec![
        (429, "application/json", "{\"error\":\"busy\"}"),
        (200, "text/event-stream", ok_sse),
    ])
    .await;
    let adapter = OpenAiCompatAdapter::new(
        reqwest::Client::new(),
        url,
        None,
        PricingTable::default(),
        ProviderKind::Ollama,
        false,
    );
    let mut stream = adapter
        .stream_chat(sample_request("qwen2.5-coder:3b"), CancellationToken::new())
        .await
        .expect("stream");
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("ev"));
    }
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(events.iter().any(|e| matches!(
        e,
        ProviderEvent::Retry {
            status: Some(429),
            attempt: 1,
            max_attempts: 3,
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "ok"))
    );
}

#[tokio::test]
async fn stream_options_400_retries_without_stream_options() {
    let ok_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (url, captured, count) = spawn_mock_server(vec![
        (
            400,
            "application/json",
            "{\"error\":{\"message\":\"unknown field stream_options\"}}",
        ),
        (200, "text/event-stream", ok_sse),
    ])
    .await;
    let adapter = OpenAiCompatAdapter::new(
        reqwest::Client::new(),
        url,
        Some("sk-test".into()),
        PricingTable::default(),
        ProviderKind::OpenAiCompat,
        true,
    );
    let mut stream = adapter
        .stream_chat(sample_request("gpt-5-mini"), CancellationToken::new())
        .await
        .expect("stream");
    let mut got_ok = false;
    while let Some(item) = stream.next().await {
        if matches!(item.expect("ev"), ProviderEvent::TextDelta(t) if t == "recovered") {
            got_ok = true;
        }
    }
    assert!(got_ok);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    let reqs = captured.lock().await;
    assert!(reqs[0].contains("stream_options"));
    assert!(!reqs[1].contains("stream_options"));
}

#[test]
fn extract_cached_tokens_covers_all_openai_compat_fields() {
    use athena_providers::openai::extract_cached_tokens;

    let d1 = json!({ "prompt_tokens_details": { "cached_tokens": 1200 }, "prompt_cache_hit_tokens": 500 });
    assert_eq!(
        extract_cached_tokens(d1.as_object().unwrap(), Some(300)),
        1200
    );

    let d2 =
        json!({ "prompt_tokens_details": { "cached_tokens": 0 }, "prompt_cache_hit_tokens": 750 });
    assert_eq!(
        extract_cached_tokens(d2.as_object().unwrap(), Some(300)),
        750
    );

    let d3 = json!({ "cached_tokens": 100 });
    assert_eq!(
        extract_cached_tokens(d3.as_object().unwrap(), Some(420)),
        420
    );

    let d4 = json!({ "cached_tokens": 250 });
    assert_eq!(extract_cached_tokens(d4.as_object().unwrap(), None), 250);
}
