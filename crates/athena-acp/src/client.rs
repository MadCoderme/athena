use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use athena_core::{AutoPolicyHandler, InteractionHandler};
use athena_tools::{ToolContext, ToolError, ToolOutput, ToolPlugin};
use athena_types::{AcpSubagentConfig, PermissionDecision, PermissionRequest, RiskTier};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::AcpError;
use crate::protocol::{
    ACP_PROTOCOL_VERSION, InboundMessage, InitializeParams, InitializeResult, JsonRpcNotification,
    JsonRpcRequest, JsonRpcResponse, PeerInfo, PermissionRequestParams, PermissionResponseResult,
    PromptContentBlock, SessionCancelParams, SessionNewParams, SessionNewResult,
    SessionPromptParams, SessionPromptResult, SessionSetConfigOptionParams, SessionSetModeParams,
    SessionUpdate, SessionUpdateParams,
};

struct PendingPermission {
    rpc_id: Value,
    params: PermissionRequestParams,
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, AcpError>>>>>;

/// Bidirectional ACP JSON-RPC 2.0 client over stdio (or any `AsyncRead + AsyncWrite` pair).
pub struct AcpClient {
    next_id: AtomicU64,
    writer_tx: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    update_tx: Arc<Mutex<Option<mpsc::UnboundedSender<SessionUpdate>>>>,
    perm_rx: Mutex<mpsc::UnboundedReceiver<PendingPermission>>,
    child: Option<Mutex<Child>>,
}

impl AcpClient {
    /// Spawns a configured ACP subagent subprocess with `kill_on_drop(true)`.
    pub async fn spawn(config: &AcpSubagentConfig, cwd: &Path) -> Result<Self, AcpError> {
        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| AcpError::Spawn(format!("failed to spawn `{}`: {e}", config.command)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Spawn("missing child stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Spawn("missing child stdout pipe".into()))?;

        let mut client = Self::from_streams(stdout, stdin);
        client.child = Some(Mutex::new(child));
        Ok(client)
    }

    /// Connects an `AcpClient` over arbitrary async streams (ideal for `tokio::io::duplex` tests).
    pub fn from_streams<R, W>(reader: R, mut writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<String>();
        let (perm_tx, perm_rx) = mpsc::unbounded_channel::<PendingPermission>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let update_tx: Arc<Mutex<Option<mpsc::UnboundedSender<SessionUpdate>>>> =
            Arc::new(Mutex::new(None));

        // Writer task
        tokio::spawn(async move {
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

        // Reader task
        let pending_reader = Arc::clone(&pending);
        let update_reader = Arc::clone(&update_tx);
        tokio::spawn(async move {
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
                            && let Some(tx) = pending_reader.lock().await.remove(&id_num)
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
                        if notif.method == "session/update"
                            && let Ok(parsed) =
                                serde_json::from_value::<SessionUpdateParams>(notif.params)
                            && let Some(tx) = update_reader.lock().await.as_ref()
                        {
                            let _ = tx.send(parsed.update);
                        }
                    }
                    InboundMessage::Request(req) => {
                        if req.method == "session/request_permission"
                            && let Ok(params) =
                                serde_json::from_value::<PermissionRequestParams>(req.params)
                        {
                            let _ = perm_tx.send(PendingPermission {
                                rpc_id: req.id,
                                params,
                            });
                        }
                    }
                }
            }

            // Fail any in-flight RPCs on EOF.
            let mut map = pending_reader.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(AcpError::Closed));
            }
        });

        Self {
            next_id: AtomicU64::new(1),
            writer_tx,
            pending,
            update_tx,
            perm_rx: Mutex::new(perm_rx),
            child: None,
        }
    }

