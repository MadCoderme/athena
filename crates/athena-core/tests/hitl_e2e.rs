use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    CheckpointMetadata, CoreError, DefaultContextStrategy, InteractionHandler, LocalBackend,
    NullEventSink, VerifierHook, VerifierResult, WorkflowEngine, compact_session_history,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::{DownloadedSkill, SkillError, SkillRegistry};
use athena_tools::ToolRegistry;
use athena_types::{
    AthenaConfig, ModelConfig, ModelRole, PermissionDecision, PermissionRequest, PlanDecision,
    ProviderKind, RunStatus, SkillRiskLevel, SkillSearchCandidate, SkillTrustCard, SkillsConfig,
    TokenUsage, UserAnswer, UserInput, UserQuestion,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct ScriptedProvider {
    turns: Mutex<VecDeque<Vec<ProviderEvent>>>,
    seen_requests: Mutex<Vec<ChatRequest>>,
}

impl ScriptedProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            seen_requests: Mutex::new(Vec::new()),
        }
    }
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
        self.seen_requests.lock().expect("lock").push(req);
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
    async fn run(
        &self,
        _backend: &dyn athena_core::ExecutionBackend,
    ) -> Result<Vec<VerifierResult>, CoreError> {
        Ok(Vec::new())
    }
}

struct MockSkillRegistry {
    files: BTreeMap<String, String>,
    trusted: bool,
}

#[async_trait]
impl SkillRegistry for MockSkillRegistry {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _cfg: &SkillsConfig,
    ) -> Result<Vec<SkillSearchCandidate>, SkillError> {
        Ok(Vec::new())
    }

    async fn fetch_skill(
        &self,
        repo: &str,
        skill_path: &str,
        _cfg: &SkillsConfig,
    ) -> Result<DownloadedSkill, SkillError> {
        Ok(DownloadedSkill {
            repo: repo.to_string(),
            skill_path: skill_path.to_string(),
            commit_sha: "abc123def456".to_string(),
            trusted: self.trusted,
            files: self.files.clone(),
        })
    }
}

struct RecordingInteraction {
    confirm_calls: Mutex<Vec<PermissionRequest>>,
    confirm_decisions: Mutex<VecDeque<PermissionDecision>>,
    skill_cards: Mutex<Vec<SkillTrustCard>>,
    skill_decisions: Mutex<VecDeque<PermissionDecision>>,
    questions: Mutex<Vec<UserQuestion>>,
    answers: Mutex<VecDeque<UserAnswer>>,
    plan_decisions: Mutex<VecDeque<PlanDecision>>,
    seen_plans: Mutex<Vec<(String, String)>>,
}

impl RecordingInteraction {
    fn new() -> Self {
        Self {
            confirm_calls: Mutex::new(Vec::new()),
            confirm_decisions: Mutex::new(VecDeque::new()),
            skill_cards: Mutex::new(Vec::new()),
            skill_decisions: Mutex::new(VecDeque::new()),
            questions: Mutex::new(Vec::new()),
            answers: Mutex::new(VecDeque::new()),
            plan_decisions: Mutex::new(VecDeque::new()),
            seen_plans: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl InteractionHandler for RecordingInteraction {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        self.confirm_calls.lock().expect("lock").push(req);
        Ok(self
            .confirm_decisions
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(PermissionDecision::AllowOnce))
    }

    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        self.skill_cards.lock().expect("lock").push(card);
        Ok(self
            .skill_decisions
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(PermissionDecision::Deny))
    }

    async fn ask_user(&self, req: UserQuestion) -> Result<UserAnswer, CoreError> {
        self.questions.lock().expect("lock").push(req);
        Ok(self
            .answers
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(UserAnswer {
                selected_index: Some(0),
                text: "default".into(),
            }))
    }

    async fn review_plan(
        &self,
        plan_md: &str,
        plan_path: &Path,
    ) -> Result<PlanDecision, CoreError> {
        self.seen_plans
            .lock()
            .expect("lock")
            .push((plan_md.to_string(), plan_path.display().to_string()));
        Ok(self
            .plan_decisions
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(PlanDecision::Approve))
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
            input: 50,
            output: 15,
            ..Default::default()
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn test_model_cfg() -> ModelConfig {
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
    }
}

fn make_engine(
    coder: Arc<ScriptedProvider>,
    interaction: Arc<RecordingInteraction>,
    registry: Arc<dyn SkillRegistry>,
    plan_mode: bool,
) -> WorkflowEngine {
    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Coder, coder);
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg());
    let config = AthenaConfig::default();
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
        skill_registry: registry,
        interaction,
        plan_mode,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    }
}

