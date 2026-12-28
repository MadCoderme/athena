use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    AutoPolicyHandler, CollectingEventSink, DefaultContextStrategy, LocalBackend, SessionStore,
    ToolGroupState, VerifierHook, VerifierResult, WorkflowEngine, load_tools_tool_def,
    preactivate_groups_for_input,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::DefaultSkillRegistry;
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, AthenaConfig, ContextRef, ModelConfig, ModelRole, ProviderKind, RunStatus,
    TokenUsage, ToolDefinition, ToolGroup, ToolsConfig, UserInput,
};
use futures_util::stream;
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct RecordingMockProvider {
    requests: Arc<Mutex<Vec<Vec<ToolDefinition>>>>,
    responses: Mutex<VecDeque<Vec<ProviderEvent>>>,
}

#[async_trait]
impl ProviderAdapter for RecordingMockProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.requests.lock().expect("lock").push(req.tools);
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

fn mock_model(name: &str) -> ModelConfig {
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
        max_request_tokens: None,
    }
}

fn make_engine(config: AthenaConfig, provider: Arc<RecordingMockProvider>) -> WorkflowEngine {
    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Coder, provider);
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, mock_model("mock-coder"));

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
        files_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Arc::new(athena_ext::HookRunner::default()),
    }
}

#[tokio::test]
async fn fresh_session_loads_only_core_and_saves_over_50_pct_schema_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingMockProvider {
        requests: Arc::clone(&requests),
        responses: Mutex::new(VecDeque::new()),
    });

    let cfg = AthenaConfig::default();
    assert!(cfg.tools.lazy_loading);
    let engine = make_engine(cfg.clone(), provider);
    let sink = Arc::new(CollectingEventSink::default());
    let res = engine
        .run(
            backend,
            UserInput::text_only("Fix typo in README"),
            None,
            sink,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);

    let sent_tools = requests.lock().expect("lock")[0].clone();
    assert!(
        sent_tools.len() <= 10,
        "expected <= 10 core tools, got {}: {:?}",
        sent_tools.len(),
        sent_tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );
    assert!(sent_tools.iter().any(|t| t.name == "load_tools"));
    assert!(!sent_tools.iter().any(|t| t.name == "browser_open"));
    assert!(!sent_tools.iter().any(|t| t.name == "lsp_diagnostics"));

    let mut all_defs = ToolRegistry::with_defaults().definitions();
    all_defs.push(load_tools_tool_def());
    let core_bytes = serde_json::to_vec(&sent_tools).unwrap().len();
    let full_bytes = serde_json::to_vec(&all_defs).unwrap().len();
    assert!(
        core_bytes * 2 < full_bytes,
        "expected >= 50% schema reduction ({core_bytes} vs {full_bytes} bytes)"
    );
}

#[tokio::test]
async fn load_tools_preserves_core_prefix_bytes_and_auto_loads_guessed_tool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let store = SessionStore::open_in_workspace(dir.path()).expect("store");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingMockProvider {
        requests: Arc::clone(&requests),
        responses: Mutex::new(VecDeque::from([
            // Step 1: explicitly load browser group
            vec![
                ProviderEvent::ToolCallStart {
                    id: "c1".into(),
                    name: "load_tools".into(),
                },
                ProviderEvent::ToolCallArgsDelta {
                    id: "c1".into(),
                    delta: json!({ "groups": ["browser"] }).to_string(),
                },
                ProviderEvent::ToolCallEnd { id: "c1".into() },
                ProviderEvent::Done {
                    stop_reason: StopReason::ToolUse,
                },
            ],
            // Step 2: guess unloaded `git_status` directly -> triggers auto-load safety guard
            vec![
                ProviderEvent::ToolCallStart {
                    id: "c2".into(),
                    name: "git_status".into(),
                },
                ProviderEvent::ToolCallArgsDelta {
                    id: "c2".into(),
                    delta: "{}".into(),
                },
                ProviderEvent::ToolCallEnd { id: "c2".into() },
                ProviderEvent::Done {
                    stop_reason: StopReason::ToolUse,
                },
            ],
            // Step 3: finish
            vec![
                ProviderEvent::TextDelta("All set.".into()),
                ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                },
            ],
        ])),
    });

    let engine = make_engine(AthenaConfig::default(), provider);
    let sink = Arc::new(CollectingEventSink::default());
    let res = engine
        .run(
            backend,
            UserInput::text_only("Check page"),
            Some("lazy-s1".into()),
            sink.clone(),
            Some(&store),
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);

    {
        let reqs = requests.lock().expect("lock");
        assert!(reqs.len() >= 3);
        let core_len = reqs[0].len();
        // Prefix-cache guarantee: core tools stay byte-identical and at the exact front!
        assert_eq!(
            serde_json::to_vec(&reqs[0]).unwrap(),
            serde_json::to_vec(&reqs[1][..core_len]).unwrap(),
            "core prefix mutated after load_tools!"
        );
        assert!(reqs[1].iter().any(|t| t.name == "browser_open"));
        assert!(!reqs[1].iter().any(|t| t.name == "git_status"));
        // Step 3 now includes git_status appended after browser!
        assert!(reqs[2].iter().any(|t| t.name == "git_status"));
        assert_eq!(
            serde_json::to_vec(&reqs[1]).unwrap(),
            serde_json::to_vec(&reqs[2][..reqs[1].len()]).unwrap(),
            "previously loaded prefix mutated after auto-loading git!"
        );
    }

    // Persisted in SQLite for /resume!
    let saved_groups = store.get_enabled_tool_groups("lazy-s1").expect("groups");
    assert!(saved_groups.contains(&"browser".to_string()));
    assert!(saved_groups.contains(&"git".to_string()));

    let events = sink.events().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolGroupsLoaded { groups, .. } if groups.contains(&"browser".to_string())
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolGroupsLoaded { groups, .. } if groups.contains(&"git".to_string())
    )));
}

