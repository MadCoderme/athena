use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    AutoPolicyHandler, BatchEntry, BlobStore, CheckpointMetadata, CollectingEventSink, CoreError,
    DefaultContextStrategy, ExecutionBackend, LocalBackend, VerifierHook, VerifierResult,
    WorkflowEngine, compact_session_history,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::DefaultSkillRegistry;
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, AthenaConfig, Message, ModelConfig, ModelRole, ProviderKind, RunStatus, TokenUsage,
    UserInput,
};
use tokio_util::sync::CancellationToken;

struct Scripted413Provider {
    turns: Mutex<VecDeque<Result<Vec<ProviderEvent>, ProviderError>>>,
    seen_requests: Mutex<Vec<ChatRequest>>,
}

#[async_trait]
impl ProviderAdapter for Scripted413Provider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Groq
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.seen_requests.lock().expect("lock").push(req);
        let item = self
            .turns
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| {
                Ok(vec![ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }])
            });
        match item {
            Ok(events) => Ok(Box::pin(futures_util::stream::iter(
                events.into_iter().map(Ok),
            ))),
            Err(e) => Err(e),
        }
    }
}

struct NoopVerifier;

#[async_trait]
impl VerifierHook for NoopVerifier {
    async fn run(&self, _backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        Ok(Vec::new())
    }
}

fn test_model_cfg(model: &str, max_request_tokens: Option<u64>) -> ModelConfig {
    ModelConfig {
        provider: ProviderKind::Groq,
        model: model.into(),
        base_url: None,
        api_key_env: None,
        supports_vision: false,
        max_tokens: Some(1024),
        temperature: Some(0.0),
        extra_headers: BTreeMap::new(),
        fallback_provider: None,
        fallback_model: None,
        context_window: Some(32_768),
        max_request_tokens,
    }
}

#[test]
fn batch_tool_budget_overflows_largest_outputs_into_blobs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = BlobStore::for_session(dir.path(), "s-batch");

    let big_content: String = (1..=200)
        .map(|i| format!("export const item_{i:03} = \"payload_{i:03}\";\n"))
        .collect();
    let small_content = "export const ok = true;\n".to_string();

    let mut entries = vec![
        BatchEntry {
            call_id: "c1".into(),
            name: "read_file".into(),
            content: big_content.clone(),
            raw_content: big_content.clone(),
            duration_ms: 5,
            truncated_chars: 0,
            is_error: false,
        },
        BatchEntry {
            call_id: "c2".into(),
            name: "read_file".into(),
            content: big_content.clone(),
            raw_content: big_content.clone(),
            duration_ms: 5,
            truncated_chars: 0,
            is_error: false,
        },
        BatchEntry {
            call_id: "c3".into(),
            name: "read_file".into(),
            content: small_content.clone(),
            raw_content: small_content,
            duration_ms: 2,
            truncated_chars: 0,
            is_error: false,
        },
    ];

    // max_request_tokens = 6500 -> effective cap = min(20000, 6500*4*0.45) = 11700 chars.
    let cap = BlobStore::effective_batch_cap(20_000, Some(6_500));
    assert_eq!(cap, 11_700);

    let new_ids = store
        .enforce_batch_budget(&mut entries, 20_000, Some(6_500))
        .expect("enforce");
    assert!(!new_ids.is_empty());
    let total_after: usize = entries.iter().map(|e| e.content.chars().count()).sum();
    assert!(
        total_after <= cap,
        "expected total batch chars ({total_after}) <= cap ({cap})"
    );
    assert!(
        entries
            .iter()
            .any(|e| e.content.contains("Batch budget overflow") && e.content.contains("blob:"))
    );
    assert!(entries[2].content.contains("export const ok = true;"));
    for id in new_ids {
        assert!(store.dir().join(format!("{id}.txt")).is_file());
    }
}

#[tokio::test]
async fn auto_413_recovery_compacts_history_and_retries_once_successfully() {
    let dir = tempfile::tempdir().expect("tempdir");
    let coder = Arc::new(Scripted413Provider {
        turns: Mutex::new(
            vec![
                Err(ProviderError::RequestTooLarge {
                    model: "qwen/qwen3-32b".into(),
                    limit_tokens: Some(8_000),
                    requested_tokens: Some(11_400),
                    message: "Limit 8000, Requested 11400".into(),
                    hint: Some("Try /compact".into()),
                }),
                Ok(vec![
                    ProviderEvent::TextDelta("Recovered after auto-compaction.".into()),
                    ProviderEvent::Usage(TokenUsage {
                        input: 1_200,
                        output: 20,
                        ..Default::default()
                    }),
                    ProviderEvent::Done {
                        stop_reason: StopReason::EndTurn,
                    },
                ]),
            ]
            .into(),
        ),
        seen_requests: Mutex::new(Vec::new()),
    });

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        Arc::clone(&coder) as Arc<dyn ProviderAdapter>,
    );
    let mut models = BTreeMap::new();
    models.insert(
        ModelRole::Coder,
        test_model_cfg("qwen/qwen3-32b", Some(6_500)),
    );
    let config = AthenaConfig::default();

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(NoopVerifier),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let mut history = vec![
        Message::user_text("Build TypeScript API"),
        Message::assistant_text("x".repeat(6_000)),
        Message::user_text("Add tests"),
        Message::assistant_text("y".repeat(6_000)),
    ];

    let sink = Arc::new(CollectingEventSink::new());
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run_with_history(
            backend,
            UserInput::text_only("Continue finishing tests"),
            Some("s-413".into()),
            Some(&mut history),
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("should recover from 413");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert!(res.summary.contains("Recovered after auto-compaction."));

    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ProviderRetry { status: Some(413), reason, .. }
            if reason.contains("11.4k > 8.0k limit") && reason.contains("auto-compacting")
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
    );

    let cp = dir.path().join(".athena/sessions/s-413/checkpoint.md");
    assert!(cp.is_file());
    let cp_md = fs::read_to_string(&cp).expect("read checkpoint");
    assert!(cp_md.contains("## Original User Task"));
    assert!(cp_md.contains("## Files Already Created / Modified"));
    assert!(cp_md.contains("## What Is Still Missing / Immediate Next Step"));
    assert!(cp_md.contains("Do NOT re-read already-verified files"));
    assert_eq!(coder.seen_requests.lock().expect("lock").len(), 2);
}

