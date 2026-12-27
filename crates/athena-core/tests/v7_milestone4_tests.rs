use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use athena_core::{
    CollectingEventSink, CoreError, DefaultContextStrategy, ExecutionBackend, SwarmContext,
    SwarmOrchestrator, VerifierHook, VerifierResult, validate_disjoint_ownership,
};
use athena_providers::{
    ChatRequest, PricingTable, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream,
    StopReason,
};
use athena_sandbox::SandboxManager;
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, ContextConfig, ModelConfig, ModelRole, ProviderKind, ReviewVerdict, SandboxConfig,
    SubagentSpec, SwarmConfig, TokenUsage,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn init_repo(dir: &Path) {
    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(dir)
            .status()
            .expect("init")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.email", "t@example.com"])
            .current_dir(dir)
            .status()
            .expect("email")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir)
            .status()
            .expect("name")
            .success()
    );
    fs::create_dir_all(dir.join("src")).expect("mkdir src");
    fs::write(dir.join("src/a.txt"), "a0\n").expect("write a");
    fs::write(dir.join("src/b.txt"), "b0\n").expect("write b");
    assert!(
        Command::new("git")
            .args(["add", "."])
            .current_dir(dir)
            .status()
            .expect("add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(dir)
            .status()
            .expect("commit")
            .success()
    );
}

fn mock_model(name: &str) -> ModelConfig {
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

fn tool_events(id: &str, name: &str, args: serde_json::Value, cost: f64) -> Vec<ProviderEvent> {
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
            cost_usd: cost,
            ..Default::default()
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn text_events(text: &str, cost: f64) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextDelta(text.into()),
        ProviderEvent::Usage(TokenUsage {
            input: 40,
            output: 15,
            cost_usd: cost,
            ..Default::default()
        }),
        ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

struct CountingNoopProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl ProviderAdapter for CountingNoopProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        _req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(futures_util::stream::iter(
            text_events("ok", 0.0).into_iter().map(Ok),
        )))
    }
}

struct DisjointMapProvider {
    calls_by_worker: Mutex<BTreeMap<String, usize>>,
    saw_scope_block: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl ProviderAdapter for DisjointMapProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let mut all_text = String::new();
        for m in &req.messages {
            for p in &m.content {
                match p {
                    athena_types::ContentPart::Text { text } => {
                        all_text.push_str(text);
                        all_text.push('\n');
                    }
                    athena_types::ContentPart::ToolResult { content, .. }
                        if content.contains("Write scope violation") =>
                    {
                        self.saw_scope_block.store(true, Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
        }
        let is_w1 = all_text.contains("Swarm Worker `w1`");
        let wid = if is_w1 { "w1" } else { "w2" };
        let step = {
            let mut map = self.calls_by_worker.lock().expect("lock");
            let e = map.entry(wid.to_string()).or_insert(0);
            let cur = *e;
            *e += 1;
            cur
        };

        let events = if is_w1 {
            match step {
                0 => tool_events(
                    "c1",
                    "write_file",
                    json!({ "path": "src/b.txt", "content": "ILLEGAL\n" }),
                    0.001,
                ),
                1 => tool_events(
                    "c2",
                    "edit_file",
                    json!({ "path": "src/a.txt", "old_str": "a0", "new_str": "a1" }),
                    0.001,
                ),
                _ => text_events("Updated src/a.txt.", 0.001),
            }
        } else {
            match step {
                0 => tool_events(
                    "c3",
                    "edit_file",
                    json!({ "path": "src/b.txt", "old_str": "b0", "new_str": "b1" }),
                    0.001,
                ),
                _ => text_events("Updated src/b.txt.", 0.001),
            }
        };

        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }
}

struct RaceProvider {
    loser_cancelled: Arc<std::sync::atomic::AtomicBool>,
    steps: Mutex<BTreeMap<String, usize>>,
}

#[async_trait]
impl ProviderAdapter for RaceProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let mut sys = String::new();
        for m in &req.messages {
            for p in &m.content {
                if let athena_types::ContentPart::Text { text } = p {
                    sys.push_str(text);
                }
            }
        }
        let is_fast = sys.contains("FAST_WIN");
        let wid = if is_fast { "r1" } else { "r2" };
        if !is_fast {
            // Wait until the winning worker cancels us!
            tokio::select! {
                _ = cancel.cancelled() => {
                    self.loser_cancelled.store(true, Ordering::SeqCst);
                    return Err(ProviderError::Cancelled);
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {
                    return Ok(Box::pin(futures_util::stream::iter(
                        text_events("slow timeout", 0.001).into_iter().map(Ok),
                    )));
                }
            }
        }
        let step = {
            let mut m = self.steps.lock().expect("lock");
            let e = m.entry(wid.to_string()).or_insert(0);
            let cur = *e;
            *e += 1;
            cur
        };
        let events = match step {
            0 => tool_events(
                "rw1",
                "edit_file",
                json!({ "path": "src/a.txt", "old_str": "a0", "new_str": "fast-winner" }),
                0.001,
            ),
            _ => text_events("Fast strategy done.", 0.001),
        };
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }
}

struct ExpensiveProvider;

#[async_trait]
impl ProviderAdapter for ExpensiveProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        _req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        Ok(Box::pin(futures_util::stream::iter(
            text_events("Expensive response.", 0.06).into_iter().map(Ok),
        )))
    }
}