#[test]
fn prune_unused_on_compact_keeps_core_preload_and_used_groups() {
    let mut defs = ToolRegistry::with_defaults().definitions();
    defs.push(load_tools_tool_def());
    let cfg = ToolsConfig {
        lazy_loading: true,
        preload: vec!["ast".into()],
        prune_unused_on_compact: true,
    };
    let mut state = ToolGroupState::new(defs, &cfg, false);
    state.activate_groups(&[ToolGroup::Browser, ToolGroup::Git, ToolGroup::Lsp]);
    state.mark_tool_used("git_status");

    let pruned = state.prune_unused();
    assert!(pruned.contains(&ToolGroup::Browser));
    assert!(pruned.contains(&ToolGroup::Lsp));
    assert!(!pruned.contains(&ToolGroup::Ast));
    assert!(!pruned.contains(&ToolGroup::Git));
    assert!(state.is_tool_loaded("read_file"));
    assert!(state.is_tool_loaded("ast_outline"));
    assert!(state.is_tool_loaded("git_status"));
    assert!(!state.is_tool_loaded("browser_open"));
}

#[test]
fn preactivate_groups_for_input_handles_urls_symbols_and_plain_prompts() {
    // Plain prompt -> strictly core only
    assert!(
        preactivate_groups_for_input(&UserInput::text_only("fix bug in parser"), false).is_empty()
    );

    // URL -> browser + web
    let url_groups = preactivate_groups_for_input(
        &UserInput::text_only("Open http://localhost:3000 and check console errors"),
        false,
    );
    assert!(url_groups.contains(&ToolGroup::Browser));
    assert!(url_groups.contains(&ToolGroup::Web));

    // @symbol -> ast
    let sym_input = UserInput {
        text: "Explain this".into(),
        attachments: vec![],
        references: vec![ContextRef::Symbol {
            path: PathBuf::from("src/lib.rs"),
            name: "run".into(),
        }],
    };
    assert_eq!(
        preactivate_groups_for_input(&sym_input, false),
        vec![ToolGroup::Ast]
    );

    // @diff -> git
    let diff_input = UserInput {
        text: "Review".into(),
        attachments: vec![],
        references: vec![ContextRef::GitDiff { staged: false }],
    };
    assert_eq!(
        preactivate_groups_for_input(&diff_input, false),
        vec![ToolGroup::Git]
    );
}

#[test]
fn minimal_openrouter_config_does_not_inherit_ghost_anthropic_or_gemini_roles() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("athena.toml"),
        r#"
[models.coder]
provider = "openrouter"
model = "openrouter/free"
api_key_env = "OPENROUTER_API_KEY"
"#,
    )
    .unwrap();
    let cfg = AthenaConfig::load(dir.path(), None, &Default::default()).expect("load");
    assert_eq!(cfg.models.coder.provider, ProviderKind::OpenRouter);
    assert!(cfg.models.scout.is_none());
    assert!(cfg.models.escalate.is_none());
    assert!(cfg.models.verify.is_none());
    assert!(cfg.models.vision.is_none());
    assert!(cfg.models.btw.is_none());
}
