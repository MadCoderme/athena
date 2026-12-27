use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    AutoPolicyHandler, BlobStore, CollectingEventSink, CoreError, DefaultContextStrategy,
    ExecutionBackend, InteractionHandler, LocalBackend, NullEventSink, SessionStore, TurnControl,
    VerifierHook, VerifierResult, WorkflowEngine, classify_bash_command, classify_tool_risk,
};
use athena_providers::{
    AuthScheme, ChatRequest, OpenAiChatCodec, PricingTable, ProviderAdapter, ProviderError,
    ProviderEvent, ProviderStream, StandardProvider, StandardProviderConfig, StopReason,
};
use athena_skills::DefaultSkillRegistry;
use athena_tools::{
    EditFileTool, ListDirTool, LocalToolRuntime, ReadFileTool, SearchTool, ToolContext, ToolPlugin,
    ToolRegistry, WriteFileTool, ast::build_repo_map,
};
use athena_types::{
    AgentEvent, AthenaConfig, ContentPart, Message, ModelConfig, ModelRole, PermissionDecision,
    PermissionRequest, PlanDecision, ProviderKind, RiskTier, RunStatus, SkillTrustCard, TokenUsage,
    UserAnswer, UserInput, UserQuestion,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

struct ScriptedProvider {
    turns: Mutex<VecDeque<Result<Vec<ProviderEvent>, ProviderError>>>,
    seen_requests: Mutex<Vec<ChatRequest>>,
}

impl ScriptedProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns.into_iter().map(Ok).collect()),
            seen_requests: Mutex::new(Vec::new()),
        }
    }

    fn with_results(turns: Vec<Result<Vec<ProviderEvent>, ProviderError>>) -> Self {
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

struct DelayedToolProvider {
    turns: Mutex<VecDeque<Vec<ProviderEvent>>>,
    seen_requests: Mutex<Vec<ChatRequest>>,
}

impl DelayedToolProvider {
    fn new(turns: Vec<Vec<ProviderEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            seen_requests: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ProviderAdapter for DelayedToolProvider {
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

struct ScriptedVerifier {
    outcomes: Mutex<VecDeque<(bool, String)>>,
}

#[async_trait]
impl VerifierHook for ScriptedVerifier {
    async fn run(&self, _backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        let Some((passed, out)) = self.outcomes.lock().expect("lock").pop_front() else {
            return Ok(Vec::new());
        };
        Ok(vec![VerifierResult {
            command: "npx tsc --noEmit".into(),
            passed,
            error_signature: if passed {
                None
            } else {
                Some("sig-tsc-1".into())
            },
            raw_output: out.clone(),
            minified_output: out,
        }])
    }
}

struct NoopVerifier;

#[async_trait]
impl VerifierHook for NoopVerifier {
    async fn run(&self, _backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        Ok(Vec::new())
    }
}

fn tool_turn(id: &str, name: &str, args: Value) -> Vec<ProviderEvent> {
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
            input: 80,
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
            input: 80,
            output: 15,
            ..Default::default()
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

async fn spawn_capture_server(
    status: u16,
    content_type: &str,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_clone = Arc::clone(&bodies);
    let ct = content_type.to_string();

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 65536];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            if let Some((_, payload)) = raw.split_once("\r\n\r\n") {
                bodies_clone.lock().expect("lock").push(payload.to_string());
            }
            let reason = if status == 429 {
                "Too Many Requests"
            } else {
                "OK"
            };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}/v1"), bodies)
}

#[tokio::test]
async fn fallback_endpoint_strictly_receives_fallback_model_id_on_429() {
    let sse_ok = "data: {\"choices\":[{\"delta\":{\"content\":\"from model-b\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (primary_url, primary_bodies) = spawn_capture_server(
        429,
        "application/json",
        r#"{"error":{"message":"rate limit exceeded"}}"#,
    )
    .await;
    let (fallback_url, fallback_bodies) =
        spawn_capture_server(200, "text/event-stream", sse_ok).await;

    let client = reqwest::Client::new();
    let primary_adapter: Arc<dyn ProviderAdapter> = Arc::new(StandardProvider::new(
        client.clone(),
        StandardProviderConfig::new(ProviderKind::OpenAiCompat, primary_url)
            .with_api_key(Some("k1".into()))
            .with_auth(AuthScheme::Bearer)
            .with_retries(0, std::time::Duration::from_millis(1)),
        OpenAiChatCodec::new(false),
    ));
    let fallback_adapter: Arc<dyn ProviderAdapter> = Arc::new(StandardProvider::new(
        client,
        StandardProviderConfig::new(ProviderKind::OpenAiCompat, fallback_url)
            .with_api_key(Some("k2".into()))
            .with_auth(AuthScheme::Bearer)
            .with_retries(0, std::time::Duration::from_millis(1)),
        OpenAiChatCodec::new(false),
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut providers = BTreeMap::new();
    providers.insert(ModelRole::Coder, primary_adapter);
    let mut fallback_providers = BTreeMap::new();
    fallback_providers.insert(ModelRole::Coder, (fallback_adapter, "model-b".to_string()));
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("model-a"));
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
    let res = engine
        .run(
            backend,
            UserInput::text_only("say hi"),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run should fall back");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert!(res.summary.contains("from model-b"));

    let p_json: Value =
        serde_json::from_str(&primary_bodies.lock().expect("lock")[0]).expect("primary json");
    let f_json: Value =
        serde_json::from_str(&fallback_bodies.lock().expect("lock")[0]).expect("fallback json");
    assert_eq!(p_json["model"], "model-a");
    assert_eq!(f_json["model"], "model-b");
}

#[tokio::test]
async fn verifier_failure_routes_directly_to_active_coder_without_verify_llm() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("app.ts"),
        "export const x: number = 'bad';\n",
    )
    .expect("write");

    let coder = Arc::new(ScriptedProvider::new(vec![
        tool_turn("r1", "read_file", json!({ "path": "app.ts" })),
        text_turn("Initial pass done."),
        tool_turn(
            "e1",
            "edit_file",
            json!({ "path": "app.ts", "old_str": "'bad'", "new_str": "42" }),
        ),
        text_turn("Fixed type error."),
    ]));
    let verify_llm = Arc::new(ScriptedProvider::new(vec![text_turn(
        "SHOULD NOT BE CALLED",
    )]));

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        Arc::clone(&coder) as Arc<dyn ProviderAdapter>,
    );
    providers.insert(
        ModelRole::Verify,
        Arc::clone(&verify_llm) as Arc<dyn ProviderAdapter>,
    );
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
    models.insert(ModelRole::Verify, test_model_cfg("mock-verify"));
    let config = AthenaConfig::default();
    assert!(!config.verifiers.use_verify_llm_triage);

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
                        "error TS2322: Type 'string' is not assignable to type 'number'.".into(),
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
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run(
            backend,
            UserInput::text_only("Fix app.ts"),
            None,
            Arc::new(NullEventSink),
            None,
            CancellationToken::new(),
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);
    assert_eq!(
        verify_llm.seen_requests.lock().expect("lock").len(),
        0,
        "verify LLM must NOT run when use_verify_llm_triage is false"
    );
    // Active coder's repair call still has the earlier read_file ToolResult in history.
    let coder_reqs = coder.seen_requests.lock().expect("lock");
    let repair_req = &coder_reqs[2];
    assert!(
        repair_req
            .messages
            .iter()
            .any(|m| m.text_concat().contains("TS2322"))
    );
    assert!(repair_req.messages.iter().any(|m| {
        m.content.iter().any(|p| match p {
            ContentPart::ToolResult { name, content, .. } => {
                name == "read_file" && content.contains("'bad'")
            }
            _ => false,
        })
    }));
}

#[tokio::test]
async fn incremental_sqlite_persistence_survives_mid_turn_error_and_write_file_blocks_blind_overwrite()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("existing.ts"), "export const a = 1;\n").expect("write");

    let store = SessionStore::open_in_workspace(dir.path()).expect("store");
    let coder = Arc::new(ScriptedProvider::with_results(vec![
        Ok(tool_turn(
            "e1",
            "edit_file",
            json!({ "path": "existing.ts", "old_str": "1", "new_str": "2" }),
        )),
        Err(ProviderError::Api {
            status: 404,
            message: "model_not_found".into(),
        }),
    ]));

    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(ModelRole::Coder, coder);
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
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

    let mut history = Vec::new();
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let err = engine
        .run_with_history(
            backend,
            UserInput::text_only("Update existing.ts"),
            Some("sess-err".into()),
            Some(&mut history),
            Arc::new(NullEventSink),
            Some(&store),
            CancellationToken::new(),
        )
        .await;
    assert!(err.is_err());

    let persisted = store.get_session_messages("sess-err").expect("messages");
    assert!(
        persisted
            .iter()
            .any(|m| m.text_concat().contains("Updated existing.ts")
                || m.content.iter().any(|p| matches!(p, ContentPart::ToolResult { content, .. } if content.contains("Updated existing.ts")))),
        "completed edit must be persisted in SQLite despite later 404 error"
    );
    assert_eq!(
        history.len(),
        2,
        "partial turn history must still be pushed"
    );

    // Stale-overwrite guard on write_file.
    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);
    let blocked = WriteFileTool
        .execute(
            &ctx,
            json!({ "path": "existing.ts", "content": "stale overwrite\n" }),
        )
        .await
        .expect("write");
    assert!(blocked.is_error);
    assert!(blocked.content.contains("Refusing blind overwrite"));

    // After reading the file, write_file is allowed.
    let _ = ReadFileTool
        .execute(&ctx, json!({ "path": "existing.ts" }))
        .await
        .expect("read");
    let allowed = WriteFileTool
        .execute(
            &ctx,
            json!({ "path": "existing.ts", "content": "fresh content\n" }),
        )
        .await
        .expect("write after read");
    assert!(!allowed.is_error);
}