    async fn call_raw(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let req = JsonRpcRequest::new(json!(id), method, params);
        let line = serde_json::to_string(&req)?;
        if self.writer_tx.send(line).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(AcpError::Closed);
        }
        rx.await.map_err(|_| AcpError::Closed)?
    }

    fn notify_raw(&self, method: &str, params: Value) -> Result<(), AcpError> {
        let notif = JsonRpcNotification::new(method, params);
        let line = serde_json::to_string(&notif)?;
        self.writer_tx.send(line).map_err(|_| AcpError::Closed)
    }

    fn respond_raw(&self, id: Value, result: Value) -> Result<(), AcpError> {
        let resp = JsonRpcResponse::ok(id, result);
        let line = serde_json::to_string(&resp)?;
        self.writer_tx.send(line).map_err(|_| AcpError::Closed)
    }

    pub async fn initialize(&self) -> Result<InitializeResult, AcpError> {
        let params = InitializeParams {
            protocol_version: ACP_PROTOCOL_VERSION,
            client_capabilities: json!({
                "fs": { "readTextFile": true, "writeTextFile": true },
                "terminal": true
            }),
            client_info: PeerInfo {
                name: "athena".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
        };
        let raw = self
            .call_raw("initialize", serde_json::to_value(params)?)
            .await?;
        Ok(serde_json::from_value(raw)?)
    }

    pub async fn session_new(&self, cwd: &Path) -> Result<SessionNewResult, AcpError> {
        let params = SessionNewParams {
            cwd: cwd.display().to_string(),
            mcp_servers: Vec::new(),
        };
        let raw = self
            .call_raw("session/new", serde_json::to_value(params)?)
            .await?;
        Ok(serde_json::from_value(raw)?)
    }

    pub async fn set_mode(&self, session_id: &str, mode_id: &str) -> Result<(), AcpError> {
        let params = SessionSetModeParams {
            session_id: session_id.to_string(),
            mode_id: mode_id.to_string(),
        };
        self.call_raw("session/set_mode", serde_json::to_value(params)?)
            .await?;
        Ok(())
    }

    pub async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<(), AcpError> {
        let params = SessionSetConfigOptionParams {
            session_id: session_id.to_string(),
            config_id: config_id.to_string(),
            value: value.to_string(),
        };
        self.call_raw("session/set_config_option", serde_json::to_value(params)?)
            .await?;
        Ok(())
    }

    /// Sends a `session/prompt` request, forwarding streaming `session/update` events
    /// to `on_update`, bridging `session/request_permission` through `interaction`,
    /// and emitting `session/cancel` if `cancel` is triggered.
    pub async fn prompt<F>(
        &self,
        session_id: &str,
        text: &str,
        interaction: Arc<dyn InteractionHandler>,
        cancel: CancellationToken,
        mut on_update: F,
    ) -> Result<SessionPromptResult, AcpError>
    where
        F: FnMut(SessionUpdate) + Send,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<SessionUpdate>();
        *self.update_tx.lock().await = Some(tx);

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (resp_tx, mut resp_rx) = oneshot::channel();
        self.pending.lock().await.insert(id, resp_tx);
        let req = JsonRpcRequest::new(
            json!(id),
            "session/prompt",
            serde_json::to_value(SessionPromptParams {
                session_id: session_id.to_string(),
                prompt: vec![PromptContentBlock::Text {
                    text: text.to_string(),
                }],
            })?,
        );
        let line = serde_json::to_string(&req)?;
        if self.writer_tx.send(line).is_err() {
            self.pending.lock().await.remove(&id);
            *self.update_tx.lock().await = None;
            return Err(AcpError::Closed);
        }

        let mut perm_rx = self.perm_rx.lock().await;
        let mut cancel_sent = false;

        let result = loop {
            tokio::select! {
                Some(upd) = rx.recv() => {
                    on_update(upd);
                }
                Some(perm) = perm_rx.recv() => {
                    let decision = interaction
                        .confirm_action(PermissionRequest {
                            tool_name: perm.params.tool_name,
                            action_summary: perm.params.action_summary,
                            detail: perm.params.detail,
                            tier: RiskTier::Tier2,
                            session_pattern: None,
                        })
                        .await;
                    let response = match decision {
                        Ok(PermissionDecision::AllowOnce)
                        | Ok(PermissionDecision::AllowSessionPattern(_)) => PermissionResponseResult {
                            outcome: "selected".to_string(),
                            option_id: Some("allow".to_string()),
                        },
                        _ => PermissionResponseResult {
                            outcome: "cancelled".to_string(),
                            option_id: Some("deny".to_string()),
                        },
                    };
                    if let Ok(val) = serde_json::to_value(response) {
                        let _ = self.respond_raw(perm.rpc_id, val);
                    }
                }
                _ = cancel.cancelled(), if !cancel_sent => {
                    cancel_sent = true;
                    let _ = self.notify_raw(
                        "session/cancel",
                        json!(SessionCancelParams {
                            session_id: session_id.to_string(),
                        }),
                    );
                }
                res = &mut resp_rx => {
                    // Drain any updates already queued before returning.
                    while let Ok(upd) = rx.try_recv() {
                        on_update(upd);
                    }
                    break match res {
                        Ok(Ok(val)) => serde_json::from_value(val).map_err(AcpError::from),
                        Ok(Err(e)) => Err(e),
                        Err(_) => Err(AcpError::Closed),
                    };
                }
            }
        };

        *self.update_tx.lock().await = None;
        result
    }

    pub async fn shutdown(&self) {
        if let Some(child_mutex) = &self.child {
            let mut child = child_mutex.lock().await;
            let _ = child.kill().await;
        }
    }
}

