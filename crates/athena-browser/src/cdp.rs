use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use athena_types::BrowserConfig;
use base64::Engine;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

use crate::BrowserError;
use crate::axtree::build_ax_snapshot;
use crate::png::{downscale_factor_for_max_edge, parse_png_dimensions};
use crate::security::validate_fetch_url;
use crate::ws::{CdpWsWriter, WsIncoming, connect_cdp_ws};

const MAX_BUFFERED_LOGS: usize = 200;
const MAX_SCREENSHOT_EDGE: u32 = 1568;

type PendingCdpMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, BrowserError>>>>>;

#[derive(Debug, Default)]
struct LogBuffers {
    console_errors: VecDeque<String>,
    network_errors: VecDeque<String>,
}

impl LogBuffers {
    fn push_console(&mut self, msg: String) {
        if self.console_errors.len() >= MAX_BUFFERED_LOGS {
            self.console_errors.pop_front();
        }
        self.console_errors.push_back(msg);
    }

    fn push_network(&mut self, msg: String) {
        if self.network_errors.len() >= MAX_BUFFERED_LOGS {
            self.network_errors.pop_front();
        }
        self.network_errors.push_back(msg);
    }

    fn counts(&self) -> (usize, usize) {
        (self.console_errors.len(), self.network_errors.len())
    }

    fn format_and_maybe_clear(&mut self, clear: bool) -> String {
        let mut out = String::new();
        if self.console_errors.is_empty() && self.network_errors.is_empty() {
            return "(no console or network errors recorded)".to_string();
        }
        if !self.console_errors.is_empty() {
            out.push_str(&format!(
                "Console / JS errors ({}):\n",
                self.console_errors.len()
            ));
            for line in &self.console_errors {
                out.push_str(&format!("- {line}\n"));
            }
        }
        if !self.network_errors.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!(
                "Failed network requests ({}):\n",
                self.network_errors.len()
            ));
            for line in &self.network_errors {
                out.push_str(&format!("- {line}\n"));
            }
        }
        if clear {
            self.console_errors.clear();
            self.network_errors.clear();
        }
        out.trim_end().to_string()
    }
}

#[derive(Debug, Clone)]
pub struct PageSummary {
    pub url: String,
    pub title: String,
    pub console_error_count: usize,
    pub network_error_count: usize,
    pub snapshot: String,
}

#[derive(Debug, Clone)]
pub struct ScreenshotOutput {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes_len: usize,
}