#[tokio::test]
async fn vendor_dirs_ignored_without_gitignore() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("node_modules/pkg")).expect("mkdir nm");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(
        dir.path().join("node_modules/pkg/index.ts"),
        "export function secretNeedle() { return 1; }\n",
    )
    .expect("write nm");
    fs::write(
        dir.path().join("src/app.ts"),
        "export function realApp() { return 2; }\n",
    )
    .expect("write src");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let search = SearchTool
        .execute(&ctx, json!({ "pattern": "secretNeedle|realApp" }))
        .await
        .expect("search");
    assert!(!search.content.contains("node_modules"));
    assert!(search.content.contains("realApp"));

    let listing = ListDirTool
        .execute(&ctx, json!({ "path": "." }))
        .await
        .expect("list");
    assert!(!listing.content.contains("node_modules"));
    assert!(listing.content.contains("src/"));

    let map = build_repo_map(dir.path(), 4_000);
    assert!(!map.contains("node_modules"));
    assert!(map.contains("realApp"));
}

#[tokio::test]
async fn read_file_budget_edit_aliases_and_relative_diff_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    let mut big_ts = String::new();
    for i in 1..=150 {
        big_ts.push_str(&format!("export const line_{i:03} = \"value_{i:03}\";\n"));
    }
    assert!(big_ts.len() > 4_000 && big_ts.len() < 16_000);
    fs::write(dir.path().join("src/app.ts"), &big_ts).expect("write");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);
    let read = ReadFileTool
        .execute(&ctx, json!({ "path": "src/app.ts" }))
        .await
        .expect("read");
    assert!(!read.is_error);
    assert!(read.content.contains("line_150"));

    // Verify BlobStore with 16_000 read budget does NOT compress this ~5.5k char read_file output.
    let blob_store = BlobStore::for_session(dir.path(), "s-read");
    let (inline, hidden, handle) = blob_store
        .compress_output("read_file", &read.content, true, 16_000)
        .expect("compress");
    assert!(handle.is_none());
    assert_eq!(hidden, 0);
    assert!(inline.contains("line_150"));

    // edit_file accepts old_string / new_string / file_path aliases and emits relative diff paths.
    let abs_app = dir.path().join("src/app.ts").display().to_string();
    let edited = EditFileTool
        .execute(
            &ctx,
            json!({
                "file_path": abs_app,
                "old_string": "value_150",
                "new_string": "updated_150"
            }),
        )
        .await
        .expect("edit");
    assert!(!edited.is_error);
    assert_eq!(edited.diffs[0].path, "src/app.ts");
    assert!(edited.diffs[0].unified_diff.contains("--- a/src/app.ts"));
    assert!(!edited.diffs[0].unified_diff.contains("a//"));
}

