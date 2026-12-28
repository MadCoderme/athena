use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    AutoPolicyHandler, CollectingEventSink, DefaultContextStrategy, LocalBackend, SessionStore,
    VerifierHook, VerifierResult, WorkflowEngine,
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
use futures_util::stream;
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct Always413Provider {
    calls: Arc<AtomicUsize>,
    limit_tokens: u64,
}

#[async_trait]
impl ProviderAdapter for Always413Provider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        _req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ProviderError::RequestTooLarge {
            model: "groq-8k".into(),
            limit_tokens: Some(self.limit_tokens),
            requested_tokens: Some(self.limit_tokens + 2500),
            message: "Request too large for model".into(),
            hint: None,
        })
    }
}

struct ScriptedProvider {
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    responses: Mutex<VecDeque<Vec<ProviderEvent>>>,
}

#[async_trait]
impl ProviderAdapter for ScriptedProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.requests.lock().expect("lock").push(req.messages);
        let events = self
            .responses
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| {
                vec![
                    ProviderEvent::TextDelta("Done.".into()),
                    ProviderEvent::Usage(TokenUsage::default()),
                    ProviderEvent::Done {
                        stop_reason: StopReason::EndTurn,
                    },
                ]
            });
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
}

struct NoopVerifier;

#[async_trait]
impl VerifierHook for NoopVerifier {
    async fn run(
        &self,
        _backend: &dyn athena_core::ExecutionBackend,
    ) -> Result<Vec<VerifierResult>, athena_core::CoreError> {
        Ok(vec![])
    }
}

fn mock_model(name: &str, max_request_tokens: Option<u64>) -> ModelConfig {
    ModelConfig {
        provider: ProviderKind::OpenAiCompat,
        model: name.into(),
        base_url: None,
        api_key_env: None,
        supports_vision: false,
        max_tokens: None,
        temperature: None,
        extra_headers: BTreeMap::new(),
        fallback_provider: None,
        fallback_model: None,
        context_window: None,
        max_request_tokens,
    }
}

fn make_engine(
    config: AthenaConfig,
    provider: Arc<dyn ProviderAdapter>,
    coder_model: ModelConfig,
) -> WorkflowEngine {
    let mut providers = BTreeMap::new();
    providers.insert(ModelRole::Coder, provider);
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, coder_model);

    WorkflowEngine {
        config: config.clone(),
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        verifier: Arc::new(NoopVerifier),
        repo_map: Some("mock repo".into()),
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Arc::new(athena_ext::HookRunner::default()),
    }
}

fn tool_call_events(calls: &[(&str, &str, serde_json::Value)]) -> Vec<ProviderEvent> {
    let mut events = Vec::new();
    for (id, name, args) in calls {
        events.push(ProviderEvent::ToolCallStart {
            id: (*id).into(),
            name: (*name).into(),
        });
        events.push(ProviderEvent::ToolCallArgsDelta {
            id: (*id).into(),
            delta: args.to_string(),
        });
        events.push(ProviderEvent::ToolCallEnd { id: (*id).into() });
    }
    events.push(ProviderEvent::Done {
        stop_reason: StopReason::ToolUse,
    });
    events
}

#[tokio::test]
async fn compaction_loop_circuit_breaker_halts_after_at_most_one_413_compaction() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Always413Provider {
        calls: Arc::clone(&calls),
        limit_tokens: 8000,
    });

    let cfg = AthenaConfig::default();
    let engine = make_engine(cfg, provider, mock_model("groq-8k", Some(8000)));
    let sink = Arc::new(CollectingEventSink::default());

    let res = engine
        .run(
            backend,
            UserInput::text_only("Fix webhook retries"),
            Some("v81-413-loop".into()),
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(res.status, RunStatus::LimitReached);
    assert!(
        res.summary.contains("Stopped compaction loop"),
        "expected circuit-breaker summary, got: {}",
        res.summary
    );
    let total_calls = calls.load(Ordering::SeqCst);
    assert!(
        total_calls <= 2,
        "expected circuit breaker to halt after at most 1 compaction retry, got {total_calls} calls"
    );

    let events = sink.events().await;
    let compactions = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ContextCompacted { .. }))
        .count();
    assert!(
        compactions <= 1,
        "expected at most 1 ContextCompacted event, got {compactions}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::BudgetReached { .. })),
        "expected BudgetReached event"
    );
}

