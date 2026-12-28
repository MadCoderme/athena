use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    CoreError, DefaultContextStrategy, InteractionHandler, LocalBackend, NullEventSink,
    VerifierHook, VerifierResult, WorkflowEngine, classify_tool_risk,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_sandbox::SandboxManager;
use athena_skills::DefaultSkillRegistry;
use athena_tools::{LocalToolRuntime, SandboxPromoteTool, ToolContext, ToolPlugin, ToolRegistry};
use athena_types::{
    AthenaConfig, ModelConfig, ModelRole, PermissionDecision, PermissionRequest, PlanDecision,
    ProviderKind, RiskTier, RunStatus, SkillTrustCard, TokenUsage, UserAnswer, UserInput,
    UserQuestion,
};
use serde_json::json;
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
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        _req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let events = self
            .turns
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| {
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Done {
                        stop_reason: StopReason::EndTurn,
                    },
                ]
            });
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }
}

struct NoopVerifier;

#[async_trait]
impl VerifierHook for NoopVerifier {
    async fn run(
        &self,
        _backend: &dyn athena_core::ExecutionBackend,
    ) -> Result<Vec<VerifierResult>, CoreError> {
        Ok(Vec::new())
    }
}

struct RecordingConfirmHandler {
    calls: Mutex<Vec<PermissionRequest>>,
    decision: PermissionDecision,
}

#[async_trait]
impl InteractionHandler for RecordingConfirmHandler {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        self.calls.lock().expect("lock").push(req);
        Ok(self.decision.clone())
    }

    async fn confirm_skill_install(
        &self,
        _card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        Ok(PermissionDecision::Deny)
    }

    async fn ask_user(&self, _q: UserQuestion) -> Result<UserAnswer, CoreError> {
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
}

fn tool_turn(id: &str, name: &str, args: serde_json::Value) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::ToolCallStart {
            id: id.into(),
            name: name.into(),
        },
        ProviderEvent::ToolCallArgsDelta {
            id: id.into(),
            delta: args.to_string(),
        },
        ProviderEvent::ToolCallEnd { id: id.into() },
        ProviderEvent::Usage(TokenUsage {
            input: 50,
            output: 20,
            ..Default::default()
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
            input: 40,
            output: 10,
            ..Default::default()
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn build_engine(
    coder: Arc<dyn ProviderAdapter>,
    handler: Arc<dyn InteractionHandler>,
) -> WorkflowEngine {
    let config = AthenaConfig::default();
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    providers.insert(ModelRole::Coder, coder);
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
        config: config.clone(),
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        verifier: Arc::new(NoopVerifier),
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: handler,
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    }
}

#[test]
fn sandbox_risk_tiers_enforce_tier0_offline_tier2_network_and_tier1_promote() {
    let ws = Path::new("/tmp/ws");

    assert_eq!(
        classify_tool_risk(
            "sandbox_run",
            &json!({ "language": "python", "network": false }),
            ws
        )
        .tier,
        RiskTier::Tier0
    );
    assert_eq!(
        classify_tool_risk(
            "sandbox_run",
            &json!({ "language": "python", "network": true }),
            ws
        )
        .tier,
        RiskTier::Tier2
    );
    assert_eq!(
        classify_tool_risk("sandbox_fork", &json!({ "network": false }), ws).tier,
        RiskTier::Tier0
    );
    assert_eq!(
        classify_tool_risk("sandbox_fork", &json!({ "network": true }), ws).tier,
        RiskTier::Tier2
    );
    assert_eq!(
        classify_tool_risk("sandbox_diff", &json!({ "sandbox_id": "sb-1" }), ws).tier,
        RiskTier::Tier0
    );
    assert_eq!(
        classify_tool_risk("sandbox_discard", &json!({ "sandbox_id": "sb-1" }), ws).tier,
        RiskTier::Tier0
    );
    assert_eq!(
        classify_tool_risk("sandbox_promote", &json!({ "sandbox_id": "sb-1" }), ws).tier,
        RiskTier::Tier1
    );
}

#[tokio::test]
async fn workflow_auto_allows_offline_sandbox_run_and_gates_network_sandbox_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));

    // 1. Offline sandbox_run -> 0 confirm_action calls.
    let handler_offline = Arc::new(RecordingConfirmHandler {
        calls: Mutex::new(Vec::new()),
        decision: PermissionDecision::Deny,
    });
    let coder_offline = ScriptedProvider::new(vec![
        tool_turn(
            "call_1",
            "sandbox_run",
            json!({ "language": "python", "code": "print('ok')", "network": false }),
        ),
        text_turn("Ran offline experiment."),
    ]);
    let mut engine_offline = build_engine(coder_offline, handler_offline.clone());
    engine_offline.config.tools.lazy_loading = false;
    let res = engine_offline
        .run(
            backend.clone(),
            UserInput::text_only("test python snippet"),
            Some("v7-m3-offline".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run offline");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert!(
        handler_offline.calls.lock().expect("lock").is_empty(),
        "network=false sandbox_run must be Tier 0 auto-allow"
    );

    // 2. Network-enabled sandbox_run -> MUST trigger Tier 2 confirm_action!
    let handler_net = Arc::new(RecordingConfirmHandler {
        calls: Mutex::new(Vec::new()),
        decision: PermissionDecision::Deny,
    });
    let coder_net = ScriptedProvider::new(vec![
        tool_turn(
            "call_2",
            "sandbox_run",
            json!({ "language": "python", "code": "print('net')", "network": true }),
        ),
        text_turn("Network run was blocked."),
    ]);
    let mut engine_net = build_engine(coder_net, handler_net.clone());
    engine_net.config.tools.lazy_loading = false;
    let res_net = engine_net
        .run(
            backend,
            UserInput::text_only("run networked experiment"),
            Some("v7-m3-net".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run net");
    assert_eq!(res_net.status, RunStatus::Succeeded);
    let calls = handler_net.calls.lock().expect("lock");
    assert_eq!(calls.len(), 1, "network=true sandbox_run must prompt HITL");
    assert_eq!(calls[0].tier, RiskTier::Tier2);
    assert_eq!(calls[0].tool_name, "sandbox_run");
}

#[tokio::test]
async fn sandbox_promote_refuses_when_verify_command_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(dir.path())
            .status()
            .expect("init")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.email", "t@example.com"])
            .current_dir(dir.path())
            .status()
            .expect("email")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir.path())
            .status()
            .expect("name")
            .success()
    );
    fs::write(dir.path().join("app.txt"), "original\n").expect("write");
    assert!(
        Command::new("git")
            .args(["add", "app.txt"])
            .current_dir(dir.path())
            .status()
            .expect("add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(dir.path())
            .status()
            .expect("commit")
            .success()
    );

    let mgr = SandboxManager::new(dir.path());
    let info = mgr.fork(Some("bad-change")).expect("fork");
    let mut edits = BTreeMap::new();
    edits.insert("app.txt".into(), "broken\n".into());
    mgr.write_files(&info.id, &edits).expect("write");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);
    let out = SandboxPromoteTool
        .execute(
            &ctx,
            json!({ "sandbox_id": info.id, "verify_command": "exit 1" }),
        )
        .await
        .expect("promote exec");
    assert!(out.is_error);
    assert!(out.content.contains("Refusing to promote"));
    assert_eq!(
        fs::read_to_string(dir.path().join("app.txt")).expect("read"),
        "original\n"
    );
}
