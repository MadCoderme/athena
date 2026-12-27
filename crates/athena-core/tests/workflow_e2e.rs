use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    AutoPolicyHandler, AutoVerifierHook, CollectingEventSink, DefaultContextStrategy,
    ExecutionBackend, LocalBackend, SessionStore, VerifierHook, VerifierResult, WorkflowEngine,
    compute_error_signature, read_handoff_packet,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::DefaultSkillRegistry;
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, AthenaConfig, ModelConfig, ModelRole, ProviderKind, RunStatus, TokenUsage,
    UserInput, VerifierConfig,
};
use tokio_util::sync::CancellationToken;

struct ScriptedProvider {
    turns: Mutex<VecDeque<Vec<ProviderEvent>>>,
}

impl ScriptedProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
        })
    }
}

#[async_trait]
impl ProviderAdapter for ScriptedProvider {
    async fn stream_chat(
        &self,
        _req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let events = self
            .turns
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or_else(|| {
                vec![ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }]
            });
        let stream = futures_util::stream::iter(events.into_iter().map(Ok));
        Ok(Box::pin(stream))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }
}

struct ScriptedVerifier {
    outcomes: Mutex<VecDeque<(bool, String)>>,
}

#[async_trait]
impl VerifierHook for ScriptedVerifier {
    async fn run(
        &self,
        _backend: &dyn ExecutionBackend,
    ) -> Result<Vec<VerifierResult>, athena_core::CoreError> {
        let (passed, out) = self
            .outcomes
            .lock()
            .expect("verifier lock")
            .pop_front()
            .unwrap_or((true, "ok".into()));
        let sig = if passed {
            None
        } else {
            Some(compute_error_signature(&out))
        };
        Ok(vec![VerifierResult {
            command: "mock-test".into(),
            passed,
            error_signature: sig,
            raw_output: out.clone(),
            minified_output: out,
        }])
    }
}