struct CriticProvider {
    seen_prompt: Mutex<String>,
}

#[async_trait]
impl ProviderAdapter for CriticProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompat
    }

    async fn stream_chat(
        &self,
        req: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        let mut combined = String::new();
        for m in &req.messages {
            for p in &m.content {
                if let athena_types::ContentPart::Text { text } = p {
                    combined.push_str(text);
                    combined.push('\n');
                }
            }
        }
        *self.seen_prompt.lock().expect("lock") = combined;
        let json_reply = r#"{"verdict":"actionable_issues","summary":"Missing validation","findings":[{"severity":"high","file":"src/a.txt","detail":"Unchecked input"}]}"#;
        Ok(Box::pin(futures_util::stream::iter(
            text_events(json_reply, 0.001).into_iter().map(Ok),
        )))
    }
}

struct FileCheckVerifier {
    expected_path: String,
    expected_content: String,
}

#[async_trait]
impl VerifierHook for FileCheckVerifier {
    async fn run(&self, backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        let got = fs::read_to_string(backend.root().join(&self.expected_path)).unwrap_or_default();
        let passed = got == self.expected_content;
        Ok(vec![VerifierResult {
            command: "check-file".into(),
            passed,
            error_signature: if passed {
                None
            } else {
                Some("mismatch".into())
            },
            raw_output: got.clone(),
            minified_output: got,
        }])
    }
}

struct AlwaysPassVerifier;

#[async_trait]
impl VerifierHook for AlwaysPassVerifier {
    async fn run(&self, _backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        Ok(vec![VerifierResult {
            command: "mock-ok".into(),
            passed: true,
            error_signature: None,
            raw_output: "ok".into(),
            minified_output: "ok".into(),
        }])
    }
}

fn make_ctx(
    ws: &Path,
    provider: Arc<dyn ProviderAdapter>,
    verifier: Arc<dyn VerifierHook>,
    swarm_cfg: SwarmConfig,
    sink: Arc<CollectingEventSink>,
) -> Arc<SwarmContext> {
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    providers.insert(ModelRole::Coder, provider);
    models.insert(ModelRole::Coder, mock_model("mock-coder"));
    Arc::new(SwarmContext::new(
        swarm_cfg,
        ws.to_path_buf(),
        providers,
        BTreeMap::new(),
        models,
        PricingTable::default(),
        "anthropic/claude-sonnet-4-6".into(),
        Arc::new(ToolRegistry::with_defaults()),
        Arc::new(DefaultContextStrategy::from_config(
            &ContextConfig::default(),
        )),
        verifier,
        SandboxConfig::default(),
        true,
        true,
        4_000,
        16_000,
        20_000,
        sink,
    ))
}