/// `ToolPlugin` exposing configured `[subagents.<name>]` external ACP agents as `delegate_acp`.
pub struct AcpDelegateTool {
    subagents: BTreeMap<String, AcpSubagentConfig>,
    interaction: Arc<dyn InteractionHandler>,
}

impl AcpDelegateTool {
    pub fn new(
        subagents: BTreeMap<String, AcpSubagentConfig>,
        interaction: Arc<dyn InteractionHandler>,
    ) -> Self {
        Self {
            subagents,
            interaction,
        }
    }

    pub fn with_default_policy(subagents: BTreeMap<String, AcpSubagentConfig>) -> Self {
        Self::new(subagents, Arc::new(AutoPolicyHandler::workspace_default()))
    }
}

#[async_trait]
impl ToolPlugin for AcpDelegateTool {
    fn name(&self) -> &str {
        "delegate_acp"
    }

    fn description(&self) -> &str {
        "Delegate a focused subtask to a configured external ACP subagent over stdio JSON-RPC 2.0."
    }

    fn schema(&self) -> Value {
        let names: Vec<&str> = self.subagents.keys().map(String::as_str).collect();
        json!({
            "type": "object",
            "properties": {
                "subagent": {
                    "type": "string",
                    "description": format!("Configured subagent name ({})", names.join(", "))
                },
                "prompt": {
                    "type": "string",
                    "description": "Task prompt to send to the ACP subagent"
                },
                "mode": {
                    "type": "string",
                    "description": "Optional ACP mode override"
                },
                "model": {
                    "type": "string",
                    "description": "Optional model override"
                }
            },
            "required": ["subagent", "prompt"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let name = args
            .get("subagent")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `subagent`".into()))?;
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `prompt`".into()))?;
        let Some(cfg) = self.subagents.get(name) else {
            let available: Vec<&str> = self.subagents.keys().map(String::as_str).collect();
            return Ok(ToolOutput::err(format!(
                "Unknown ACP subagent `{name}`. Configured: [{}]",
                available.join(", ")
            )));
        };

        let client = match AcpClient::spawn(cfg, ctx.runtime.root()).await {
            Ok(c) => c,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };

        let run_res = async {
            client.initialize().await?;
            let sess = client.session_new(ctx.runtime.root()).await?;
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .or(cfg.mode.as_deref());
            if let Some(m) = mode {
                let _ = client.set_mode(&sess.session_id, m).await;
            }
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .or(cfg.model.as_deref());
            if let Some(m) = model {
                let _ = client.set_config_option(&sess.session_id, "model", m).await;
            }
            if let Some(t) = cfg.thought_level.as_deref() {
                let _ = client
                    .set_config_option(&sess.session_id, "thought_level", t)
                    .await;
            }

            let mut text = String::new();
            let mut tools_seen = Vec::new();
            let prompt_res = client
                .prompt(
                    &sess.session_id,
                    prompt,
                    Arc::clone(&self.interaction),
                    CancellationToken::new(),
                    |upd| match upd {
                        SessionUpdate::AgentMessageChunk { text: chunk } => text.push_str(&chunk),
                        SessionUpdate::ToolCall { title, status, .. } => {
                            tools_seen.push(format!("{title} ({status})"));
                        }
                        _ => {}
                    },
                )
                .await?;
            Ok::<_, AcpError>((text, tools_seen, prompt_res.stop_reason))
        }
        .await;

        client.shutdown().await;

        match run_res {
            Ok((text, tools_seen, stop_reason)) => {
                let mut out = String::new();
                if !tools_seen.is_empty() {
                    out.push_str(&format!("[ACP tools: {}]\n", tools_seen.join(", ")));
                }
                if !text.trim().is_empty() {
                    out.push_str(text.trim());
                } else {
                    out.push_str(&format!("ACP subagent `{name}` completed ({stop_reason})."));
                }
                Ok(ToolOutput::ok(out))
            }
            Err(e) => Ok(ToolOutput::err(format!("ACP subagent `{name}` error: {e}"))),
        }
    }
}