#[test]
fn smart_tier0_bash_classifier_and_compound_allowlist_guard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    // Tier-0 auto-allowed commands
    for cmd in [
        "ls -la",
        "head -40 src/app.ts",
        &format!("cd {} && ls -la", root.display()),
        &format!("cd {} && npx tsc --noEmit", root.display()),
        "git status",
        "wc -l src/app.ts",
    ] {
        let res = classify_bash_command(cmd, root);
        assert_eq!(res.tier, RiskTier::Tier0, "expected Tier0 for `{cmd}`");
    }

    // Sensitive file access via bash -> NEVER Tier 0
    for cmd in ["cat .env", "head -5 .env", "cat ~/.ssh/id_rsa"] {
        let res = classify_bash_command(cmd, root);
        assert_eq!(res.tier, RiskTier::Tier2, "expected Tier2 for `{cmd}`");
        assert!(
            res.session_pattern.is_none(),
            "no allowlist pattern for `{cmd}`"
        );
    }

    // Compound / redirection / substitution -> Tier 2 with NO session_pattern
    for cmd in [
        "ls -la && rm -rf tmp",
        &format!("cd {} && curl https://evil.test", root.display()),
        "sleep 2 && curl http://example.test",
        "ls > out.txt",
        "echo $(whoami)",
    ] {
        let req = classify_tool_risk("bash", &json!({ "command": cmd }), root);
        assert_eq!(req.tier, RiskTier::Tier2, "expected Tier2 for `{cmd}`");
        assert!(
            req.session_pattern.is_none(),
            "must NOT offer session allowlist for `{cmd}` (got {:?})",
            req.session_pattern
        );
    }
}

