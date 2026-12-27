use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use athena_core::{EventSink, ExecutionBackend, InteractionHandler, SessionStore, WorkflowEngine};
use athena_types::{AgentEvent, PermissionDecision, PermissionRequest, RunStatus, UserInput};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::AcpError;
use crate::protocol::{
    ACP_PROTOCOL_VERSION, InboundMessage, InitializeResult, JsonRpcError, JsonRpcNotification,
    JsonRpcRequest, JsonRpcResponse, PeerInfo, PermissionOption, PermissionRequestParams,
    PermissionResponseResult, PromptContentBlock, SessionCancelParams, SessionNewParams,
    SessionNewResult, SessionPromptParams, SessionPromptResult, SessionSetConfigOptionParams,
    SessionSetModeParams, SessionUpdate, SessionUpdateParams,
};

type PendingResponses = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, AcpError>>>>>;
type MockSessionEntry = (PathBuf, Option<String>, HashMap<String, String>);

/// Handle passed into [`AcpBackend::run_prompt`] to stream `session/update` notifications
/// and issue bidirectional `session/request_permission` calls without blocking stdin.
#[derive(Clone)]
pub struct AcpSessionHandle {
    pub session_id: String,
    writer_tx: mpsc::UnboundedSender<String>,
    next_req_id: Arc<AtomicU64>,
    pending_responses: PendingResponses,
}

impl AcpSessionHandle {
    pub fn send_update(&self, update: SessionUpdate) {
        let notif = JsonRpcNotification::new(
            "session/update",
            json!(SessionUpdateParams {
                session_id: self.session_id.clone(),
                update,
            }),
        );
        if let Ok(line) = serde_json::to_string(&notif) {
            let _ = self.writer_tx.send(line);
        }
    }

    pub async fn request_permission(&self, req: &PermissionRequest) -> bool {
        let id = self.next_req_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending_responses.lock().await.insert(id, tx);

        let rpc = JsonRpcRequest::new(
            json!(id),
            "session/request_permission",
            json!(PermissionRequestParams {
                session_id: self.session_id.clone(),
                tool_name: req.tool_name.clone(),
                action_summary: req.action_summary.clone(),
                detail: req.detail.clone(),
                options: vec![
                    PermissionOption {
                        option_id: "allow".to_string(),
                        name: "Allow once".to_string(),
                        kind: "allow_once".to_string(),
                    },
                    PermissionOption {
                        option_id: "deny".to_string(),
                        name: "Deny".to_string(),
                        kind: "reject_once".to_string(),
                    },
                ],
            }),
        );
        let Ok(line) = serde_json::to_string(&rpc) else {
            self.pending_responses.lock().await.remove(&id);
            return false;
        };
        if self.writer_tx.send(line).is_err() {
            self.pending_responses.lock().await.remove(&id);
            return false;
        }
        match rx.await {
            Ok(Ok(val)) => serde_json::from_value::<PermissionResponseResult>(val)
                .map(|r| r.outcome == "selected" && r.option_id.as_deref() != Some("deny"))
                .unwrap_or(false),
            _ => false,
        }
    }
}

