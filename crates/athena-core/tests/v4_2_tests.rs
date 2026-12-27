use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use athena_core::{
    CollectingEventSink, CoreError, DefaultContextStrategy, ExecutionBackend, InteractionHandler,
    LocalBackend, VerifierHook, VerifierResult, WorkflowEngine,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::DefaultSkillRegistry;
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, AthenaConfig, BudgetKind, ModelConfig, ModelRole, PermissionDecision,
    PermissionRequest, PlanDecision, ProviderKind, RunStatus, SkillTrustCard, TokenUsage,
    UserAnswer, UserInput, UserQuestion,
};
use tokio_util::sync::CancellationToken;

struct RecordingProvider {
    turns: Mutex<VecDeque<Vec<ProviderEvent>>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl RecordingProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl ProviderAdapter for RecordingProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.requests.lock().expect("lock").push(req);
        let events = self
            .turns
            .lock()
            .expect("lock")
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
}

struct NoopVerifier;

#[async_trait]
impl VerifierHook for NoopVerifier {
    async fn run(&self, _backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        Ok(Vec::new())
    }
}

struct BudgetMockInteraction {
    allow_continue: bool,
    continue_calls: Mutex<Vec<(BudgetKind, String, String)>>,
    confirm_delay: Duration,
}

impl BudgetMockInteraction {
    fn new(allow_continue: bool, confirm_delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            allow_continue,
            continue_calls: Mutex::new(Vec::new()),
            confirm_delay,
        })
    }
}

#[async_trait]
impl InteractionHandler for BudgetMockInteraction {
    async fn confirm_action(
        &self,
        _req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        if !self.confirm_delay.is_zero() {
            tokio::time::sleep(self.confirm_delay).await;
        }
        Ok(PermissionDecision::AllowOnce)
    }

    async fn confirm_skill_install(
        &self,
        _card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        Ok(PermissionDecision::Deny)
    }

    async fn ask_user(&self, _req: UserQuestion) -> Result<UserAnswer, CoreError> {
        Ok(UserAnswer {
            selected_index: None,
            text: String::new(),
        })
    }

    async fn review_plan(
        &self,
        _plan_md: &str,
        _plan_path: &Path,
    ) -> Result<PlanDecision, CoreError> {
        Ok(PlanDecision::Approve)
    }

    async fn confirm_continue_budget(
        &self,
        kind: BudgetKind,
        current: &str,
        limit: &str,
    ) -> Result<bool, CoreError> {
        self.continue_calls.lock().expect("lock").push((
            kind,
            current.to_string(),
            limit.to_string(),
        ));
        Ok(self.allow_continue)
    }
}

