use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    ALREADY_VERIFIED_MARKER, AutoPolicyHandler, CoreError, DefaultContextStrategy,
    ExecutionBackend, LocalBackend, TurnVerificationTracker, VerifierHook, VerifierResult,
    WorkflowEngine, canonical_verify_keys,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_skills::DefaultSkillRegistry;
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, AthenaConfig, ModelConfig, ModelRole, ProviderKind, RunStatus, TokenUsage,
    UserInput,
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
                vec![ProviderEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }]
            });
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }
}

struct CountingVerifier {
    cmd: String,
    runs: Arc<AtomicUsize>,
}

#[async_trait]
impl VerifierHook for CountingVerifier {
    async fn run(&self, _backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(vec![VerifierResult {
            command: self.cmd.clone(),
            passed: true,
            error_signature: None,
            raw_output: "ok".into(),
            minified_output: "ok".into(),
        }])
    }

    async fn run_skipping(
        &self,
        backend: &dyn ExecutionBackend,
        already_verified: &TurnVerificationTracker,
    ) -> Result<Vec<VerifierResult>, CoreError> {
        if already_verified.is_already_verified(&self.cmd) {
            return Ok(vec![VerifierResult {
                command: self.cmd.clone(),
                passed: true,
                error_signature: None,
                raw_output: String::new(),
                minified_output: ALREADY_VERIFIED_MARKER.to_string(),
            }]);
        }
        self.run(backend).await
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
            input: 80,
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
            input: 80,
            output: 15,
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
    verifier: Arc<dyn VerifierHook>,
) -> WorkflowEngine {
    let mut config = AthenaConfig::default();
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
        verifier,
        repo_map: None,
        skill_registry: Arc::new(DefaultSkillRegistry::new()),
        interaction: Arc::new(AutoPolicyHandler::workspace_default()),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    }
}

#[test]
fn canonical_verify_keys_normalize_common_equivalences() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"demo","scripts":{"build":"tsc","test":"vitest run"}}"#,
    )
    .expect("write package.json");

    let mut t = TurnVerificationTracker::default();
    t.record_bash_success_in_workspace("cd /workspace && npm test", dir.path());
    assert!(t.is_already_verified("npm test"));
    assert!(t.is_already_verified("npx vitest run"));
    assert!(!t.is_already_verified("npx tsc --noEmit"));

    // `npm run build` with `"build": "tsc"` is a pure verifier command and must NOT clear `npm test`.
    assert!(t.is_pure_verifier_command("cd /workspace && npm run build", dir.path()));
    t.record_bash_success_in_workspace("cd /workspace && npm run build", dir.path());
    assert!(t.is_already_verified("npx tsc --noEmit"));
    assert!(t.is_already_verified("npm test"));

    // Any subsequent mutation invalidates previously verified commands.
    t.record_mutation(4);
    assert!(!t.is_already_verified("npx tsc --noEmit"));
    assert!(!t.is_already_verified("npm test"));
    assert!(
        canonical_verify_keys("cargo check --message-format=short")
            .contains(&"verify:cargo_check".to_string())
    );
    assert!(
        !canonical_verify_keys("cargo check --version").contains(&"verify:cargo_check".to_string())
    );
}

#[tokio::test]
async fn duplicate_verifier_skipped_when_passed_after_last_mutation_and_reruns_after_new_edit() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"dummy_v5\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("write");
    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));

    // Case 1: edit_file -> passing verification bash command -> VerifierHook skips.
    let runs_skip = Arc::new(AtomicUsize::new(0));
    let sink_skip = Arc::new(athena_core::CollectingEventSink::new());
    let engine_skip = build_engine(
        ScriptedProvider::new(vec![
            tool_turn("r1", "read_file", r#"{"path":"src/main.rs"}"#),
            tool_turn(
                "e1",
                "edit_file",
                r#"{"path":"src/main.rs","old_str":"fn main() {}","new_str":"fn main() { /* ok */ }"}"#,
            ),
            tool_turn(
                "b1",
                "bash",
                r#"{"command":"cargo check --message-format=short"}"#,
            ),
            text_turn("Verified."),
        ]),
        Arc::new(CountingVerifier {
            cmd: "cargo check --message-format=short".into(),
            runs: Arc::clone(&runs_skip),
        }),
    );
    let res_skip = engine_skip
        .run(
            Arc::clone(&backend),
            UserInput::text_only("Edit src/main.rs"),
            None,
            sink_skip.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run skip");
    assert_eq!(res_skip.status, RunStatus::Succeeded);
    assert_eq!(runs_skip.load(Ordering::SeqCst), 0);
    let events_skip = sink_skip.events().await;
    assert!(events_skip.iter().any(|e| matches!(
        e,
        AgentEvent::VerifierFinished {
            passed: true,
            minified_output,
            ..
        } if minified_output == ALREADY_VERIFIED_MARKER
    )));

    // Case 2: passing verification bash command -> edit_file AFTER -> VerifierHook MUST run.
    let runs_rerun = Arc::new(AtomicUsize::new(0));
    let sink_rerun = Arc::new(athena_core::CollectingEventSink::new());
    let engine_rerun = build_engine(
        ScriptedProvider::new(vec![
            tool_turn("r1", "read_file", r#"{"path":"src/main.rs"}"#),
            tool_turn(
                "b1",
                "bash",
                r#"{"command":"cargo check --message-format=short"}"#,
            ),
            tool_turn(
                "e1",
                "edit_file",
                r#"{"path":"src/main.rs","old_str":"/* ok */","new_str":"/* v2 */"}"#,
            ),
            text_turn("Edited after check."),
        ]),
        Arc::new(CountingVerifier {
            cmd: "cargo check --message-format=short".into(),
            runs: Arc::clone(&runs_rerun),
        }),
    );
    let res_rerun = engine_rerun
        .run(
            backend,
            UserInput::text_only("Edit again"),
            None,
            sink_rerun,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run rerun");
    assert_eq!(res_rerun.status, RunStatus::Succeeded);
    assert_eq!(runs_rerun.load(Ordering::SeqCst), 1);
}
