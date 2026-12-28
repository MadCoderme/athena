use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::LspError;
use crate::protocol::{
    DiagnosticSeverity, LanguageId, LspDiagnostic, LspLocation, LspServerStatus, path_to_uri,
    read_lsp_message, uri_to_path, write_lsp_message,
};

type PendingRpcMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, LspError>>>>>;

#[derive(Default)]
struct DiagStore {
    by_path: HashMap<PathBuf, Vec<LspDiagnostic>>,
    gen_by_path: HashMap<PathBuf, u64>,
}

/// Minimal pure-Rust stdio JSON-RPC 2.0 LSP client for one language server process.
pub struct LspClient {
    pub language: LanguageId,
    pub command_label: String,
    child: Mutex<Option<Child>>,
    child_pid: Option<u32>,
    writer_tx: mpsc::UnboundedSender<Value>,
    pending: PendingRpcMap,
    next_id: AtomicU64,
    doc_versions: Mutex<HashMap<PathBuf, i64>>,
    diag_store: Arc<StdMutex<DiagStore>>,
    diag_notify: Arc<Notify>,
    last_used: StdMutex<Instant>,
    stderr_ring: Arc<StdMutex<VecDeque<String>>>,
    reader_task: Option<JoinHandle<()>>,
    writer_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl LspClient {
    pub async fn spawn(
        language: LanguageId,
        command: &[String],
        workspace_root: &Path,
    ) -> Result<Self, LspError> {
        let Some((bin, args)) = command.split_first() else {
            return Err(LspError::Spawn("empty LSP server command".into()));
        };

        let mut cmd = Command::new(bin);
        cmd.args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd
            .spawn()
            .map_err(|e| LspError::Spawn(format!("failed to spawn `{bin}`: {e}")))?;
        let child_pid = child.id();
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Spawn("missing LSP stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspError::Spawn("missing LSP stdout".into()))?;
        let stderr = child.stderr.take();

        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Value>();
        let writer_task = tokio::spawn(async move {
            while let Some(msg) = writer_rx.recv().await {
                if write_lsp_message(&mut stdin, &msg).await.is_err() {
                    break;
                }
            }
        });

        let pending: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let diag_store = Arc::new(StdMutex::new(DiagStore::default()));
        let diag_notify = Arc::new(Notify::new());

        let p_read = Arc::clone(&pending);
        let d_read = Arc::clone(&diag_store);
        let n_read = Arc::clone(&diag_notify);
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_message(&mut reader).await {
                if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        // Server-to-client request: reply gracefully with null/empty so servers never stall.
                        tracing::debug!("ignoring LSP server request: {method}");
                        continue;
                    }
                    if let Some(tx) = p_read.lock().await.remove(&id) {
                        if let Some(err) = msg.get("error") {
                            let text = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("LSP error")
                                .to_string();
                            let _ = tx.send(Err(LspError::Rpc(text)));
                        } else {
                            let res = msg.get("result").cloned().unwrap_or(Value::Null);
                            let _ = tx.send(Ok(res));
                        }
                    }
                } else if msg.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && let Some(params) = msg.get("params")
                {
                    handle_publish_diagnostics(&d_read, &n_read, params);
                }
            }
            let mut map = p_read.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(LspError::Closed));
            }
        });

        let stderr_ring = Arc::new(StdMutex::new(VecDeque::with_capacity(50)));
        let stderr_task = stderr.map(|pipe| {
            let ring = Arc::clone(&stderr_ring);
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(mut g) = ring.lock() {
                        if g.len() >= 50 {
                            g.pop_front();
                        }
                        g.push_back(line);
                    }
                }
            })
        });

        let client = Self {
            language,
            command_label: command.join(" "),
            child: Mutex::new(Some(child)),
            child_pid,
            writer_tx,
            pending,
            next_id: AtomicU64::new(1),
            doc_versions: Mutex::new(HashMap::new()),
            diag_store,
            diag_notify,
            last_used: StdMutex::new(Instant::now()),
            stderr_ring,
            reader_task: Some(reader_task),
            writer_task: Some(writer_task),
            stderr_task,
        };

        // Handshake: initialize -> initialized (8s timeout).
        let root_uri = path_to_uri(workspace_root).unwrap_or_else(|| "file:///".into());
        let init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{
                "uri": root_uri,
                "name": workspace_root.file_name().and_then(|n| n.to_str()).unwrap_or("workspace")
            }],
            "capabilities": {
                "textDocument": {
                    "publishDiagnostics": { "relatedInformation": false },
                    "synchronization": { "didSave": true },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": false },
                    "references": {}
                }
            }
        });
        if let Err(e) = client
            .request("initialize", init_params, Duration::from_secs(8))
            .await
        {
            client.shutdown().await;
            return Err(e);
        }
        let _ = client.notify("initialized", json!({}));
        Ok(client)
    }

    pub fn pid(&self) -> Option<u32> {
        self.child_pid
    }

    pub fn recent_stderr(&self) -> String {
        self.stderr_ring
            .lock()
            .map(|g| g.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }

    pub fn touch(&self) {
        if let Ok(mut g) = self.last_used.lock() {
            *g = Instant::now();
        }
    }

    pub fn last_used_elapsed(&self) -> Duration {
        self.last_used
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_default()
    }

    pub async fn status(&self) -> LspServerStatus {
        let open_files = self.doc_versions.lock().await.len();
        let idle_secs = self.last_used_elapsed().as_secs();
        LspServerStatus {
            language: self.language.as_str().to_string(),
            command: self.command_label.clone(),
            pid: self.child_pid,
            open_files,
            status: if idle_secs > 60 { "idle" } else { "running" }.to_string(),
            idle_secs,
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), LspError> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        self.writer_tx.send(msg).map_err(|_| LspError::Closed)
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, LspError> {
        self.touch();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        if self.writer_tx.send(msg).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(LspError::Closed);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(LspError::Closed),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(LspError::Timeout(method.to_string()))
            }
        }
    }

    /// Sends `textDocument/didOpen` on first touch or `textDocument/didChange` (full text, v+1)
    /// on subsequent updates. Returns the pre-change diagnostic generation counter for `abs_path`.
    pub async fn notify_file_saved(&self, abs_path: &Path, content: &str) -> Result<u64, LspError> {
        self.touch();
        let canon = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let uri = path_to_uri(&canon)
            .ok_or_else(|| LspError::Protocol("cannot convert path to file:// URI".into()))?;
        let pre_gen = self
            .diag_store
            .lock()
            .ok()
            .and_then(|s| s.gen_by_path.get(&canon).copied())
            .unwrap_or(0);

        let mut versions = self.doc_versions.lock().await;
        if let Some(ver) = versions.get_mut(&canon) {
            *ver += 1;
            let version = *ver;
            drop(versions);
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [{ "text": content }]
                }),
            )?;
        } else {
            versions.insert(canon.clone(), 1);
            drop(versions);
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": LanguageId::lsp_language_id(&canon),
                        "version": 1,
                        "text": content
                    }
                }),
            )?;
        }
        Ok(pre_gen)
    }

    /// Ensures `abs_path` is opened in the server so semantic queries work immediately.
    async fn ensure_open(&self, abs_path: &Path) -> Result<String, LspError> {
        let canon = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let uri = path_to_uri(&canon)
            .ok_or_else(|| LspError::Protocol("cannot convert path to file:// URI".into()))?;
        let already = self.doc_versions.lock().await.contains_key(&canon);
        if !already {
            let content = tokio::fs::read_to_string(&canon).await?;
            let _ = self.notify_file_saved(&canon, &content).await?;
        }
        Ok(uri)
    }

    /// Waits on `diag_notify` up to `timeout_ms` until fresh diagnostics arrive for `abs_path`.
    /// Returns `(diagnostics, received_fresh)`.
    pub async fn wait_for_diagnostics(
        &self,
        abs_path: &Path,
        after_gen: u64,
        timeout_ms: u64,
    ) -> (Vec<LspDiagnostic>, bool) {
        let canon = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms.max(50));

        loop {
            let notified = self.diag_notify.notified();
            if let Ok(store) = self.diag_store.lock() {
                let current_gen = store.gen_by_path.get(&canon).copied().unwrap_or(0);
                if current_gen > after_gen {
                    return (store.by_path.get(&canon).cloned().unwrap_or_default(), true);
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                let cached = self
                    .diag_store
                    .lock()
                    .ok()
                    .and_then(|s| s.by_path.get(&canon).cloned())
                    .unwrap_or_default();
                return (cached, false);
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                let cached = self
                    .diag_store
                    .lock()
                    .ok()
                    .and_then(|s| s.by_path.get(&canon).cloned())
                    .unwrap_or_default();
                return (cached, false);
            }
        }
    }

    pub fn cached_diagnostics(&self, path_filter: Option<&Path>) -> Vec<LspDiagnostic> {
        let Ok(store) = self.diag_store.lock() else {
            return Vec::new();
        };
        if let Some(p) = path_filter {
            let canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            store.by_path.get(&canon).cloned().unwrap_or_default()
        } else {
            store.by_path.values().flatten().cloned().collect()
        }
    }

    pub async fn definition(
        &self,
        abs_path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspLocation>, LspError> {
        let uri = self.ensure_open(abs_path).await?;
        let res = self
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line.saturating_sub(1), "character": character.saturating_sub(1) }
                }),
                Duration::from_secs(5),
            )
            .await?;
        Ok(parse_locations(&res))
    }

    pub async fn references(
        &self,
        abs_path: &Path,
        line: u32,
        character: u32,
        max_results: usize,
    ) -> Result<Vec<LspLocation>, LspError> {
        let uri = self.ensure_open(abs_path).await?;
        let res = self
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line.saturating_sub(1), "character": character.saturating_sub(1) },
                    "context": { "includeDeclaration": true }
                }),
                Duration::from_secs(5),
            )
            .await?;
        let mut locs = parse_locations(&res);
        locs.truncate(max_results.max(1));
        Ok(locs)
    }

    pub async fn hover(
        &self,
        abs_path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Option<String>, LspError> {
        let uri = self.ensure_open(abs_path).await?;
        let res = self
            .request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line.saturating_sub(1), "character": character.saturating_sub(1) }
                }),
                Duration::from_secs(5),
            )
            .await?;
        Ok(parse_hover_contents(&res))
    }

    pub async fn shutdown(&self) {
        let _ = self
            .request("shutdown", Value::Null, Duration::from_millis(250))
            .await;
        let _ = self.notify("exit", Value::Null);
        tokio::time::sleep(Duration::from_millis(60)).await;
        kill_process_group(self.child_pid);
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if let Some(t) = self.reader_task.take() {
            t.abort();
        }
        if let Some(t) = self.writer_task.take() {
            t.abort();
        }
        if let Some(t) = self.stderr_task.take() {
            t.abort();
        }
        kill_process_group(self.child_pid.take());
    }
}

fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(raw_pid) = pid {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{raw_pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
}

fn handle_publish_diagnostics(
    diag_store: &Arc<StdMutex<DiagStore>>,
    diag_notify: &Arc<Notify>,
    params: &Value,
) {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return;
    };
    let Some(path) = uri_to_path(uri) else {
        return;
    };
    let raw_diags = params
        .get("diagnostics")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let parsed: Vec<LspDiagnostic> = raw_diags
        .iter()
        .map(|d| {
            let line = d
                .pointer("/range/start/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32
                + 1;
            let character = d
                .pointer("/range/start/character")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32
                + 1;
            let severity = DiagnosticSeverity::from_lsp(
                d.get("severity").and_then(Value::as_u64).unwrap_or(1),
            );
            let code = d.get("code").and_then(|c| {
                c.as_str()
                    .map(String::from)
                    .or_else(|| c.as_i64().map(|n| n.to_string()))
            });
            let message = d
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let source = d.get("source").and_then(Value::as_str).map(String::from);
            LspDiagnostic {
                path: path.clone(),
                line,
                character,
                severity,
                code,
                message,
                source,
            }
        })
        .collect();

    if let Ok(mut store) = diag_store.lock() {
        store.by_path.insert(path.clone(), parsed);
        let entry = store.gen_by_path.entry(path).or_insert(0);
        *entry += 1;
    }
    diag_notify.notify_waiters();
}

fn parse_locations(val: &Value) -> Vec<LspLocation> {
    let parse_one = |item: &Value| -> Option<LspLocation> {
        let uri = item
            .get("uri")
            .or_else(|| item.get("targetUri"))
            .and_then(Value::as_str)?;
        let path = uri_to_path(uri)?;
        let range = item
            .get("range")
            .or_else(|| item.get("targetSelectionRange"))
            .or_else(|| item.get("targetRange"))?;
        let line = range
            .pointer("/start/line")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
            + 1;
        let character = range
            .pointer("/start/character")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
            + 1;
        Some(LspLocation {
            path,
            line,
            character,
        })
    };

    if let Some(arr) = val.as_array() {
        arr.iter().filter_map(parse_one).collect()
    } else if val.is_object() {
        parse_one(val).into_iter().collect()
    } else {
        Vec::new()
    }
}

fn parse_hover_contents(val: &Value) -> Option<String> {
    let contents = val.get("contents")?;
    if let Some(s) = contents.as_str() {
        let t = s.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    if let Some(obj_val) = contents.get("value").and_then(Value::as_str) {
        let t = obj_val.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    if let Some(arr) = contents.as_array() {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .or_else(|| item.get("value").and_then(Value::as_str))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .collect();
        return (!parts.is_empty()).then(|| parts.join("\n\n"));
    }
    None
}