fn tool_call_events(id: &str, name: &str, args_json: &str, cost: f64) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::ToolCallStart {
            id: id.into(),
            name: name.into(),
        },
        ProviderEvent::ToolCallArgsDelta {
            id: id.into(),
            delta: args_json.into(),
        },
        ProviderEvent::ToolCallEnd { id: id.into() },
        ProviderEvent::Usage(TokenUsage {
            input: 100,
            output: 50,
            cache_read: 200,
            cache_write: 0,
            cost_usd: cost,
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn text_turn(text: &str, cost: f64) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextDelta(text.into()),
        ProviderEvent::Usage(TokenUsage {
            input: 80,
            output: 40,
            cache_read: 120,
            cache_write: 0,
            cost_usd: cost,
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn test_model_cfg(model: &str) -> ModelConfig {
    ModelConfig {
        provider: ProviderKind::OpenAiCompat,
        model: model.into(),
        base_url: None,
        api_key_env: None,
        supports_vision: false,
        max_tokens: Some(1024),
        temperature: Some(0.0),
        extra_headers: BTreeMap::new(),
        fallback_provider: None,
        fallback_model: None,
        context_window: None,
        max_request_tokens: None,
    }
}

#[tokio::test]
async fn full_master_agent_delegate_scout_verify_repair_lifecycle() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("app.txt"), "buggy\n").expect("write");

    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let store = SessionStore::open_in_workspace(dir.path()).expect("store");
    let sink = Arc::new(CollectingEventSink::new());

    let scout = ScriptedProvider::new(vec![
        // Parallel read-only batch + duplicate call check
        vec![
            ProviderEvent::ToolCallStart {
                id: "s1".into(),
                name: "read_file".into(),
            },
            ProviderEvent::ToolCallArgsDelta {
                id: "s1".into(),
                delta: r#"{"path":"app.txt"}"#.into(),
            },
            ProviderEvent::ToolCallEnd { id: "s1".into() },
            ProviderEvent::ToolCallStart {
                id: "s2".into(),
                name: "search".into(),
            },
            ProviderEvent::ToolCallArgsDelta {
                id: "s2".into(),
                delta: r#"{"pattern":"buggy"}"#.into(),
            },
            ProviderEvent::ToolCallEnd { id: "s2".into() },
            ProviderEvent::Done {
                stop_reason: StopReason::ToolUse,
            },
        ],
        // Repeat identical read_file to trigger duplicate-call blocker
        tool_call_events("s3", "read_file", r#"{"path":"app.txt"}"#, 0.0),
        text_turn("Found bug in app.txt line 1.", 0.0),
    ]);

    let coder = ScriptedProvider::new(vec![
        // Master Agent chooses to call delegate_scout for multi-file investigation
        tool_call_events(
            "d1",
            "delegate_scout",
            r#"{"question":"Where is the buggy string?"}"#,
            0.005,
        ),
        tool_call_events(
            "c1",
            "edit_file",
            r#"{"path":"app.txt","old_str":"buggy","new_str":"half_fixed"}"#,
            0.01,
        ),
        text_turn("Applied first patch.", 0.01),
        tool_call_events(
            "c2",
            "edit_file",
            r#"{"path":"app.txt","old_str":"half_fixed","new_str":"fixed"}"#,
            0.01,
        ),
        text_turn("Applied repair patch.", 0.01),
    ]);

    let verify_model = ScriptedProvider::new(vec![text_turn("Change half_fixed to fixed.", 0.002)]);

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Scout, scout);
    providers.insert(ModelRole::Coder, coder);
    providers.insert(ModelRole::Verify, verify_model);

    let mut models = BTreeMap::new();
    models.insert(ModelRole::Scout, test_model_cfg("mock-scout"));
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
    models.insert(ModelRole::Verify, test_model_cfg("mock-verify"));

    let config = AthenaConfig::default();
    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(ScriptedVerifier {
            outcomes: Mutex::new(
                vec![
                    (false, "FAIL: expected fixed got half_fixed".into()),
                    (true, "all tests passed".into()),
                ]
                .into(),
            ),
        }),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let result = engine
        .run(
            backend,
            UserInput::text_only("Fix the bug in app.txt"),
            Some("sess-e2e".into()),
            sink.clone(),
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(result.status, RunStatus::Succeeded);
    assert_eq!(
        fs::read_to_string(dir.path().join("app.txt")).expect("read"),
        "fixed\n"
    );
    assert!(read_handoff_packet(dir.path(), "sess-e2e").is_some());

    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::GraphNodeEntered {
            role: ModelRole::Scout,
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolBatchStarted { parallel: true, .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCompleted { summary, .. } if summary.contains("Already read in this step")
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::DiffProposed { path, .. } if path == "app.txt"
    )));
    assert!(store.get_session("sess-e2e").expect("get").is_some());
    assert_eq!(store.get_session_diffs("sess-e2e").expect("diffs").len(), 2);
}

#[tokio::test]
async fn single_file_task_skips_scout_and_chat_preserves_session_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let store = SessionStore::open_in_workspace(dir.path()).expect("store");
    let sink = Arc::new(CollectingEventSink::new());

    let scout = ScriptedProvider::new(vec![text_turn("should not be called", 0.01)]);
    let coder = ScriptedProvider::new(vec![
        // Turn 1: create counter.py directly without delegate_scout
        tool_call_events(
            "w1",
            "write_file",
            r#"{"path":"counter.py","content":"def count_words(s): return len(s.split())\n"}"#,
            0.005,
        ),
        text_turn("Created counter.py with count_words.", 0.005),
        // Turn 2: follow-up knows counter.py from history
        text_turn("Updated counter.py with char count.", 0.005),
    ]);

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Scout, scout);
    providers.insert(ModelRole::Coder, coder);

    let mut models = BTreeMap::new();
    models.insert(ModelRole::Scout, test_model_cfg("mock-scout"));
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));

    let mut config = AthenaConfig::default();
    config.models.verify = None;
    config.models.escalate = None;

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(ScriptedVerifier {
            outcomes: Mutex::new(vec![(true, "ok".into()), (true, "ok".into())].into()),
        }),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let mut history = Vec::new();
    let r1 = engine
        .run_with_history(
            Arc::clone(&backend),
            UserInput::text_only("Create counter.py with a word count function"),
            Some("chat-same-id".into()),
            Some(&mut history),
            sink.clone(),
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("turn 1");

    let r2 = engine
        .run_with_history(
            backend,
            UserInput::text_only("Now also add character count"),
            Some("chat-same-id".into()),
            Some(&mut history),
            sink.clone(),
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("turn 2");

    assert_eq!(r1.session_id, "chat-same-id");
    assert_eq!(r2.session_id, "chat-same-id");
    assert_eq!(history.len(), 4);
    assert!(history[1].text_concat().contains("counter.py"));
    assert!(
        store
            .get_session_messages("chat-same-id")
            .expect("msgs")
            .len()
            >= 4
    );

    let events = sink.events().await;
    assert!(!events.iter().any(|e| matches!(
        e,
        AgentEvent::GraphNodeEntered {
            role: ModelRole::Scout,
            ..
        }
    )));
}

struct RateLimitOnceProvider;

#[async_trait]
impl ProviderAdapter for RateLimitOnceProvider {
    async fn stream_chat(
        &self,
        _req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        Err(ProviderError::RateLimited(
            "Rate limit exceeded (429): daily limit".into(),
        ))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenRouter
    }
}

#[tokio::test]
async fn rate_limited_provider_uses_fallback_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());

    let mut config = AthenaConfig::default();
    config.models.scout = None;
    config.models.verify = None;
    config.models.escalate = None;

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Coder, Arc::new(RateLimitOnceProvider));
    let mut fallback_providers: BTreeMap<ModelRole, (Arc<dyn ProviderAdapter>, String)> =
        BTreeMap::new();
    fallback_providers.insert(
        ModelRole::Coder,
        (
            ScriptedProvider::new(vec![text_turn("recovered on fallback", 0.01)]),
            "fallback-coder".to_string(),
        ),
    );
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("primary-coder"));

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers,
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(ScriptedVerifier {
            outcomes: Mutex::new(vec![(true, "ok".into())].into()),
        }),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let res = engine
        .run(
            backend,
            UserInput::text_only("Do work"),
            None,
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert!(res.summary.contains("recovered on fallback"));
    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::EscalationTriggered { reason, .. } if reason.contains("falling back to `fallback-coder`")
    )));
}