#[tokio::test]
async fn mid_turn_soft_steer_and_hard_interrupt_preserve_valid_tool_pairing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let coder = Arc::new(DelayedToolProvider::new(vec![
        tool_turn("s1", "bash", json!({ "command": "sleep 2" })),
        text_turn("Redirected as requested."),
    ]));
    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        Arc::clone(&coder) as Arc<dyn ProviderAdapter>,
    );
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
    let config = AthenaConfig::default();

    struct ApproveAll;
    #[async_trait]
    impl InteractionHandler for ApproveAll {
        async fn confirm_action(
            &self,
            _r: PermissionRequest,
        ) -> Result<PermissionDecision, CoreError> {
            Ok(PermissionDecision::AllowOnce)
        }
        async fn confirm_skill_install(
            &self,
            _c: SkillTrustCard,
        ) -> Result<PermissionDecision, CoreError> {
            Ok(PermissionDecision::Deny)
        }
        async fn ask_user(&self, _q: UserQuestion) -> Result<UserAnswer, CoreError> {
            Ok(UserAnswer {
                selected_index: None,
                text: String::new(),
            })
        }
        async fn review_plan(&self, _m: &str, _p: &Path) -> Result<PlanDecision, CoreError> {
            Ok(PlanDecision::Approve)
        }
    }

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
        interaction: Arc::new(ApproveAll),
        plan_mode: false,
        files_seen: Arc::new(Mutex::new(HashMap::new())),
        last_verifier_errors: Arc::new(Mutex::new(None)),
        hook_runner: Default::default(),
    };

    let (handle, control) = TurnControl::pair(CancellationToken::new());
    let h_clone = handle.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        h_clone.steer_hard("switch to pure Rust");
    });

    let sink = Arc::new(CollectingEventSink::new());
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run_with_control(
            backend,
            UserInput::text_only("Run slow command"),
            None,
            None,
            sink.clone(),
            None,
            control,
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);

    let events = sink.events().await;
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::UserSteered { message } if message == "switch to pure Rust")
    ));

    // Second request must contain BOTH synthetic ToolResult for `s1` AND the steering message.
    let reqs = coder.seen_requests.lock().expect("lock");
    assert!(reqs.len() >= 2);
    let second = &reqs[1];
    assert!(second.messages.iter().any(|m| {
        m.content.iter().any(|p| {
            matches!(p, ContentPart::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "s1")
        })
    }));
    assert!(
        second
            .messages
            .iter()
            .any(|m| m.text_concat().contains("switch to pure Rust"))
    );
}

