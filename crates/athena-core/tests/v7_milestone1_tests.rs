use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    CoreError, DefaultContextStrategy, InteractionHandler, LocalBackend, NullEventSink,
    VerifierHook, VerifierResult, WorkflowEngine, compute_error_signature,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::{DownloadedSkill, SkillError, SkillRegistry};
use athena_tools::ToolRegistry;
use athena_types::{
    AthenaConfig, ModelConfig, ModelRole, PermissionDecision, PermissionRequest, PlanDecision,
    ProviderKind, RunStatus, SkillSearchCandidate, SkillTrustCard, SkillsConfig, TokenUsage,
    UserAnswer, UserInput, UserQuestion,
};
use tokio_util::sync::CancellationToken;

struct RecordingProvider {
    turns: Mutex<VecDeque<Vec<ProviderEvent>>>,
    seen_requests: Mutex<Vec<ChatRequest>>,
}

impl RecordingProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            seen_requests: Mutex::new(Vec::new()),
        })
    }

    fn request_count(&self) -> usize {
        self.seen_requests.lock().expect("lock").len()
    }

    fn all_text_in_request(&self, idx: usize) -> String {
        let guard = self.seen_requests.lock().expect("lock");
        let Some(req) = guard.get(idx) else {
            return String::new();
        };
        let mut out = String::new();
        for msg in &req.messages {
            for part in &msg.content {
                if let athena_types::ContentPart::Text { text, .. } = part {
                    out.push_str(text);
                    out.push('\n');
                }
            }
        }
        out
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
        self.seen_requests.lock().expect("lock").push(req);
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

struct ScriptedDomainVerifier {
    command: String,
    outcomes: Mutex<VecDeque<(bool, String)>>,
}

#[async_trait]
impl VerifierHook for ScriptedDomainVerifier {
    async fn run(
        &self,
        _backend: &dyn athena_core::ExecutionBackend,
    ) -> Result<Vec<VerifierResult>, CoreError> {
        let (passed, out) = self
            .outcomes
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or((true, "ok".into()));
        let sig = if passed {
            None
        } else {
            Some(compute_error_signature(&out))
        };
        Ok(vec![VerifierResult {
            command: self.command.clone(),
            passed,
            error_signature: sig,
            raw_output: out.clone(),
            minified_output: out,
        }])
    }
}

struct CountingMockSkillRegistry {
    search_calls: AtomicUsize,
    fetch_calls: AtomicUsize,
    candidates: Vec<SkillSearchCandidate>,
    files: BTreeMap<String, String>,
}

impl CountingMockSkillRegistry {
    fn new(candidates: Vec<SkillSearchCandidate>, skill_body: &str) -> Arc<Self> {
        let mut files = BTreeMap::new();
        files.insert("SKILL.md".to_string(), skill_body.to_string());
        Arc::new(Self {
            search_calls: AtomicUsize::new(0),
            fetch_calls: AtomicUsize::new(0),
            candidates,
            files,
        })
    }

    fn searches(&self) -> usize {
        self.search_calls.load(Ordering::SeqCst)
    }

    fn fetches(&self) -> usize {
        self.fetch_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SkillRegistry for CountingMockSkillRegistry {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _cfg: &SkillsConfig,
    ) -> Result<Vec<SkillSearchCandidate>, SkillError> {
        self.search_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.candidates.clone())
    }

    async fn fetch_skill(
        &self,
        repo: &str,
        skill_path: &str,
        _cfg: &SkillsConfig,
    ) -> Result<DownloadedSkill, SkillError> {
        self.fetch_calls.fetch_add(1, Ordering::SeqCst);
        Ok(DownloadedSkill {
            repo: repo.to_string(),
            skill_path: skill_path.to_string(),
            commit_sha: "deadbeef01020304".to_string(),
            trusted: true,
            files: self.files.clone(),
        })
    }
}

struct FixedSkillDecisionHandler {
    skill_decision: PermissionDecision,
    seen_cards: Mutex<Vec<SkillTrustCard>>,
}

#[async_trait]
impl InteractionHandler for FixedSkillDecisionHandler {
    async fn confirm_action(
        &self,
        _req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        Ok(PermissionDecision::AllowOnce)
    }

    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        self.seen_cards.lock().expect("lock").push(card);
        Ok(self.skill_decision.clone())
    }

    async fn ask_user(&self, _q: UserQuestion) -> Result<UserAnswer, CoreError> {
        Ok(UserAnswer {
            text: "ok".into(),
            selected_index: None,
        })
    }

    async fn review_plan(
        &self,
        _plan_md: &str,
        _plan_path: &std::path::Path,
    ) -> Result<PlanDecision, CoreError> {
        Ok(PlanDecision::Approve)
    }
}