fn tool_turn(id: &str, name: &str, args: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::ToolCallStart {
            id: id.into(),
            name: name.into(),
        },
        ProviderEvent::ToolCallArgsDelta {
            id: id.into(),
            delta: args.into(),
        },
        ProviderEvent::ToolCallEnd { id: id.into() },
        ProviderEvent::Usage(TokenUsage {
            input: 100,
            output: 20,
            cache_read: 0,
            cache_write: 0,
            cost_usd: 0.001,
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn text_turn(text: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextDelta(text.into()),
        ProviderEvent::Usage(TokenUsage {
            input: 100,
            output: 25,
            cache_read: 0,
            cache_write: 0,
            cost_usd: 0.001,
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn build_engine(
    provider: Arc<dyn ProviderAdapter>,
    interaction: Arc<dyn InteractionHandler>,
    max_steps: usize,
) -> WorkflowEngine {
    let mut config = AthenaConfig::default();
    config.workspace.max_steps_per_node = max_steps;
    config.models.scout = None;
    config.models.verify = None;
    config.models.escalate = None;

    let mut providers = BTreeMap::new();
    providers.insert(ModelRole::Coder, provider);
    let mut models = BTreeMap::new();
    models.insert(
        ModelRole::Coder,
        ModelConfig {
            provider: ProviderKind::OpenAiCompat,
            model: "mock-coder".into(),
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
        },
    );

    WorkflowEngine {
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
        interaction,
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    }
}

#[tokio::test]
async fn step_limit_continues_when_handler_approves() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());

    let provider = RecordingProvider::new(vec![
        tool_turn("c1", "list_dir", r#"{"path":"."}"#),
        tool_turn(
            "c2",
            "write_file",
            r#"{"path":"a.txt","content":"step two"}"#,
        ),
        tool_turn(
            "c3",
            "write_file",
            r#"{"path":"done.txt","content":"finished after extend"}"#,
        ),
        text_turn("Completed all edits after extension."),
    ]);
    let interaction = BudgetMockInteraction::new(true, Duration::ZERO);
    let engine = build_engine(provider, interaction.clone(), 2);

    let result = engine
        .run(
            backend,
            UserInput::text_only("Create done.txt"),
            None,
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(result.status, RunStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("done.txt")).expect("read done.txt"),
        "finished after extend"
    );
    let calls = interaction.continue_calls.lock().expect("lock").clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, BudgetKind::StepLimit);
    assert_eq!(calls[0].1, "2");
    assert_eq!(calls[0].2, "2");

    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::BudgetReached {
            kind: BudgetKind::StepLimit,
            current,
            limit,
        } if current == "2" && limit == "2"
    )));
}

#[tokio::test]
async fn step_limit_stops_with_toolless_summary_when_declined() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());

    let provider = RecordingProvider::new(vec![
        tool_turn("c1", "list_dir", r#"{"path":"."}"#),
        tool_turn(
            "c2",
            "write_file",
            r#"{"path":"partial.txt","content":"wip"}"#,
        ),
        text_turn("Completed X; remaining Y."),
    ]);
    let interaction = BudgetMockInteraction::new(false, Duration::ZERO);
    let engine = build_engine(provider.clone(), interaction.clone(), 2);

    let result = engine
        .run(
            backend,
            UserInput::text_only("Do multi-step task"),
            None,
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(result.status, RunStatus::LimitReached);
    assert!(
        result.summary.contains("Completed X"),
        "unexpected summary: {}",
        result.summary
    );

    let reqs = provider.requests.lock().expect("lock").clone();
    assert_eq!(reqs.len(), 3);
    assert!(
        reqs[2].tools.is_empty(),
        "final summary call must pass tools = []"
    );
    let last_msg_text = reqs[2]
        .messages
        .last()
        .map(|m| m.text_concat())
        .unwrap_or_default();
    assert!(
        last_msg_text.contains("Execution limit reached"),
        "missing limit summary prompt: {last_msg_text}"
    );

    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::BudgetReached {
            kind: BudgetKind::StepLimit,
            current,
            limit,
        } if current == "2" && limit == "2"
    )));
}

#[tokio::test]
async fn active_duration_excludes_hitl_wait_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let sink = Arc::new(CollectingEventSink::new());

    let provider = RecordingProvider::new(vec![
        tool_turn("c1", "bash", r#"{"command":"echo hi > out.txt"}"#),
        text_turn("Done."),
    ]);
    let interaction = BudgetMockInteraction::new(false, Duration::from_millis(150));
    let engine = build_engine(provider, interaction, 5);

    let wall_t0 = Instant::now();
    let result = engine
        .run(
            backend,
            UserInput::text_only("Write out.txt via bash"),
            None,
            sink.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    let wall_ms = wall_t0.elapsed().as_millis() as u64;

    assert_eq!(result.status, RunStatus::Succeeded);
    assert!(
        wall_ms >= 140,
        "expected wall time >= 140ms, got {wall_ms}ms"
    );
    assert!(
        result.hitl_wait_ms >= 140,
        "expected hitl_wait_ms >= 140ms, got {}ms",
        result.hitl_wait_ms
    );
    assert!(
        result.active_duration_ms < result.hitl_wait_ms,
        "active_duration_ms ({}) should exclude hitl_wait_ms ({})",
        result.active_duration_ms,
        result.hitl_wait_ms
    );

    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::RunCompleted {
            active_duration_ms: Some(ms),
            ..
        } if *ms == result.active_duration_ms
    )));
}