fn empty_registry() -> Arc<dyn SkillRegistry> {
    Arc::new(MockSkillRegistry {
        files: BTreeMap::new(),
        trusted: true,
    })
}

#[tokio::test]
async fn tier0_auto_allows_tier2_denies_with_reason_and_pattern_suppresses_repeats() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("notes.txt"), "hello\n").expect("write");

    let coder = Arc::new(ScriptedProvider::new(vec![
        // Tier-0 read-only should NOT trigger confirm_action.
        tool_turn("c1", "read_file", json!({ "path": "notes.txt" })),
        // Tier-2 bash denied with explanation.
        tool_turn("c2", "bash", json!({ "command": "rm notes.txt" })),
        // Tier-2 mutating single command allowed for session pattern `touch *`.
        tool_turn("c3", "bash", json!({ "command": "touch first.txt" })),
        // Second `touch` must NOT trigger confirm_action again.
        tool_turn("c4", "bash", json!({ "command": "touch second.txt" })),
        text_turn("All done."),
    ]));
    let interaction = Arc::new(RecordingInteraction::new());
    {
        let mut q = interaction.confirm_decisions.lock().expect("lock");
        q.push_back(PermissionDecision::DenyWithReason(
            "use rust instead".into(),
        ));
        q.push_back(PermissionDecision::AllowSessionPattern("touch *".into()));
    }

    let engine = make_engine(
        Arc::clone(&coder),
        Arc::clone(&interaction),
        empty_registry(),
        false,
    );
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run(
            backend,
            UserInput::text_only("Inspect and touch"),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);

    // Only the `rm` call and the FIRST `touch` call should have prompted.
    let prompts = interaction.confirm_calls.lock().expect("lock");
    assert_eq!(prompts.len(), 2, "got prompts: {prompts:?}");
    assert_eq!(prompts[0].action_summary, "rm notes.txt");
    assert_eq!(prompts[1].action_summary, "touch first.txt");

    // Verify Denial reason was fed back to the model in a ToolResult.
    let seen = coder.seen_requests.lock().expect("lock");
    let has_reason = seen.iter().any(|r| {
        r.messages.iter().any(|m| {
            m.content.iter().any(|p| match p {
                athena_types::ContentPart::ToolResult { content, .. } => {
                    content.contains("use rust instead")
                }
                _ => false,
            })
        })
    });
    assert!(has_reason, "expected DenyWithReason text in model input");
    assert!(
        dir.path().join("notes.txt").exists(),
        "denied rm must not execute"
    );
}

#[tokio::test]
async fn ask_user_injects_answer_and_survives_compaction_decisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let coder = Arc::new(ScriptedProvider::new(vec![
        tool_turn(
            "q1",
            "ask_user",
            json!({
                "question": "Which API style?",
                "options": ["REST", "GraphQL"],
                "allow_freeform": true
            }),
        ),
        text_turn("Will use GraphQL."),
    ]));
    let interaction = Arc::new(RecordingInteraction::new());
    interaction
        .answers
        .lock()
        .expect("lock")
        .push_back(UserAnswer {
            selected_index: Some(1),
            text: "GraphQL".into(),
        });

    let engine = make_engine(
        Arc::clone(&coder),
        Arc::clone(&interaction),
        empty_registry(),
        false,
    );
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run(
            backend,
            UserInput::text_only("Design the API"),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(interaction.questions.lock().expect("lock").len(), 1);

    let seen = coder.seen_requests.lock().expect("lock");
    assert!(seen[1].messages.iter().any(|m| {
        m.content.iter().any(|p| match p {
            athena_types::ContentPart::ToolResult { content, .. } => {
                content.contains("User answer: GraphQL")
            }
            _ => false,
        })
    }));

    // Direct check of checkpoint formatting with HITL decision note.
    let meta = CheckpointMetadata {
        original_goal: "Design the API".into(),
        decisions: vec!["Q: Which API style? -> A: GraphQL".into()],
        ..Default::default()
    };
    let outcome = compact_session_history(dir.path(), "s-hitl", &[], &meta, 2, Some(10_000))
        .expect("compact");
    let md = fs::read_to_string(&outcome.checkpoint_path).expect("read checkpoint");
    assert!(md.contains("Q: Which API style? -> A: GraphQL"));
}