#[tokio::test]
async fn overlapping_owned_paths_rejected_before_spawn() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let provider = Arc::new(CountingNoopProvider {
        calls: AtomicUsize::new(0),
    });
    let sink = Arc::new(CollectingEventSink::default());
    let ctx = make_ctx(
        dir.path(),
        provider.clone(),
        Arc::new(AlwaysPassVerifier),
        SwarmConfig::default(),
        sink,
    );

    let tasks = vec![
        SubagentSpec {
            id: "w1".into(),
            role: ModelRole::Coder,
            goal: "edit dir".into(),
            owned_paths: vec![PathBuf::from("src")],
            allowed_tools: vec![],
            isolated_sandbox: true,
            max_steps: 5,
            max_cost_usd: 0.5,
        },
        SubagentSpec {
            id: "w2".into(),
            role: ModelRole::Coder,
            goal: "edit child".into(),
            owned_paths: vec![PathBuf::from("src/a.txt")],
            allowed_tools: vec![],
            isolated_sandbox: true,
            max_steps: 5,
            max_cost_usd: 0.5,
        },
    ];
    assert!(validate_disjoint_ownership(&tasks).is_err());
    let err = SwarmOrchestrator::swarm_map(&ctx, tasks, CancellationToken::new())
        .await
        .expect_err("must reject overlapping paths");
    assert!(err.to_string().contains("overlapping owned_paths"));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(SandboxManager::new(dir.path()).list().is_empty());
}

#[tokio::test]
async fn swarm_map_disjoint_workers_enforce_scope_merge_and_pass_verifier() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let saw_scope_block = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let provider = Arc::new(DisjointMapProvider {
        calls_by_worker: Mutex::new(BTreeMap::new()),
        saw_scope_block: Arc::clone(&saw_scope_block),
    });
    let sink = Arc::new(CollectingEventSink::default());
    let ctx = make_ctx(
        dir.path(),
        provider,
        Arc::new(AlwaysPassVerifier),
        SwarmConfig::default(),
        sink.clone(),
    );

    let tasks = vec![
        SubagentSpec {
            id: "w1".into(),
            role: ModelRole::Coder,
            goal: "Update src/a.txt".into(),
            owned_paths: vec![PathBuf::from("src/a.txt")],
            allowed_tools: vec![],
            isolated_sandbox: true,
            max_steps: 6,
            max_cost_usd: 0.5,
        },
        SubagentSpec {
            id: "w2".into(),
            role: ModelRole::Coder,
            goal: "Update src/b.txt".into(),
            owned_paths: vec![PathBuf::from("src/b.txt")],
            allowed_tools: vec![],
            isolated_sandbox: true,
            max_steps: 6,
            max_cost_usd: 0.5,
        },
    ];

    let res = SwarmOrchestrator::swarm_map(&ctx, tasks, CancellationToken::new())
        .await
        .expect("swarm_map");
    assert!(res.verifier_passed, "summary={}", res.summary);
    assert!(res.conflicts.is_empty());
    assert!(
        saw_scope_block.load(Ordering::SeqCst),
        "ScopedWriteTool must block worker write outside owned_paths"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src/a.txt")).expect("a"),
        "a1\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src/b.txt")).expect("b"),
        "b1\n"
    );
    assert!(SandboxManager::new(dir.path()).list().is_empty());

    let events = sink.events().await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::SwarmStarted { topology, .. } if topology == "map"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::SwarmWorkerUpdated { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::SwarmMerged { passed: true, .. }))
    );
}