struct CapturingProvider {
    captured: Arc<Mutex<Vec<ChatRequest>>>,
    turns: Mutex<VecDeque<Vec<ProviderEvent>>>,
}

#[async_trait]
impl ProviderAdapter for CapturingProvider {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.captured.lock().expect("cap").push(req);
        let events = self
            .turns
            .lock()
            .expect("turns")
            .pop_front()
            .unwrap_or_else(|| {
                vec![ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }]
            });
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }
}

#[tokio::test]
async fn prefix_stability_keeps_system_snapshot_and_tools_byte_identical_across_turns() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("init.txt"), "hello\n").expect("init file");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());
    let captured = Arc::new(Mutex::new(Vec::new()));

    let coder = Arc::new(CapturingProvider {
        captured: Arc::clone(&captured),
        turns: Mutex::new(
            vec![
                // Turn 1 step 1 creates a new file on disk!
                tool_call_events(
                    "w1",
                    "write_file",
                    r#"{"path":"created_later.txt","content":"new\n"}"#,
                    0.0,
                ),
                // Turn 1 step 2 finishes
                text_turn("created", 0.0),
                // Turn 2 runs after the new file exists on disk
                text_turn("follow-up done", 0.0),
            ]
            .into(),
        ),
    });

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Coder, coder);
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));

    let mut config = AthenaConfig::default();
    config.models.scout = None;
    config.models.verify = None;
    config.models.escalate = None;

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(ScriptedVerifier {
            outcomes: Mutex::new(vec![(true, "ok".into()), (true, "ok".into())].into()),
        }),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let mut history = Vec::new();
    engine
        .run_with_history(
            Arc::clone(&backend),
            UserInput::text_only("Create created_later.txt"),
            Some("prefix-sess".into()),
            Some(&mut history),
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("turn 1");

    engine
        .run_with_history(
            backend,
            UserInput::text_only("Confirm what was created"),
            Some("prefix-sess".into()),
            Some(&mut history),
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("turn 2");

    {
        let reqs = captured.lock().expect("reqs");
        assert_eq!(reqs.len(), 3);
        // System message (including workspace snapshot) MUST be byte-identical across step 1, step 2, and turn 2.
        assert_eq!(reqs[0].messages[0], reqs[1].messages[0]);
        assert_eq!(reqs[0].messages[0], reqs[2].messages[0]);
        // Tool schemas MUST be byte-identical and deterministically sorted.
        let tools0 = serde_json::to_string(&reqs[0].tools).unwrap();
        let tools1 = serde_json::to_string(&reqs[1].tools).unwrap();
        let tools2 = serde_json::to_string(&reqs[2].tools).unwrap();
        assert_eq!(tools0, tools1);
        assert_eq!(tools0, tools2);
        let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }
    // StepTiming event emitted for every LLM step.
    let events = sink.events().await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::StepTiming { .. }))
            .count(),
        3
    );
}

#[tokio::test]
async fn anti_thrashing_escalates_on_repeated_error_signature() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());

    let mut config = AthenaConfig::default();
    config.models.scout = None;
    config.models.verify = None;

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        ScriptedProvider::new(vec![
            text_turn("attempt 1", 0.01),
            text_turn("attempt 2", 0.01),
        ]),
    );
    providers.insert(
        ModelRole::Escalate,
        ScriptedProvider::new(vec![text_turn("escalated fix", 0.05)]),
    );

    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
    models.insert(ModelRole::Escalate, test_model_cfg("mock-escalate"));

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(ScriptedVerifier {
            outcomes: Mutex::new(
                vec![
                    (
                        false,
                        "2026-12-24T10:00:00Z error at src/a.rs:10: assertion failed".into(),
                    ),
                    (
                        false,
                        "2026-12-24T10:01:00Z error at src/a.rs:42: assertion failed".into(),
                    ),
                    (true, "ok".into()),
                ]
                .into(),
            ),
        }),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let result = engine
        .run(
            backend,
            UserInput::text_only("Fix flaky logic"),
            None,
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(result.status, RunStatus::Succeeded);
    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::EscalationTriggered {
            from_role: ModelRole::Coder,
            to_role: ModelRole::Escalate,
            ..
        }
    )));
}

#[tokio::test]
async fn hard_budget_circuit_breaker_halts_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());

    let mut config = AthenaConfig::default();
    config.workspace.max_task_cost_usd = 0.05;
    config.models.scout = None;
    config.models.verify = None;
    config.models.escalate = None;

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        ScriptedProvider::new(vec![
            tool_call_events("c1", "search", r#"{"pattern":"x"}"#, 0.06),
            text_turn("should never run", 0.05),
        ]),
    );
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));

    let engine = WorkflowEngine {
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        config,
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        verifier: Arc::new(AutoVerifierHook::new(VerifierConfig::default(), 4000)),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let result = engine
        .run(
            backend,
            UserInput::text_only("Do expensive work"),
            None,
            sink,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(result.status, RunStatus::BudgetExceeded);
}