#[test]
fn rich_checkpoint_includes_file_summaries_and_missing_items() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut meta = CheckpointMetadata {
        original_goal: "Build Express API with Vitest tests".into(),
        verifier_status: Some("failed (missing tests)".into()),
        missing_items: vec!["tests/ is empty; create Vitest integration tests next".into()],
        ..Default::default()
    };
    meta.modified_files.insert("src/app.ts".into());
    meta.file_summaries.insert(
        "src/app.ts".into(),
        "Express routes and auth middleware".into(),
    );

    let outcome =
        compact_session_history(dir.path(), "s-rich", &[], &meta, 2, Some(5_000)).expect("compact");
    let md = fs::read_to_string(&outcome.checkpoint_path).expect("read");
    assert!(md.contains("Build Express API with Vitest tests"));
    assert!(md.contains("`src/app.ts` — Express routes and auth middleware"));
    assert!(md.contains("tests/ is empty; create Vitest integration tests next"));
    assert!(md.contains("Do NOT re-read already-verified files unless editing them."));
}

#[test]
fn v4_1_harmless_redirects_and_workspace_mkdir_classification() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    let vitest_pipe = format!("cd {} && npx vitest run 2>&1 | tail -40", root.display());
    let cls_ok = athena_core::classify_bash_command(&vitest_pipe, root);
    assert_eq!(cls_ok.tier, athena_types::RiskTier::Tier0, "got {cls_ok:?}");

    let dev_null = "npx vitest run >/dev/null 2>&1";
    assert_eq!(
        athena_core::classify_bash_command(dev_null, root).tier,
        athena_types::RiskTier::Tier0
    );

    let file_redir = athena_core::classify_bash_command("npx vitest run > out.txt", root);
    assert_eq!(file_redir.tier, athena_types::RiskTier::Tier2);
    assert!(file_redir.session_pattern.is_none());

    let mkdir_in =
        athena_core::classify_bash_command(&format!("mkdir -p {}/tests", root.display()), root);
    assert_eq!(mkdir_in.tier, athena_types::RiskTier::Tier1);
    assert_eq!(mkdir_in.session_pattern.as_deref(), Some("mkdir *"));

    let mkdir_out = athena_core::classify_bash_command("mkdir -p /tmp/outside-athena-test", root);
    assert_eq!(mkdir_out.tier, athena_types::RiskTier::Tier2);
}

#[tokio::test]
async fn v4_1_network_drop_exhausting_retries_triggers_fallback_provider() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // Primary server immediately closes TCP socket without sending HTTP response (EOF/drop).
    let drop_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind drop");
    let drop_addr = drop_listener.local_addr().expect("drop addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = drop_listener.accept().await {
            drop(socket);
        }
    });

    // Fallback server returns a valid SSE response.
    let ok_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ok");
    let ok_addr = ok_listener.local_addr().expect("ok addr");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = ok_listener.accept().await {
            let mut buf = vec![0u8; 65536];
            let _ = socket.read(&mut buf).await;
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"from net fallback\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let client = athena_providers::registry::default_http_client().expect("client");
    let primary: Arc<dyn ProviderAdapter> = Arc::new(athena_providers::StandardProvider::new(
        client.clone(),
        athena_providers::StandardProviderConfig::new(
            ProviderKind::OpenAiCompat,
            format!("http://{drop_addr}/v1"),
        )
        .with_retries(1, std::time::Duration::from_millis(5)),
        athena_providers::OpenAiChatCodec::new(false),
    ));
    let fallback: Arc<dyn ProviderAdapter> = Arc::new(athena_providers::StandardProvider::new(
        client,
        athena_providers::StandardProviderConfig::new(
            ProviderKind::OpenAiCompat,
            format!("http://{ok_addr}/v1"),
        )
        .with_retries(0, std::time::Duration::from_millis(5)),
        athena_providers::OpenAiChatCodec::new(false),
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut providers = BTreeMap::new();
    providers.insert(ModelRole::Coder, primary);
    let mut fallback_providers = BTreeMap::new();
    fallback_providers.insert(ModelRole::Coder, (fallback, "model-b".to_string()));
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("model-a", None));
    let config = AthenaConfig::default();

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers,
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(NoopVerifier),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let sink = Arc::new(CollectingEventSink::new());
    let res = engine
        .run(
            backend,
            UserInput::text_only("hi"),
            None,
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("should fall back on network drop");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert!(res.summary.contains("from net fallback"));
    assert!(
        sink.events()
            .await
            .iter()
            .any(|e| matches!(e, AgentEvent::EscalationTriggered { .. }))
    );
}