#[tokio::test]
async fn small_tpm_model_shrinks_parallel_read_batch_inline_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body_a = "a".repeat(5200);
    let body_b = "b".repeat(5200);
    fs::write(dir.path().join("big_a.txt"), &body_a).expect("write a");
    fs::write(dir.path().join("big_b.txt"), &body_b).expect("write b");

    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(ScriptedProvider {
        requests: Arc::clone(&requests),
        responses: Mutex::new(VecDeque::from([
            tool_call_events(&[
                ("r1", "read_file", json!({ "path": "big_a.txt" })),
                ("r2", "read_file", json!({ "path": "big_b.txt" })),
            ]),
            vec![
                ProviderEvent::TextDelta("Read complete.".into()),
                ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                },
            ],
        ])),
    });

    let cfg = AthenaConfig::default();
    let engine = make_engine(cfg, provider, mock_model("groq-8k", Some(8000)));
    let sink = Arc::new(CollectingEventSink::default());

    let res = engine
        .run(
            backend,
            UserInput::text_only("Read both files"),
            Some("v81-small-tpm".into()),
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);

    let events = sink.events().await;
    let total_truncated: usize = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCompleted {
                name,
                truncated_chars,
                ..
            } if name == "read_file" => Some(*truncated_chars),
            _ => None,
        })
        .sum();
    assert!(
        total_truncated > 0,
        "expected small-TPM budget to spill oversized parallel read_file output to blob"
    );

    let second_req_json = serde_json::to_string(&requests.lock().expect("lock")[1]).expect("json");
    assert!(
        second_req_json.contains("blob:"),
        "expected blob handle reference in tool result under small-TPM cap"
    );
}

#[tokio::test]
async fn cross_turn_duplicate_read_file_is_blocked_until_edited() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("a.ts"), "export const version = 1;\n").expect("write a.ts");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let store = SessionStore::open_in_workspace(dir.path()).expect("store");
    let session_id = "v81-cross-turn-dup";

    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(ScriptedProvider {
        requests: Arc::clone(&requests),
        responses: Mutex::new(VecDeque::from([
            // Turn 1: initial read_file
            tool_call_events(&[("t1r", "read_file", json!({ "path": "a.ts" }))]),
            vec![
                ProviderEvent::TextDelta("Read v1.".into()),
                ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                },
            ],
            // Turn 2: redundant cross-turn read_file (no edit)
            tool_call_events(&[("t2r", "read_file", json!({ "path": "a.ts" }))]),
            vec![
                ProviderEvent::TextDelta("Used cached copy.".into()),
                ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                },
            ],
            // Turn 3: edit_file invalidates cache, then read_file returns fresh v2
            tool_call_events(&[(
                "t3e",
                "edit_file",
                json!({
                    "path": "a.ts",
                    "old_str": "version = 1",
                    "new_str": "version = 2"
                }),
            )]),
            tool_call_events(&[("t3r", "read_file", json!({ "path": "a.ts" }))]),
            vec![
                ProviderEvent::TextDelta("Confirmed v2.".into()),
                ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                },
            ],
        ])),
    });

    let cfg = AthenaConfig::default();
    let engine = make_engine(cfg, provider, mock_model("mock-coder", None));
    let sink = Arc::new(CollectingEventSink::default());

    let r1 = engine
        .run(
            backend.clone(),
            UserInput::text_only("Read a.ts"),
            Some(session_id.into()),
            sink.clone(),
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("turn 1");
    assert_eq!(r1.status, RunStatus::Succeeded);

    let r2 = engine
        .run(
            backend.clone(),
            UserInput::text_only("Read a.ts again"),
            Some(session_id.into()),
            sink.clone(),
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("turn 2");
    assert_eq!(r2.status, RunStatus::Succeeded);

    let r3 = engine
        .run(
            backend,
            UserInput::text_only("Bump version to 2 and re-read"),
            Some(session_id.into()),
            sink,
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("turn 3");
    assert_eq!(r3.status, RunStatus::Succeeded);

    let reqs = requests.lock().expect("lock");
    // Turn 1 step 2 has fresh v1 content
    let t1_step2 = serde_json::to_string(&reqs[1]).expect("json");
    assert!(t1_step2.contains("version = 1"), "turn 1 read missing v1");
    // Turn 2 step 2 has cached duplicate reminder
    let t2_step2 = serde_json::to_string(&reqs[3]).expect("json");
    assert!(
        t2_step2.contains("already in context above and has not changed since last read"),
        "expected cross-turn duplicate reminder in turn 2, got: {t2_step2}"
    );
    // Turn 3 step 3 (after edit_file) reads fresh v2 content, not cached reminder
    let t3_step3 = serde_json::to_string(&reqs[6]).expect("json");
    assert!(
        t3_step3.contains("export const version = 2;"),
        "expected fresh v2 content after edit_file, got: {t3_step3}"
    );
}