/// Discovers an installed Chromium-family binary lazily (only called on `browser_open`).
pub fn discover_chromium_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }

    let candidates = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "brave-browser",
        "msedge",
    ];
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in candidates {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    for mac_path in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ] {
        let p = PathBuf::from(mac_path);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Lazy-initialized handle shared across `ToolContext` clones.
/// Constructing this handle performs ZERO I/O, binary probes, or process spawns.
#[derive(Clone, Default)]
pub struct BrowserSessionHandle {
    inner: Arc<Mutex<Option<BrowserSession>>>,
    current_localhost: Arc<AtomicBool>,
    screenshot_seq: Arc<AtomicU64>,
}

impl BrowserSessionHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_url_is_localhost(&self) -> bool {
        self.current_localhost.load(Ordering::SeqCst)
    }

    pub fn next_screenshot_seq(&self) -> u64 {
        self.screenshot_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub async fn open(
        &self,
        url: &str,
        headless_override: Option<bool>,
        viewport: Option<&str>,
        cfg: &BrowserConfig,
    ) -> Result<PageSummary, BrowserError> {
        let validated = validate_fetch_url(url, &cfg.allowlist_hosts)?;
        let is_local = crate::security::is_localhost_url(validated.as_str());

        let mut guard = self.inner.lock().await;
        if guard.is_none() {
            let headless = headless_override.unwrap_or(cfg.headless);
            let session = BrowserSession::launch(cfg, headless).await?;
            *guard = Some(session);
        }
        let session = guard.as_mut().expect("session initialized");
        let summary = session.open(validated.as_str(), viewport).await?;
        self.current_localhost.store(
            is_local || crate::security::is_localhost_url(&summary.url),
            Ordering::SeqCst,
        );
        Ok(summary)
    }

    pub async fn snapshot(
        &self,
        max_elements: usize,
        selector: Option<&str>,
    ) -> Result<PageSummary, BrowserError> {
        let mut guard = self.inner.lock().await;
        let session = guard.as_mut().ok_or(BrowserError::NoActiveSession)?;
        let summary = session.snapshot(max_elements, selector).await?;
        self.current_localhost.store(
            crate::security::is_localhost_url(&summary.url),
            Ordering::SeqCst,
        );
        Ok(summary)
    }

    pub async fn act(
        &self,
        action: &str,
        target: Option<&str>,
        value: Option<&str>,
        timeout_ms: u64,
    ) -> Result<PageSummary, BrowserError> {
        let mut guard = self.inner.lock().await;
        let session = guard.as_mut().ok_or(BrowserError::NoActiveSession)?;
        let summary = session.act(action, target, value, timeout_ms).await?;
        self.current_localhost.store(
            crate::security::is_localhost_url(&summary.url),
            Ordering::SeqCst,
        );
        Ok(summary)
    }

    pub async fn screenshot(
        &self,
        full_page: bool,
        output_path: &Path,
    ) -> Result<ScreenshotOutput, BrowserError> {
        let guard = self.inner.lock().await;
        let session = guard.as_ref().ok_or(BrowserError::NoActiveSession)?;
        session.screenshot(full_page, output_path).await
    }

    pub async fn logs(&self, clear: bool) -> Result<String, BrowserError> {
        let guard = self.inner.lock().await;
        let session = guard.as_ref().ok_or(BrowserError::NoActiveSession)?;
        Ok(session.logs(clear))
    }

    pub async fn eval(&self, expression: &str) -> Result<Value, BrowserError> {
        let guard = self.inner.lock().await;
        let session = guard.as_ref().ok_or(BrowserError::NoActiveSession)?;
        session.eval(expression).await
    }

    pub async fn close(&self) {
        let taken = self.inner.lock().await.take();
        self.current_localhost.store(false, Ordering::SeqCst);
        if let Some(mut sess) = taken {
            sess.close().await;
        }
    }
}

struct BrowserSession {
    child: Option<Child>,
    child_pid: Option<u32>,
    _profile_dir: Option<TempDir>,
    writer: Arc<Mutex<CdpWsWriter>>,
    pending: PendingCdpMap,
    next_id: AtomicU64,
    logs: Arc<StdMutex<LogBuffers>>,
    refs: HashMap<String, i64>,
    reader_task: Option<JoinHandle<()>>,
}

impl BrowserSession {
    async fn launch(cfg: &BrowserConfig, headless: bool) -> Result<Self, BrowserError> {
        let (ws_url, child, profile_dir) = if let Some(ref cdp_http) = cfg.cdp_url {
            let page_ws = resolve_cdp_page_ws(cdp_http).await?;
            (page_ws, None, None)
        } else {
            let bin = discover_chromium_binary(cfg.executable_path.as_deref()).ok_or_else(|| {
                BrowserError::NoBrowserFound(
                    "No Chromium/Chrome binary found. Install chromium/google-chrome, or set [browser] executable_path / cdp_url in athena.toml.".into(),
                )
            })?;
            let profile = tempfile::Builder::new()
                .prefix("athena-browser-")
                .tempdir()
                .map_err(|e| BrowserError::Io(e.to_string()))?;

            let mut cmd = Command::new(&bin);
            cmd.arg(format!("--user-data-dir={}", profile.path().display()))
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--remote-debugging-port=0")
                .arg("--disable-gpu")
                .arg("--disable-dev-shm-usage")
                .arg("about:blank")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if headless {
                cmd.arg("--headless=new");
            }
            #[cfg(unix)]
            cmd.process_group(0);

            let mut proc = cmd.spawn().map_err(|e| {
                BrowserError::Cdp(format!("failed to launch `{}`: {e}", bin.display()))
            })?;

            let stderr = proc
                .stderr
                .take()
                .ok_or_else(|| BrowserError::Cdp("missing browser stderr pipe".into()))?;
            let browser_ws = read_devtools_ws_url(stderr).await?;
            let port = url::Url::parse(&browser_ws)
                .ok()
                .and_then(|u| u.port())
                .ok_or_else(|| BrowserError::Cdp("could not parse DevTools port".into()))?;
            let page_ws = resolve_cdp_page_ws(&format!("http://127.0.0.1:{port}"))
                .await
                .unwrap_or(browser_ws);
            (page_ws, Some(proc), Some(profile))
        };

        let (mut reader, writer) = connect_cdp_ws(&ws_url).await?;
        let writer = Arc::new(Mutex::new(writer));
        let pending: PendingCdpMap = Arc::new(Mutex::new(HashMap::new()));
        let logs = Arc::new(StdMutex::new(LogBuffers::default()));

        let w_pong = Arc::clone(&writer);
        let p_read = Arc::clone(&pending);
        let l_read = Arc::clone(&logs);
        let reader_task = tokio::spawn(async move {
            loop {
                match reader.recv().await {
                    Ok(WsIncoming::Ping(data)) => {
                        let _ = w_pong.lock().await.send_pong(&data).await;
                    }
                    Ok(WsIncoming::Text(text)) => {
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        if let Some(id) = val.get("id").and_then(Value::as_u64) {
                            if let Some(tx) = p_read.lock().await.remove(&id) {
                                if let Some(err) = val.get("error") {
                                    let msg = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("CDP error")
                                        .to_string();
                                    let _ = tx.send(Err(BrowserError::Cdp(msg)));
                                } else {
                                    let result = val.get("result").cloned().unwrap_or(Value::Null);
                                    let _ = tx.send(Ok(result));
                                }
                            }
                        } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                            let params = val.get("params").unwrap_or(&Value::Null);
                            record_cdp_event(&l_read, method, params);
                        }
                    }
                    Ok(WsIncoming::Closed) | Err(_) => break,
                }
            }
            let mut map = p_read.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(BrowserError::Cdp("CDP connection closed".into())));
            }
        });

        let child_pid = child.as_ref().and_then(Child::id);
        let session = Self {
            child,
            child_pid,
            _profile_dir: profile_dir,
            writer,
            pending,
            next_id: AtomicU64::new(1),
            logs,
            refs: HashMap::new(),
            reader_task: Some(reader_task),
        };

        // Enable background diagnostic domains immediately.
        for domain in [
            "Runtime.enable",
            "Log.enable",
            "Network.enable",
            "Page.enable",
            "DOM.enable",
            "Accessibility.enable",
        ] {
            let _ = session.call(domain, json!({})).await;
        }
        Ok(session)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let text = serde_json::to_string(&payload)
            .map_err(|e| BrowserError::Cdp(format!("CDP serialize failed: {e}")))?;
        if let Err(e) = self.writer.lock().await.send_text(&text).await {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BrowserError::Cdp(format!(
                "CDP dropped response for {method}"
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(BrowserError::Cdp(format!("CDP timeout calling {method}")))
            }
        }
    }

    async fn open(
        &mut self,
        url: &str,
        viewport: Option<&str>,
    ) -> Result<PageSummary, BrowserError> {
        if let Some(vp) = viewport
            && let Some((w, h)) = parse_viewport(vp)
        {
            let _ = self
                .call(
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": w,
                        "height": h,
                        "deviceScaleFactor": 1,
                        "mobile": false
                    }),
                )
                .await;
        }
        let _ = self.call("Page.navigate", json!({ "url": url })).await?;
        self.wait_brief_settle(600).await;
        self.snapshot(80, None).await
    }

    async fn snapshot(
        &mut self,
        max_elements: usize,
        _selector: Option<&str>,
    ) -> Result<PageSummary, BrowserError> {
        let ax = self
            .call("Accessibility.getFullAXTree", json!({}))
            .await
            .unwrap_or(json!({ "nodes": [] }));
        let snap = build_ax_snapshot(&ax, max_elements);
        self.refs.clear();
        for el in &snap.elements {
            self.refs.insert(el.ref_id.clone(), el.backend_dom_node_id);
        }

        let info = self
            .eval("JSON.stringify({ url: location.href, title: document.title })")
            .await
            .unwrap_or(Value::Null);
        let (url, title) = parse_location_title(&info);
        let (console_error_count, network_error_count) =
            self.logs.lock().map(|g| g.counts()).unwrap_or((0, 0));

        Ok(PageSummary {
            url,
            title,
            console_error_count,
            network_error_count,
            snapshot: snap.formatted,
        })
    }

    async fn act(
        &mut self,
        action: &str,
        target: Option<&str>,
        value: Option<&str>,
        timeout_ms: u64,
    ) -> Result<PageSummary, BrowserError> {
        let act = action.trim().to_ascii_lowercase();
        match act.as_str() {
            "back" => {
                let _ = self.eval("history.back()").await;
            }
            "reload" => {
                let _ = self.call("Page.reload", json!({})).await;
            }
            "scroll" => {
                let dy = value.and_then(|v| v.parse::<i64>().ok()).unwrap_or(600);
                let _ = self.eval(&format!("window.scrollBy(0, {dy})")).await;
            }
            "press" => {
                let key = value.unwrap_or("Enter");
                let _ = self
                    .call(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyDown", "key": key }),
                    )
                    .await;
                let _ = self
                    .call(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyUp", "key": key }),
                    )
                    .await;
            }
            "wait_for" => {
                let sel = target.ok_or_else(|| {
                    BrowserError::InvalidArgs("wait_for requires `target` CSS selector".into())
                })?;
                let deadline = tokio::time::Instant::now()
                    + Duration::from_millis(timeout_ms.clamp(200, 15_000));
                let sel_json = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into());
                loop {
                    let found = self
                        .eval(&format!("Boolean(document.querySelector({sel_json}))"))
                        .await
                        .ok()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if found || tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
            }
            "click" | "hover" | "type" | "fill" | "select" => {
                let tgt = target.ok_or_else(|| {
                    BrowserError::InvalidArgs(format!("action `{act}` requires `target`"))
                })?;
                let node_id = self.resolve_backend_node_id(tgt).await?;
                if matches!(act.as_str(), "click" | "hover") {
                    let (x, y) = self.node_center(node_id).await?;
                    let _ = self
                        .call(
                            "Input.dispatchMouseEvent",
                            json!({ "type": "mouseMoved", "x": x, "y": y }),
                        )
                        .await;
                    if act == "click" {
                        let _ = self
                            .call(
                                "Input.dispatchMouseEvent",
                                json!({
                                    "type": "mousePressed",
                                    "x": x,
                                    "y": y,
                                    "button": "left",
                                    "clickCount": 1
                                }),
                            )
                            .await;
                        let _ = self
                            .call(
                                "Input.dispatchMouseEvent",
                                json!({
                                    "type": "mouseReleased",
                                    "x": x,
                                    "y": y,
                                    "button": "left",
                                    "clickCount": 1
                                }),
                            )
                            .await;
                    }
                } else {
                    let val = value.unwrap_or("");
                    let _ = self
                        .call("DOM.focus", json!({ "backendNodeId": node_id }))
                        .await;
                    if act == "fill" || act == "select" {
                        let obj = self
                            .call("DOM.resolveNode", json!({ "backendNodeId": node_id }))
                            .await?;
                        if let Some(object_id) =
                            obj.pointer("/object/objectId").and_then(Value::as_str)
                        {
                            let val_json =
                                serde_json::to_string(val).unwrap_or_else(|_| "\"\"".into());
                            let _ = self
                                .call(
                                    "Runtime.callFunctionOn",
                                    json!({
                                        "objectId": object_id,
                                        "functionDeclaration": format!(
                                            "function() {{ this.value = {val_json}; this.dispatchEvent(new Event('input', {{ bubbles: true }})); this.dispatchEvent(new Event('change', {{ bubbles: true }})); }}"
                                        ),
                                        "returnByValue": true
                                    }),
                                )
                                .await;
                        }
                    } else {
                        let _ = self.call("Input.insertText", json!({ "text": val })).await;
                    }
                }
            }
            other => {
                return Err(BrowserError::InvalidArgs(format!(
                    "unsupported browser action `{other}`"
                )));
            }
        }
        self.wait_brief_settle(350).await;
        self.snapshot(80, None).await
    }

    async fn resolve_backend_node_id(&self, target: &str) -> Result<i64, BrowserError> {
        let trimmed = target.trim();
        let ref_key = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        if let Some(&id) = self.refs.get(ref_key) {
            return Ok(id);
        }
        let doc = self.call("DOM.getDocument", json!({ "depth": 1 })).await?;
        let root_id = doc
            .pointer("/root/nodeId")
            .and_then(Value::as_i64)
            .ok_or_else(|| BrowserError::Cdp("missing DOM root nodeId".into()))?;
        let found = self
            .call(
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": trimmed }),
            )
            .await?;
        let node_id = found
            .get("nodeId")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0)
            .ok_or_else(|| {
                BrowserError::Cdp(format!("target `{trimmed}` not found in current page"))
            })?;
        let desc = self
            .call("DOM.describeNode", json!({ "nodeId": node_id }))
            .await?;
        desc.pointer("/node/backendNodeId")
            .and_then(Value::as_i64)
            .ok_or_else(|| BrowserError::Cdp(format!("no backendNodeId for `{trimmed}`")))
    }

    async fn node_center(&self, backend_node_id: i64) -> Result<(f64, f64), BrowserError> {
        let bm = self
            .call(
                "DOM.getBoxModel",
                json!({ "backendNodeId": backend_node_id }),
            )
            .await?;
        let quad = bm
            .pointer("/model/content")
            .and_then(Value::as_array)
            .filter(|a| a.len() >= 8)
            .ok_or_else(|| BrowserError::Cdp("element has no visible box model".into()))?;
        let xs = [
            quad[0].as_f64(),
            quad[2].as_f64(),
            quad[4].as_f64(),
            quad[6].as_f64(),
        ];
        let ys = [
            quad[1].as_f64(),
            quad[3].as_f64(),
            quad[5].as_f64(),
            quad[7].as_f64(),
        ];
        let x = xs.iter().filter_map(|v| *v).sum::<f64>() / 4.0;
        let y = ys.iter().filter_map(|v| *v).sum::<f64>() / 4.0;
        Ok((x, y))
    }

    async fn screenshot(
        &self,
        full_page: bool,
        output_path: &Path,
    ) -> Result<ScreenshotOutput, BrowserError> {
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await.ok();
        let (cw, ch) = metrics
            .as_ref()
            .and_then(|m| {
                let ptr = if full_page {
                    "/cssContentSize"
                } else {
                    "/cssLayoutViewport"
                };
                let w = m.pointer(&format!("{ptr}/width")).and_then(Value::as_f64)?;
                let h = m
                    .pointer(&format!("{ptr}/height"))
                    .and_then(Value::as_f64)?;
                Some((w.max(1.0), h.max(1.0)))
            })
            .unwrap_or((1280.0, 800.0));
        let scale =
            downscale_factor_for_max_edge(cw.ceil() as u32, ch.ceil() as u32, MAX_SCREENSHOT_EDGE);
        let params = json!({
            "format": "png",
            "captureBeyondViewport": full_page,
            "clip": {
                "x": 0.0,
                "y": 0.0,
                "width": cw,
                "height": ch,
                "scale": scale
            }
        });
        let res = self.call("Page.captureScreenshot", params).await?;
        let b64 = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Cdp("captureScreenshot missing data".into()))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BrowserError::Cdp(format!("invalid screenshot base64: {e}")))?;

        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| BrowserError::Io(e.to_string()))?;
        }
        std::fs::write(output_path, &bytes).map_err(|e| BrowserError::Io(e.to_string()))?;
        let (width, height) = parse_png_dimensions(&bytes)
            .unwrap_or(((cw * scale).round() as u32, (ch * scale).round() as u32));
        Ok(ScreenshotOutput {
            path: output_path.to_path_buf(),
            width,
            height,
            bytes_len: bytes.len(),
        })
    }

    fn logs(&self, clear: bool) -> String {
        self.logs
            .lock()
            .map(|mut g| g.format_and_maybe_clear(clear))
            .unwrap_or_else(|_| "(logs unavailable)".into())
    }

    async fn eval(&self, expression: &str) -> Result<Value, BrowserError> {
        let res = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc
                .pointer("/exception/description")
                .or_else(|| exc.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("JS evaluation error");
            return Err(BrowserError::Cdp(msg.to_string()));
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    async fn wait_brief_settle(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    async fn close(&mut self) {
        if let Some(task) = self.reader_task.take() {
            task.abort();
        }
        kill_process_group(self.child_pid.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        if let Some(task) = self.reader_task.take() {
            task.abort();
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

async fn read_devtools_ws_url(stderr: tokio::process::ChildStderr) -> Result<String, BrowserError> {
    let mut lines = BufReader::new(stderr).lines();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(BrowserError::Cdp(
                "timed out waiting for Chromium DevTools endpoint".into(),
            ));
        }
        match tokio::time::timeout(remaining, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                if let Some(idx) = line.find("ws://") {
                    let ws = line[idx..].trim().to_string();
                    // Continue draining stderr in background so Chromium never blocks on a full pipe.
                    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
                    return Ok(ws);
                }
            }
            Ok(Ok(None)) => {
                return Err(BrowserError::Cdp(
                    "Chromium exited before printing DevTools endpoint".into(),
                ));
            }
            Ok(Err(e)) => {
                return Err(BrowserError::Cdp(format!(
                    "failed reading Chromium stderr: {e}"
                )));
            }
            Err(_) => {
                return Err(BrowserError::Cdp(
                    "timed out waiting for Chromium DevTools endpoint".into(),
                ));
            }
        }
    }
}

async fn resolve_cdp_page_ws(cdp_http: &str) -> Result<String, BrowserError> {
    let base = cdp_http.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| BrowserError::Cdp(e.to_string()))?;
    if let Ok(resp) = client.get(format!("{base}/json")).send().await
        && let Ok(targets) = resp.json::<Value>().await
        && let Some(arr) = targets.as_array()
        && let Some(page_ws) = arr
            .iter()
            .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .and_then(|t| t.get("webSocketDebuggerUrl"))
            .and_then(Value::as_str)
    {
        return Ok(page_ws.to_string());
    }
    let resp = client
        .get(format!("{base}/json/version"))
        .send()
        .await
        .map_err(|e| BrowserError::Cdp(format!("CDP /json/version failed: {e}")))?;
    let val: Value = resp
        .json()
        .await
        .map_err(|e| BrowserError::Cdp(format!("CDP /json/version parse failed: {e}")))?;
    val.get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| BrowserError::Cdp("CDP endpoint missing webSocketDebuggerUrl".into()))
}

fn record_cdp_event(logs: &Arc<StdMutex<LogBuffers>>, method: &str, params: &Value) {
    let Ok(mut guard) = logs.lock() else {
        return;
    };
    match method {
        "Runtime.consoleAPICalled" => {
            let level = params.get("type").and_then(Value::as_str).unwrap_or("");
            if level == "error" {
                let text = params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|a| {
                                a.get("value")
                                    .and_then(Value::as_str)
                                    .or_else(|| a.get("description").and_then(Value::as_str))
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_else(|| "console.error".into());
                guard.push_console(format!("console.error: {text}"));
            }
        }
        "Runtime.exceptionThrown" => {
            let msg = params
                .pointer("/exceptionDetails/exception/description")
                .or_else(|| params.pointer("/exceptionDetails/text"))
                .and_then(Value::as_str)
                .unwrap_or("Uncaught exception");
            guard.push_console(format!("exception: {msg}"));
        }
        "Log.entryAdded" => {
            if params.pointer("/entry/level").and_then(Value::as_str) == Some("error") {
                let msg = params
                    .pointer("/entry/text")
                    .and_then(Value::as_str)
                    .unwrap_or("log error");
                guard.push_console(format!("log.error: {msg}"));
            }
        }
        "Network.responseReceived" => {
            let status = params
                .pointer("/response/status")
                .and_then(Value::as_u64)
                .unwrap_or(200);
            if status >= 400 {
                let url = params
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                guard.push_network(format!("HTTP {status} {url}"));
            }
        }
        "Network.loadingFailed" => {
            let err = params
                .get("errorText")
                .and_then(Value::as_str)
                .unwrap_or("loading failed");
            guard.push_network(format!("failed: {err}"));
        }
        _ => {}
    }
}

fn parse_viewport(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    let width = w.trim().parse::<u32>().ok()?;
    let height = h.trim().parse::<u32>().ok()?;
    if width >= 100 && height >= 100 {
        Some((width, height))
    } else {
        None
    }
}

fn parse_location_title(val: &Value) -> (String, String) {
    if let Some(s) = val.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(s)
    {
        return (
            parsed
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            parsed
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
    }
    (String::new(), String::new())
}