/// Pluggable backend serving ACP requests.
#[async_trait]
pub trait AcpBackend: Send + Sync + 'static {
    fn agent_info(&self) -> PeerInfo {
        PeerInfo {
            name: "athena".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    async fn new_session(&self, cwd: PathBuf) -> Result<SessionNewResult, AcpError>;

    async fn set_mode(&self, _session_id: &str, _mode_id: &str) -> Result<(), AcpError> {
        Ok(())
    }

    async fn set_config_option(
        &self,
        _session_id: &str,
        _config_id: &str,
        _value: &str,
    ) -> Result<(), AcpError> {
        Ok(())
    }

    async fn run_prompt(
        &self,
        handle: AcpSessionHandle,
        prompt: String,
        cancel: CancellationToken,
    ) -> Result<SessionPromptResult, AcpError>;
}

/// Bidirectional ACP JSON-RPC 2.0 server.
/// Keeps stdin reading on the main task while `session/prompt` runs in a spawned Tokio task
/// so `session/cancel` notifications and `session/request_permission` responses never deadlock.
pub struct AcpServer;

impl AcpServer {
    pub async fn serve_stdio(backend: Arc<dyn AcpBackend>) -> Result<(), AcpError> {
        Self::serve(tokio::io::stdin(), tokio::io::stdout(), backend).await
    }

    pub async fn serve<R, W>(
        reader: R,
        mut writer: W,
        backend: Arc<dyn AcpBackend>,
    ) -> Result<(), AcpError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<String>();
        let writer_task = tokio::spawn(async move {
            while let Some(line) = writer_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if writer.write_all(b"\n").await.is_err() {
                    break;
                }
                if writer.flush().await.is_err() {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });

        let active_cancels: Arc<Mutex<HashMap<String, CancellationToken>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_responses: PendingResponses = Arc::new(Mutex::new(HashMap::new()));
        let next_req_id = Arc::new(AtomicU64::new(1000));

        let send_resp = |tx: &mpsc::UnboundedSender<String>, resp: JsonRpcResponse| {
            if let Ok(line) = serde_json::to_string(&resp) {
                let _ = tx.send(line);
            }
        };

        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = InboundMessage::parse_line(trimmed) else {
                continue;
            };

            match msg {
                InboundMessage::Response(resp) => {
                    if let Some(id_num) = resp.id.as_u64()
                        && let Some(tx) = pending_responses.lock().await.remove(&id_num)
                    {
                        if let Some(err) = resp.error {
                            let _ = tx.send(Err(AcpError::Rpc {
                                code: err.code,
                                message: err.message,
                            }));
                        } else {
                            let _ = tx.send(Ok(resp.result.unwrap_or(Value::Null)));
                        }
                    }
                }
                InboundMessage::Notification(notif) => {
                    if notif.method == "session/cancel"
                        && let Ok(params) =
                            serde_json::from_value::<SessionCancelParams>(notif.params)
                        && let Some(tok) = active_cancels.lock().await.get(&params.session_id)
                    {
                        tok.cancel();
                    }
                }
                InboundMessage::Request(req) => match req.method.as_str() {
                    "initialize" => {
                        let res = InitializeResult {
                            protocol_version: ACP_PROTOCOL_VERSION,
                            agent_capabilities: json!({
                                "loadSession": false,
                                "promptCapabilities": { "embeddedContext": true }
                            }),
                            agent_info: backend.agent_info(),
                        };
                        send_resp(
                            &writer_tx,
                            JsonRpcResponse::ok(req.id, serde_json::to_value(res)?),
                        );
                    }
                    "session/new" => match serde_json::from_value::<SessionNewParams>(req.params) {
                        Ok(params) => match backend.new_session(PathBuf::from(params.cwd)).await {
                            Ok(res) => send_resp(
                                &writer_tx,
                                JsonRpcResponse::ok(req.id, serde_json::to_value(res)?),
                            ),
                            Err(e) => send_resp(
                                &writer_tx,
                                JsonRpcResponse::err(req.id, JsonRpcError::internal(e.to_string())),
                            ),
                        },
                        Err(e) => send_resp(
                            &writer_tx,
                            JsonRpcResponse::err(
                                req.id,
                                JsonRpcError::invalid_params(e.to_string()),
                            ),
                        ),
                    },
                    "session/set_mode" => {
                        match serde_json::from_value::<SessionSetModeParams>(req.params) {
                            Ok(params) => {
                                match backend.set_mode(&params.session_id, &params.mode_id).await {
                                    Ok(()) => send_resp(
                                        &writer_tx,
                                        JsonRpcResponse::ok(req.id, json!({})),
                                    ),
                                    Err(e) => send_resp(
                                        &writer_tx,
                                        JsonRpcResponse::err(
                                            req.id,
                                            JsonRpcError::internal(e.to_string()),
                                        ),
                                    ),
                                }
                            }
                            Err(e) => send_resp(
                                &writer_tx,
                                JsonRpcResponse::err(
                                    req.id,
                                    JsonRpcError::invalid_params(e.to_string()),
                                ),
                            ),
                        }
                    }
                    "session/set_config_option" => {
                        match serde_json::from_value::<SessionSetConfigOptionParams>(req.params) {
                            Ok(params) => match backend
                                .set_config_option(
                                    &params.session_id,
                                    &params.config_id,
                                    &params.value,
                                )
                                .await
                            {
                                Ok(()) => {
                                    send_resp(&writer_tx, JsonRpcResponse::ok(req.id, json!({})))
                                }
                                Err(e) => send_resp(
                                    &writer_tx,
                                    JsonRpcResponse::err(
                                        req.id,
                                        JsonRpcError::internal(e.to_string()),
                                    ),
                                ),
                            },
                            Err(e) => send_resp(
                                &writer_tx,
                                JsonRpcResponse::err(
                                    req.id,
                                    JsonRpcError::invalid_params(e.to_string()),
                                ),
                            ),
                        }
                    }
                    "session/prompt" => {
                        let params = match serde_json::from_value::<SessionPromptParams>(req.params)
                        {
                            Ok(p) => p,
                            Err(e) => {
                                send_resp(
                                    &writer_tx,
                                    JsonRpcResponse::err(
                                        req.id,
                                        JsonRpcError::invalid_params(e.to_string()),
                                    ),
                                );
                                continue;
                            }
                        };
                        let prompt_text: String = params
                            .prompt
                            .into_iter()
                            .map(|b| match b {
                                PromptContentBlock::Text { text } => text,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        let cancel = CancellationToken::new();
                        active_cancels
                            .lock()
                            .await
                            .insert(params.session_id.clone(), cancel.clone());
                        let handle = AcpSessionHandle {
                            session_id: params.session_id.clone(),
                            writer_tx: writer_tx.clone(),
                            next_req_id: Arc::clone(&next_req_id),
                            pending_responses: Arc::clone(&pending_responses),
                        };
                        let b = Arc::clone(&backend);
                        let wtx = writer_tx.clone();
                        let cancels = Arc::clone(&active_cancels);
                        let req_id = req.id;
                        let sid = params.session_id;
                        tokio::spawn(async move {
                            let resp = match b.run_prompt(handle, prompt_text, cancel).await {
                                Ok(res) => JsonRpcResponse::ok(
                                    req_id,
                                    serde_json::to_value(res).unwrap_or(Value::Null),
                                ),
                                Err(e) => JsonRpcResponse::err(
                                    req_id,
                                    JsonRpcError::internal(e.to_string()),
                                ),
                            };
                            cancels.lock().await.remove(&sid);
                            if let Ok(line) = serde_json::to_string(&resp) {
                                let _ = wtx.send(line);
                            }
                        });
                    }
                    other => {
                        send_resp(
                            &writer_tx,
                            JsonRpcResponse::err(req.id, JsonRpcError::method_not_found(other)),
                        );
                    }
                },
            }
        }

        // Cancel any active background prompts on EOF.
        for (_, tok) in active_cancels.lock().await.drain() {
            tok.cancel();
        }
        drop(writer_tx);
        let _ = writer_task.await;
        Ok(())
    }
}

/// Deterministic mock ACP backend for `athena acp --mock` and loopback integration tests.
/// Supports streaming chunks, `[ASK_PERMISSION]` bidirectional HITL test trigger,
/// and `[SLOW]` cancellation test trigger.
#[derive(Default)]
pub struct MockEchoAcpBackend {
    sessions: Mutex<HashMap<String, MockSessionEntry>>,
}

#[async_trait]
impl AcpBackend for MockEchoAcpBackend {
    fn agent_info(&self) -> PeerInfo {
        PeerInfo {
            name: "athena-mock".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    async fn new_session(&self, cwd: PathBuf) -> Result<SessionNewResult, AcpError> {
        let session_id = format!("acp-{}", &Uuid::new_v4().simple().to_string()[..8]);
        self.sessions.lock().await.insert(
            session_id.clone(),
            (cwd, Some("code".into()), HashMap::new()),
        );
        Ok(SessionNewResult {
            session_id,
            modes: vec!["code".into(), "plan".into()],
            config_options: vec!["model".into(), "thought_level".into()],
        })
    }

    async fn set_mode(&self, session_id: &str, mode_id: &str) -> Result<(), AcpError> {
        if let Some(entry) = self.sessions.lock().await.get_mut(session_id) {
            entry.1 = Some(mode_id.to_string());
        }
        Ok(())
    }

    async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<(), AcpError> {
        if let Some(entry) = self.sessions.lock().await.get_mut(session_id) {
            entry.2.insert(config_id.to_string(), value.to_string());
        }
        Ok(())
    }

    async fn run_prompt(
        &self,
        handle: AcpSessionHandle,
        prompt: String,
        cancel: CancellationToken,
    ) -> Result<SessionPromptResult, AcpError> {
        let (mode, opts) = {
            let guard = self.sessions.lock().await;
            guard
                .get(&handle.session_id)
                .map(|(_, m, o)| (m.clone().unwrap_or_else(|| "code".into()), o.clone()))
                .unwrap_or_else(|| ("code".into(), HashMap::new()))
        };

        handle.send_update(SessionUpdate::AgentThoughtChunk {
            text: format!("mock mode={mode}"),
        });
        handle.send_update(SessionUpdate::ToolCall {
            tool_call_id: "tc-1".into(),
            title: "echo_tool".into(),
            status: "completed".into(),
        });

        if prompt.contains("[SLOW]") {
            tokio::select! {
                _ = cancel.cancelled() => {
                    return Ok(SessionPromptResult {
                        stop_reason: "cancelled".to_string(),
                    });
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
            }
        }

        if prompt.contains("[ASK_PERMISSION]") {
            let allowed = handle
                .request_permission(&PermissionRequest {
                    tool_name: "bash".into(),
                    action_summary: "run mock command".into(),
                    detail: Some("echo hi".into()),
                    tier: athena_types::RiskTier::Tier2,
                    session_pattern: None,
                })
                .await;
            let reply = if allowed {
                "permission:allowed"
            } else {
                "permission:denied"
            };
            handle.send_update(SessionUpdate::AgentMessageChunk {
                text: format!("{reply} | echo: {prompt}"),
            });
            return Ok(SessionPromptResult {
                stop_reason: "end_turn".to_string(),
            });
        }

        let model_tag = opts
            .get("model")
            .map(|m| format!(" model={m}"))
            .unwrap_or_default();
        handle.send_update(SessionUpdate::AgentMessageChunk {
            text: format!("echo[{mode}{model_tag}]: {prompt}"),
        });
        Ok(SessionPromptResult {
            stop_reason: "end_turn".to_string(),
        })
    }
}

struct AcpEventSink {
    handle: AcpSessionHandle,
}

#[async_trait]
impl EventSink for AcpEventSink {
    async fn emit(&self, event: AgentEvent) {
        match event {
            AgentEvent::TokenDelta {
                text, is_thinking, ..
            } => {
                if is_thinking {
                    self.handle
                        .send_update(SessionUpdate::AgentThoughtChunk { text });
                } else {
                    self.handle
                        .send_update(SessionUpdate::AgentMessageChunk { text });
                }
            }
            AgentEvent::ToolBatchStarted { calls, .. } => {
                for call in calls {
                    self.handle.send_update(SessionUpdate::ToolCall {
                        tool_call_id: call.call_id,
                        title: format!("{} {}", call.name, call.args_preview),
                        status: "in_progress".to_string(),
                    });
                }
            }
            AgentEvent::ToolCompleted {
                call_id, name, ok, ..
            } => {
                self.handle.send_update(SessionUpdate::ToolCallUpdate {
                    tool_call_id: call_id,
                    status: if ok { "completed" } else { "failed" }.to_string(),
                    title: Some(name),
                });
            }
            _ => {}
        }
    }
}

struct AcpInteractionBridge {
    handle: AcpSessionHandle,
}

#[async_trait]
impl InteractionHandler for AcpInteractionBridge {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, athena_core::CoreError> {
        if self.handle.request_permission(&req).await {
            Ok(PermissionDecision::AllowOnce)
        } else {
            Ok(PermissionDecision::Deny)
        }
    }

    async fn confirm_skill_install(
        &self,
        card: athena_types::SkillTrustCard,
    ) -> Result<PermissionDecision, athena_core::CoreError> {
        let req = PermissionRequest {
            tool_name: "install_skill".to_string(),
            action_summary: format!("Install skill `{}` from {}", card.id, card.source_repo),
            detail: Some(format!("Risk: {:?}", card.risk_level)),
            tier: athena_types::RiskTier::Tier2,
            session_pattern: None,
        };
        self.confirm_action(req).await
    }

    async fn ask_user(
        &self,
        _q: athena_types::UserQuestion,
    ) -> Result<athena_types::UserAnswer, athena_core::CoreError> {
        Ok(athena_types::UserAnswer {
            text: String::new(),
            selected_index: None,
        })
    }

    async fn review_plan(
        &self,
        _plan_md: &str,
        _plan_path: &std::path::Path,
    ) -> Result<athena_types::PlanDecision, athena_core::CoreError> {
        Ok(athena_types::PlanDecision::Approve)
    }
}

/// Real `WorkflowEngine`-backed ACP server exposing Athena over JSON-RPC 2.0 stdio.
pub struct EngineAcpBackend {
    engine: Arc<WorkflowEngine>,
    backend: Arc<dyn ExecutionBackend>,
    store: Option<Arc<SessionStore>>,
}

impl EngineAcpBackend {
    pub fn new(
        engine: Arc<WorkflowEngine>,
        backend: Arc<dyn ExecutionBackend>,
        store: Option<Arc<SessionStore>>,
    ) -> Self {
        Self {
            engine,
            backend,
            store,
        }
    }
}

#[async_trait]
impl AcpBackend for EngineAcpBackend {
    async fn new_session(&self, _cwd: PathBuf) -> Result<SessionNewResult, AcpError> {
        let session_id = format!("acp-{}", &Uuid::new_v4().simple().to_string()[..8]);
        Ok(SessionNewResult {
            session_id,
            modes: vec!["code".into(), "plan".into()],
            config_options: vec!["model".into()],
        })
    }

    async fn run_prompt(
        &self,
        handle: AcpSessionHandle,
        prompt: String,
        cancel: CancellationToken,
    ) -> Result<SessionPromptResult, AcpError> {
        let sink = Arc::new(AcpEventSink {
            handle: handle.clone(),
        });
        let interaction = Arc::new(AcpInteractionBridge {
            handle: handle.clone(),
        });
        let engine = WorkflowEngine {
            config: self.engine.config.clone(),
            providers: self.engine.providers.clone(),
            fallback_providers: self.engine.fallback_providers.clone(),
            models: self.engine.models.clone(),
            pricing: self.engine.pricing.clone(),
            tools: Arc::clone(&self.engine.tools),
            context_strategy: Arc::clone(&self.engine.context_strategy),
            verifier: Arc::clone(&self.engine.verifier),
            repo_map: self.engine.repo_map.clone(),
            skill_registry: Arc::clone(&self.engine.skill_registry),
            interaction,
            plan_mode: self.engine.plan_mode,
            files_seen: Arc::clone(&self.engine.files_seen),
            last_verifier_errors: Arc::clone(&self.engine.last_verifier_errors),
            hook_runner: Arc::clone(&self.engine.hook_runner),
        };
        let res = engine
            .run(
                Arc::clone(&self.backend),
                UserInput::text_only(prompt),
                Some(handle.session_id.clone()),
                sink,
                self.store.as_deref(),
                cancel,
            )
            .await
            .map_err(|e| AcpError::Backend(e.to_string()))?;

        let stop_reason = match res.status {
            RunStatus::Cancelled => "cancelled",
            RunStatus::LimitReached | RunStatus::BudgetExceeded | RunStatus::MaxCyclesExceeded => {
                "max_tokens"
            }
            RunStatus::Succeeded | RunStatus::Failed => "end_turn",
        };
        Ok(SessionPromptResult {
            stop_reason: stop_reason.to_string(),
        })
    }
}