#[tokio::test]
async fn swarm_race_cancels_loser_immediately_on_first_pass() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let loser_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let provider = Arc::new(RaceProvider {
        loser_cancelled: Arc::clone(&loser_cancelled),
        steps: Mutex::new(BTreeMap::new()),
    });
    let sink = Arc::new(CollectingEventSink::default());
    let ctx = make_ctx(
        dir.path(),
        provider,
        Arc::new(FileCheckVerifier {
            expected_path: "src/a.txt".into(),
            expected_content: "fast-winner\n".into(),
        }),
        SwarmConfig::default(),
        sink,
    );

    let res = SwarmOrchestrator::swarm_race(
        &ctx,
        "Fix src/a.txt".into(),
        vec!["FAST_WIN approach".into(), "SLOW approach".into()],
        Some(4),
        CancellationToken::new(),
    )
    .await
    .expect("swarm_race");

    assert_eq!(res.winner_id.as_deref(), Some("r1"));
    assert!(
        loser_cancelled.load(Ordering::SeqCst),
        "loser must be cancelled promptly"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src/a.txt")).expect("a"),
        "fast-winner\n"
    );
    assert!(SandboxManager::new(dir.path()).list().is_empty());
}

#[tokio::test]
async fn shared_max_swarm_cost_usd_halts_swarm_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let sink = Arc::new(CollectingEventSink::default());
    let cfg = SwarmConfig {
        enabled: true,
        max_concurrency: 2,
        max_swarm_cost_usd: 0.05,
        default_worker_steps: 5,
    };
    let ctx = make_ctx(
        dir.path(),
        Arc::new(ExpensiveProvider),
        Arc::new(AlwaysPassVerifier),
        cfg,
        sink,
    );

    let tasks = vec![
        SubagentSpec {
            id: "w1".into(),
            role: ModelRole::Coder,
            goal: "costly 1".into(),
            owned_paths: vec![PathBuf::from("src/a.txt")],
            allowed_tools: vec![],
            isolated_sandbox: true,
            max_steps: 5,
            max_cost_usd: 1.0,
        },
        SubagentSpec {
            id: "w2".into(),
            role: ModelRole::Coder,
            goal: "costly 2".into(),
            owned_paths: vec![PathBuf::from("src/b.txt")],
            allowed_tools: vec![],
            isolated_sandbox: true,
            max_steps: 5,
            max_cost_usd: 1.0,
        },
    ];
    let res = SwarmOrchestrator::swarm_map(&ctx, tasks, CancellationToken::new())
        .await
        .expect("swarm_map");
    assert!(!res.verifier_passed);
    assert!(
        res.summary.contains("budget exceeded"),
        "summary={}",
        res.summary
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src/a.txt")).expect("a"),
        "a0\n"
    );
    assert!(SandboxManager::new(dir.path()).list().is_empty());
}

#[tokio::test]
async fn review_diff_runs_fresh_adversarial_critic_and_parses_report() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let critic = Arc::new(CriticProvider {
        seen_prompt: Mutex::new(String::new()),
    });
    let sink = Arc::new(CollectingEventSink::default());
    let ctx = make_ctx(
        dir.path(),
        critic.clone(),
        Arc::new(AlwaysPassVerifier),
        SwarmConfig::default(),
        sink,
    );

    let (report, _usage) = SwarmOrchestrator::review_diff(
        &ctx,
        "Validate input cleanly".into(),
        Some("@@ -1 +1 @@\n-old\n+new\n".into()),
        Some("all tests passed".into()),
        CancellationToken::new(),
    )
    .await
    .expect("review_diff");

    assert_eq!(report.verdict, ReviewVerdict::ActionableIssues);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].file.as_deref(), Some("src/a.txt"));

    let seen = critic.seen_prompt.lock().expect("lock").clone();
    assert!(seen.contains("Validate input cleanly"));
    assert!(seen.contains("+new"));
    assert!(seen.contains("all tests passed"));
}