#[tokio::test]
async fn plan_mode_revises_then_approves_before_editing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let coder = Arc::new(ScriptedProvider::new(vec![
        // Initial plan draft.
        text_turn("# Plan v1\n- Write out.txt"),
        // Revised plan after feedback.
        text_turn("# Plan v2\n- Write out.txt with greeting"),
        // Coding phase executes write_file after approval.
        tool_turn(
            "w1",
            "write_file",
            json!({ "path": "out.txt", "content": "hi\n" }),
        ),
        text_turn("Created out.txt"),
    ]));
    let interaction = Arc::new(RecordingInteraction::new());
    {
        let mut p = interaction.plan_decisions.lock().expect("lock");
        p.push_back(PlanDecision::Revise("Include a greeting".into()));
        p.push_back(PlanDecision::Approve);
    }

    let engine = make_engine(
        Arc::clone(&coder),
        Arc::clone(&interaction),
        empty_registry(),
        true,
    );
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run(
            backend,
            UserInput::text_only("Create greeting file"),
            Some("plan-sess".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert!(dir.path().join("out.txt").is_file());

    let plan_path = dir.path().join(".athena/sessions/plan-sess/plan.md");
    assert!(plan_path.is_file());
    let saved = fs::read_to_string(&plan_path).expect("read plan");
    assert!(saved.contains("Plan v2"));
    assert_eq!(interaction.seen_plans.lock().expect("lock").len(), 2);
}

#[tokio::test]
async fn install_skill_deny_leaves_skills_untouched_and_approve_writes_meta() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut files = BTreeMap::new();
    files.insert(
        "SKILL.md".into(),
        "---\nname: demo-tool\ndescription: Demo specialized skill.\n---\nUse demo tool safely.\n"
            .into(),
    );
    let registry: Arc<dyn SkillRegistry> = Arc::new(MockSkillRegistry {
        files,
        trusted: true,
    });

    // 1. Deny leaves .athena/skills/ untouched.
    let coder_deny = Arc::new(ScriptedProvider::new(vec![
        tool_turn(
            "i1",
            "install_skill",
            json!({ "repo": "anthropics/skills", "skill_path": "skills/demo-tool", "scope": "project" }),
        ),
        text_turn("Proceeding without skill."),
    ]));
    let int_deny = Arc::new(RecordingInteraction::new());
    int_deny
        .skill_decisions
        .lock()
        .expect("lock")
        .push_back(PermissionDecision::Deny);

    let mut engine_deny = make_engine(
        coder_deny,
        Arc::clone(&int_deny),
        Arc::clone(&registry),
        false,
    );
    engine_deny.config.tools.lazy_loading = false;
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let _ = engine_deny
        .run(
            Arc::clone(&backend) as Arc<dyn athena_core::ExecutionBackend>,
            UserInput::text_only("Install demo-tool"),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run deny");
    assert_eq!(int_deny.skill_cards.lock().expect("lock").len(), 1);
    assert_eq!(
        int_deny.skill_cards.lock().expect("lock")[0].risk_level,
        SkillRiskLevel::Low
    );
    assert!(!dir.path().join(".athena/skills/demo-tool").exists());

    // 2. Approve writes .athena-meta.json with pinned commit SHA.
    let coder_ok = Arc::new(ScriptedProvider::new(vec![
        tool_turn(
            "i2",
            "install_skill",
            json!({ "repo": "anthropics/skills", "skill_path": "skills/demo-tool", "scope": "project" }),
        ),
        text_turn("Installed and activated."),
    ]));
    let int_ok = Arc::new(RecordingInteraction::new());
    int_ok
        .skill_decisions
        .lock()
        .expect("lock")
        .push_back(PermissionDecision::AllowOnce);

    let mut engine_ok = make_engine(coder_ok, int_ok, registry, false);
    engine_ok.config.tools.lazy_loading = false;
    let _ = engine_ok
        .run(
            backend,
            UserInput::text_only("Install demo-tool"),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run ok");
    let meta = fs::read_to_string(
        dir.path()
            .join(".athena/skills/demo-tool/.athena-meta.json"),
    )
    .expect("read meta");
    assert!(meta.contains("abc123def456"));
}