#[tokio::test]
async fn btw_side_question_sees_context_and_leaves_history_and_sqlite_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SessionStore::open_in_workspace(dir.path()).expect("store");
    store
        .create_session(
            "s-btw",
            &dir.path().display().to_string(),
            athena_types::BackendKind::Local,
            "build api",
            None,
        )
        .expect("create");
    let mut history = vec![
        Message::user_text("Put apiKeyAuth middleware under /api"),
        Message::assistant_text("Done, reverse proxy forwards /api/*."),
    ];
    for m in &history {
        store.append_message("s-btw", "chat", m).expect("append");
    }

    let coder = Arc::new(ScriptedProvider::new(vec![text_turn(
        "Because the reverse proxy routes /api/*.",
    )]));
    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        Arc::clone(&coder) as Arc<dyn ProviderAdapter>,
    );
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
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

    let sink = Arc::new(CollectingEventSink::new());
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run_btw(
            backend,
            "s-btw",
            "why did we put apiKeyAuth under /api?",
            &history,
            sink.clone(),
            CancellationToken::new(),
        )
        .await
        .expect("btw");
    assert!(res.answer.contains("reverse proxy"));

    {
        let guard = coder.seen_requests.lock().expect("lock");
        let req = &guard[0];
        assert!(req.tools.is_empty());
        assert!(
            req.messages
                .iter()
                .any(|m| m.text_concat().contains("reverse proxy forwards /api/*"))
        );
    }

    let events = sink.events().await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::BtwAnswered { .. }))
    );

    // Main history & SQLite transcript must remain 100% untouched.
    assert_eq!(history.len(), 2);
    assert_eq!(store.get_session_messages("s-btw").expect("msgs").len(), 2);
    history.clear();
}

#[tokio::test]
async fn mid_turn_soft_steer_injects_guidance_before_step_two() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("README.md"), "hello\n").expect("write");

    let (handle, control) = TurnControl::pair(CancellationToken::new());
    handle.steer_soft("prefer vitest");

    let coder = Arc::new(ScriptedProvider::new(vec![
        tool_turn("r1", "read_file", json!({ "path": "README.md" })),
        text_turn("Will use vitest."),
    ]));
    let mut providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>> = BTreeMap::new();
    providers.insert(
        ModelRole::Coder,
        Arc::clone(&coder) as Arc<dyn ProviderAdapter>,
    );
    let mut models = BTreeMap::new();
    models.insert(ModelRole::Coder, test_model_cfg("mock-coder"));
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

    let sink = Arc::new(CollectingEventSink::new());
    let backend = Arc::new(LocalBackend::new(dir.path()).expect("backend"));
    let res = engine
        .run_with_control(
            backend,
            UserInput::text_only("Inspect README"),
            None,
            None,
            sink.clone(),
            None,
            control,
        )
        .await
        .expect("run");
    assert_eq!(res.status, RunStatus::Succeeded);

    let events = sink.events().await;
    assert!(
        events.iter().any(
            |e| matches!(e, AgentEvent::UserSteered { message } if message == "prefer vitest")
        )
    );

    let reqs = coder.seen_requests.lock().expect("lock");
    assert!(reqs.len() >= 2);
    assert!(
        reqs[0].messages.iter().any(|m| m
            .text_concat()
            .contains("[Mid-run user guidance]: prefer vitest"))
            && reqs[1].messages.iter().any(|m| m
                .text_concat()
                .contains("[Mid-run user guidance]: prefer vitest"))
    );
}