fn text_turn(text: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextDelta(text.into()),
        ProviderEvent::Usage(TokenUsage {
            input: 100,
            output: 20,
            ..Default::default()
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn mock_model_cfg(name: &str) -> ModelConfig {
    ModelConfig {
        provider: ProviderKind::OpenAiCompat,
        model: name.into(),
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

fn build_engine(
    coder: Arc<dyn ProviderAdapter>,
    escalate: Option<Arc<dyn ProviderAdapter>>,
    verifier: Arc<dyn VerifierHook>,
    registry: Arc<dyn SkillRegistry>,
    interaction: Arc<dyn InteractionHandler>,
) -> WorkflowEngine {
    let config = AthenaConfig::default();
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    providers.insert(ModelRole::Coder, coder);
    models.insert(ModelRole::Coder, mock_model_cfg("mock-coder"));
    if let Some(esc) = escalate {
        providers.insert(ModelRole::Escalate, esc);
        models.insert(ModelRole::Escalate, mock_model_cfg("mock-escalate"));
    }
    WorkflowEngine {
        config: config.clone(),
        providers,
        fallback_providers: BTreeMap::new(),
        models,
        pricing: PricingTable::default(),
        tools: Arc::new(ToolRegistry::with_defaults()),
        context_strategy: Arc::new(DefaultContextStrategy::from_config(&config.context)),
        verifier,
        repo_map: None,
        skill_registry: registry,
        interaction,
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    }
}

#[tokio::test]
async fn general_task_makes_zero_skill_searches_and_emits_no_hint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let coder = RecordingProvider::new(vec![text_turn("Added helper.")]);
    let registry = CountingMockSkillRegistry::new(vec![], "");
    let handler = Arc::new(FixedSkillDecisionHandler {
        skill_decision: PermissionDecision::Deny,
        seen_cards: Mutex::new(Vec::new()),
    });

    let engine = build_engine(
        coder.clone(),
        None,
        Arc::new(NoopVerifier),
        registry.clone(),
        handler,
    );
    let res = engine
        .run(
            backend,
            UserInput::text_only("write a helper function to parse CSV lines"),
            Some("v7-general".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(registry.searches(), 0);
    assert_eq!(registry.fetches(), 0);
    let req_text = coder.all_text_in_request(0);
    assert!(!req_text.contains("[skill-hint:"));
}

#[tokio::test]
async fn installed_expo_skill_injects_local_hint_with_zero_remote_calls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let skill_dir = dir.path().join(".athena/skills/expo-eas");
    fs::create_dir_all(&skill_dir).expect("mkdir");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: expo-eas\ndescription: Manage Expo and EAS builds.\ntags: [expo, eas]\n---\n\nEXPO_BODY_SECRET\n",
    )
    .expect("write");

    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let coder = RecordingProvider::new(vec![text_turn("Checked EAS config.")]);
    let registry = CountingMockSkillRegistry::new(vec![], "");
    let handler = Arc::new(FixedSkillDecisionHandler {
        skill_decision: PermissionDecision::Deny,
        seen_cards: Mutex::new(Vec::new()),
    });

    let engine = build_engine(
        coder.clone(),
        None,
        Arc::new(NoopVerifier),
        registry.clone(),
        handler,
    );
    let res = engine
        .run(
            backend,
            UserInput::text_only("fix my expo eas build failure"),
            Some("v7-local-expo".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(registry.searches(), 0);
    let req_text = coder.all_text_in_request(0);
    assert!(
        req_text.contains(
            "[skill-hint: installed skill 'expo-eas' matches this task; call activate_skill(\"expo-eas\").]"
        ),
        "expected local skill hint in request"
    );
    assert!(
        !req_text.contains("EXPO_BODY_SECRET"),
        "body must not be loaded at startup"
    );
}

#[tokio::test]
async fn uncovered_terraform_task_injects_domain_gap_hint_with_zero_startup_calls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let coder = RecordingProvider::new(vec![text_turn("Ready to plan.")]);
    let registry = CountingMockSkillRegistry::new(vec![], "");
    let handler = Arc::new(FixedSkillDecisionHandler {
        skill_decision: PermissionDecision::Deny,
        seen_cards: Mutex::new(Vec::new()),
    });

    let engine = build_engine(
        coder.clone(),
        None,
        Arc::new(NoopVerifier),
        registry.clone(),
        handler,
    );
    let res = engine
        .run(
            backend,
            UserInput::text_only("write a terraform module for an S3 bucket"),
            Some("v7-tf-gap".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(registry.searches(), 0);
    let req_text = coder.all_text_in_request(0);
    assert!(req_text.contains(
        "[skill-hint: specialized domain 'terraform' has no installed skill; call search_skills(\"terraform\") if specialized guidance is needed.]"
    ));
}

#[tokio::test]
async fn trigger3_installs_prisma_skill_on_approve_and_repairs_without_escalation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let coder = RecordingProvider::new(vec![
        text_turn("Initial edit."),
        text_turn("First repair."),
        text_turn("Skill-guided repair."),
    ]);
    let escalate = RecordingProvider::new(vec![text_turn("Escalated.")]);
    let verifier = Arc::new(ScriptedDomainVerifier {
        command: "npx prisma migrate dev".into(),
        outcomes: Mutex::new(VecDeque::from([
            (false, "Error P1001: Can't reach database server".into()),
            (false, "Error P1001: Can't reach database server".into()),
            (true, "Migration succeeded".into()),
        ])),
    });
    let registry = CountingMockSkillRegistry::new(
        vec![SkillSearchCandidate {
            id: "prisma-migrations".into(),
            name: "prisma-migrations".into(),
            description: "Troubleshoot Prisma migration errors.".into(),
            repo: "anthropics/skills".into(),
            skill_path: "skills/prisma-migrations".into(),
            trusted: true,
            has_scripts: false,
        }],
        "---\nname: prisma-migrations\ndescription: Prisma guide.\ntags: [prisma]\n---\n\nCheck DATABASE_URL and run prisma generate before migrate.\n",
    );
    let handler = Arc::new(FixedSkillDecisionHandler {
        skill_decision: PermissionDecision::AllowOnce,
        seen_cards: Mutex::new(Vec::new()),
    });

    let engine = build_engine(
        coder.clone(),
        Some(escalate.clone()),
        verifier,
        registry.clone(),
        handler.clone(),
    );
    let res = engine
        .run(
            backend,
            UserInput::text_only("update database schema"),
            Some("v7-prisma-approve".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(registry.searches(), 1);
    assert_eq!(registry.fetches(), 1);
    assert_eq!(handler.seen_cards.lock().expect("lock").len(), 1);
    assert_eq!(
        escalate.request_count(),
        0,
        "skill-guided repair should resolve issue without escalating"
    );
    assert!(
        dir.path()
            .join(".athena/skills/prisma-migrations/SKILL.md")
            .is_file()
    );
    let repair2_text = coder.all_text_in_request(2);
    assert!(repair2_text.contains("### Skill Recovery Guidance (prisma)"));
    assert!(repair2_text.contains("Check DATABASE_URL and run prisma generate before migrate."));
}

#[tokio::test]
async fn trigger3_denied_install_does_not_commit_and_escalates_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let coder =
        RecordingProvider::new(vec![text_turn("Initial edit."), text_turn("First repair.")]);
    let escalate = RecordingProvider::new(vec![text_turn("Escalated fix.")]);
    let verifier = Arc::new(ScriptedDomainVerifier {
        command: "npx prisma migrate dev".into(),
        outcomes: Mutex::new(VecDeque::from([
            (false, "Error P1001: Can't reach database server".into()),
            (false, "Error P1001: Can't reach database server".into()),
            (true, "Migration succeeded".into()),
        ])),
    });
    let registry = CountingMockSkillRegistry::new(
        vec![SkillSearchCandidate {
            id: "prisma-migrations".into(),
            name: "prisma-migrations".into(),
            description: "Troubleshoot Prisma migration errors.".into(),
            repo: "anthropics/skills".into(),
            skill_path: "skills/prisma-migrations".into(),
            trusted: true,
            has_scripts: false,
        }],
        "---\nname: prisma-migrations\ndescription: Prisma guide.\ntags: [prisma]\n---\n\nBody.\n",
    );
    let handler = Arc::new(FixedSkillDecisionHandler {
        skill_decision: PermissionDecision::Deny,
        seen_cards: Mutex::new(Vec::new()),
    });

    let engine = build_engine(
        coder,
        Some(escalate.clone()),
        verifier,
        registry.clone(),
        handler.clone(),
    );
    let res = engine
        .run(
            backend,
            UserInput::text_only("update database schema"),
            Some("v7-prisma-deny".into()),
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");

    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(registry.searches(), 1);
    assert_eq!(registry.fetches(), 1);
    assert_eq!(handler.seen_cards.lock().expect("lock").len(), 1);
    assert!(
        !dir.path().join(".athena/skills/prisma-migrations").exists(),
        "denied skill must NOT be committed"
    );
    assert_eq!(
        escalate.request_count(),
        1,
        "should fall through to Escalate when install is denied"
    );
}
