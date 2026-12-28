use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use athena_types::LspConfig;
use tokio::sync::Mutex;

use crate::LspError;
use crate::client::LspClient;
use crate::protocol::{
    DiagnosticSeverity, LanguageId, LspDiagnostic, LspLocation, LspServerStatus,
};

struct LspManagerInner {
    workspace_root: PathBuf,
    config: LspConfig,
    servers: Mutex<HashMap<LanguageId, Arc<LspClient>>>,
    unavailable: Mutex<HashSet<LanguageId>>,
    reaper_started: AtomicBool,
}

/// Thread-safe, strictly lazy handle to per-language LSP servers.
/// Constructing a handle performs ZERO spawns and ZERO PATH probes.
#[derive(Clone)]
pub struct LspManagerHandle {
    inner: Arc<LspManagerInner>,
}

impl LspManagerHandle {
    pub fn new(workspace_root: PathBuf, config: LspConfig) -> Self {
        let root = workspace_root.canonicalize().unwrap_or(workspace_root);
        Self {
            inner: Arc::new(LspManagerInner {
                workspace_root: root,
                config,
                servers: Mutex::new(HashMap::new()),
                unavailable: Mutex::new(HashSet::new()),
                reaper_started: AtomicBool::new(false),
            }),
        }
    }

    pub fn workspace_root(&self) -> &Path {
        &self.inner.workspace_root
    }

    fn is_safe_workspace_file(&self, abs_path: &Path) -> bool {
        if is_sensitive_filename(abs_path) {
            return false;
        }
        let canon = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        canon.starts_with(&self.inner.workspace_root)
    }

    fn ensure_reaper_started(&self) {
        if self.inner.config.idle_shutdown_secs == 0 {
            return;
        }
        if !self.inner.reaper_started.swap(true, Ordering::SeqCst) {
            let handle = self.clone();
            let interval_secs = (self.inner.config.idle_shutdown_secs / 2).clamp(1, 30);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                    handle.reap_idle_servers().await;
                    if handle.inner.servers.lock().await.is_empty() {
                        handle.inner.reaper_started.store(false, Ordering::SeqCst);
                        break;
                    }
                }
            });
        }
    }

    /// Lazily resolves and spawns the LSP server for `lang` if available.
    /// Caches missing/failed languages in `unavailable` to avoid retrying endlessly.
    pub async fn get_or_spawn(&self, lang: LanguageId) -> Option<Arc<LspClient>> {
        if !self.inner.config.enabled {
            return None;
        }
        if let Some(existing) = self.inner.servers.lock().await.get(&lang).cloned() {
            return Some(existing);
        }
        if self.inner.unavailable.lock().await.contains(&lang) {
            return None;
        }

        let Some(cmd) =
            resolve_server_command(lang, &self.inner.workspace_root, &self.inner.config)
        else {
            tracing::debug!(
                "LSP server for {} not found; marking unavailable",
                lang.as_str()
            );
            self.inner.unavailable.lock().await.insert(lang);
            return None;
        };

        match LspClient::spawn(lang, &cmd, &self.inner.workspace_root).await {
            Ok(client) => {
                let arc = Arc::new(client);
                self.inner
                    .servers
                    .lock()
                    .await
                    .insert(lang, Arc::clone(&arc));
                self.ensure_reaper_started();
                Some(arc)
            }
            Err(e) => {
                tracing::debug!(
                    "LSP server for {} failed handshake ({e}); marking unavailable",
                    lang.as_str()
                );
                self.inner.unavailable.lock().await.insert(lang);
                None
            }
        }
    }

    /// Notifies the language server of an edit/write and waits up to `diagnostic_timeout_ms`
    /// for fresh diagnostics. Returns a compact inline block (or `None` if disabled/unavailable/timeout with no cached errors).
    pub async fn notify_and_format_inline_diagnostics(
        &self,
        abs_path: &Path,
        content: &str,
    ) -> Option<String> {
        if !self.inner.config.enabled || !self.inner.config.inline_diagnostics {
            return None;
        }
        if !self.is_safe_workspace_file(abs_path) {
            return None;
        }
        let lang = LanguageId::from_path(abs_path)?;
        let client = self.get_or_spawn(lang).await?;
        let pre_gen = client.notify_file_saved(abs_path, content).await.ok()?;
        let (diags, fresh) = client
            .wait_for_diagnostics(abs_path, pre_gen, self.inner.config.diagnostic_timeout_ms)
            .await;

        let mut relevant: Vec<LspDiagnostic> = diags
            .into_iter()
            .filter(|d| {
                matches!(
                    d.severity,
                    DiagnosticSeverity::Error | DiagnosticSeverity::Warning
                )
            })
            .collect();
        // Prioritize errors before warnings.
        relevant.sort_by_key(|d| (d.severity, d.line, d.character));

        if relevant.is_empty() {
            return fresh.then(|| "LSP: ✓ 0 errors".to_string());
        }

        let err_count = relevant
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count();
        let warn_count = relevant.len() - err_count;
        let max_lines = self.inner.config.max_inline_diagnostics.max(1);
        let mut header_parts = Vec::new();
        if err_count > 0 {
            header_parts.push(format!(
                "{err_count} error{}",
                if err_count == 1 { "" } else { "s" }
            ));
        }
        if warn_count > 0 {
            header_parts.push(format!(
                "{warn_count} warning{}",
                if warn_count == 1 { "" } else { "s" }
            ));
        }

        let mut out = format!("LSP diagnostics ({}):\n", header_parts.join(", "));
        for d in relevant.iter().take(max_lines) {
            let rel = d
                .path
                .strip_prefix(&self.inner.workspace_root)
                .unwrap_or(&d.path)
                .to_string_lossy()
                .replace('\\', "/");
            let code_part = d
                .code
                .as_deref()
                .map(|c| format!(" {c}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "  {rel}:{}:{} {}{code_part}: {}\n",
                d.line,
                d.character,
                d.severity.as_str(),
                d.message
            ));
        }
        if relevant.len() > max_lines {
            out.push_str(&format!("  … (+{} more)\n", relevant.len() - max_lines));
        }
        Some(out.trim_end().to_string())
    }

    pub async fn diagnostics(
        &self,
        path_filter: Option<&Path>,
        min_severity: Option<DiagnosticSeverity>,
    ) -> Result<Vec<LspDiagnostic>, LspError> {
        let mut all = Vec::new();
        if let Some(p) = path_filter {
            if !self.is_safe_workspace_file(p) {
                return Err(LspError::Blocked(format!(
                    "refusing LSP access for sensitive or out-of-workspace path `{}`",
                    p.display()
                )));
            }
            if let Some(lang) = LanguageId::from_path(p)
                && let Some(client) = self.get_or_spawn(lang).await
            {
                if p.exists()
                    && let Ok(content) = tokio::fs::read_to_string(p).await
                {
                    let pre_gen = client.notify_file_saved(p, &content).await?;
                    let (diags, _) = client
                        .wait_for_diagnostics(p, pre_gen, self.inner.config.diagnostic_timeout_ms)
                        .await;
                    all.extend(diags);
                } else {
                    all.extend(client.cached_diagnostics(Some(p)));
                }
            }
        } else {
            let clients: Vec<Arc<LspClient>> =
                self.inner.servers.lock().await.values().cloned().collect();
            for client in clients {
                all.extend(client.cached_diagnostics(None));
            }
        }

        if let Some(max_sev) = min_severity {
            all.retain(|d| d.severity <= max_sev);
        }
        all.sort_by_key(|d| (d.severity, d.path.clone(), d.line, d.character));
        Ok(all)
    }

    pub async fn definition(
        &self,
        abs_path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspLocation>, LspError> {
        if !self.is_safe_workspace_file(abs_path) {
            return Err(LspError::Blocked(
                "refusing LSP definition for sensitive or out-of-workspace file".into(),
            ));
        }
        let Some(lang) = LanguageId::from_path(abs_path) else {
            return Ok(Vec::new());
        };
        let Some(client) = self.get_or_spawn(lang).await else {
            return Ok(Vec::new());
        };
        client.definition(abs_path, line, character).await
    }

    pub async fn references(
        &self,
        abs_path: &Path,
        line: u32,
        character: u32,
        max_results: usize,
    ) -> Result<Vec<LspLocation>, LspError> {
        if !self.is_safe_workspace_file(abs_path) {
            return Err(LspError::Blocked(
                "refusing LSP references for sensitive or out-of-workspace file".into(),
            ));
        }
        let Some(lang) = LanguageId::from_path(abs_path) else {
            return Ok(Vec::new());
        };
        let Some(client) = self.get_or_spawn(lang).await else {
            return Ok(Vec::new());
        };
        client
            .references(abs_path, line, character, max_results)
            .await
    }

    pub async fn hover(
        &self,
        abs_path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Option<String>, LspError> {
        if !self.is_safe_workspace_file(abs_path) {
            return Err(LspError::Blocked(
                "refusing LSP hover for sensitive or out-of-workspace file".into(),
            ));
        }
        let Some(lang) = LanguageId::from_path(abs_path) else {
            return Ok(None);
        };
        let Some(client) = self.get_or_spawn(lang).await else {
            return Ok(None);
        };
        client.hover(abs_path, line, character).await
    }

    pub async fn status_all(&self) -> Vec<LspServerStatus> {
        let mut out = Vec::new();
        let clients: Vec<Arc<LspClient>> =
            self.inner.servers.lock().await.values().cloned().collect();
        for c in clients {
            out.push(c.status().await);
        }
        for lang in self.inner.unavailable.lock().await.iter() {
            out.push(LspServerStatus {
                language: lang.as_str().to_string(),
                command: "(not found / failed)".to_string(),
                pid: None,
                open_files: 0,
                status: "unavailable".to_string(),
                idle_secs: 0,
            });
        }
        out.sort_by(|a, b| a.language.cmp(&b.language));
        out
    }

    /// Shuts down any servers idle longer than `idle_shutdown_secs`.
    pub async fn reap_idle_servers(&self) -> usize {
        if self.inner.config.idle_shutdown_secs == 0 {
            return 0;
        }
        let threshold = Duration::from_secs(self.inner.config.idle_shutdown_secs);
        let to_stop: Vec<(LanguageId, Arc<LspClient>)> = {
            let mut map = self.inner.servers.lock().await;
            let stale: Vec<LanguageId> = map
                .iter()
                .filter(|(_, c)| c.last_used_elapsed() >= threshold)
                .map(|(k, _)| *k)
                .collect();
            let mut removed = Vec::new();
            for lang in stale {
                if let Some(c) = map.remove(&lang) {
                    removed.push((lang, c));
                }
            }
            removed
        };
        let count = to_stop.len();
        for (_, client) in to_stop {
            client.shutdown().await;
        }
        count
    }

    pub async fn restart_all(&self) {
        self.shutdown_all().await;
        self.inner.unavailable.lock().await.clear();
    }

    pub async fn shutdown_all(&self) {
        let clients: Vec<Arc<LspClient>> = {
            let mut map = self.inner.servers.lock().await;
            map.drain().map(|(_, c)| c).collect()
        };
        for c in clients {
            c.shutdown().await;
        }
    }
}

fn resolve_server_command(
    lang: LanguageId,
    workspace_root: &Path,
    cfg: &LspConfig,
) -> Option<Vec<String>> {
    // 1. Explicit config override
    for alias in lang.config_aliases() {
        if let Some(ov) = cfg.servers.get(*alias)
            && !ov.command.is_empty()
        {
            return Some(ov.command.clone());
        }
    }

    // 2. Built-in per-language candidate discovery
    match lang {
        LanguageId::Rust => which_bin("rust-analyzer").map(|p| vec![p]),
        LanguageId::TypeScript => {
            let local = workspace_root
                .join("node_modules")
                .join(".bin")
                .join("typescript-language-server");
            if local.is_file() {
                return Some(vec![local.display().to_string(), "--stdio".to_string()]);
            }
            which_bin("typescript-language-server").map(|p| vec![p, "--stdio".to_string()])
        }
        LanguageId::Python => {
            if let Some(p) = which_bin("pyright-langserver") {
                Some(vec![p, "--stdio".to_string()])
            } else if let Some(p) = which_bin("basedpyright-langserver") {
                Some(vec![p, "--stdio".to_string()])
            } else {
                which_bin("ruff").map(|p| vec![p, "server".to_string()])
            }
        }
        LanguageId::Go => which_bin("gopls").map(|p| vec![p]),
        LanguageId::Cpp => {
            which_bin("clangd").map(|p| vec![p, "--background-index=false".to_string()])
        }
    }
}

fn which_bin(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

fn is_sensitive_filename(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name == ".env.example" || name == ".env.sample" || name == ".env.template" {
        return false;
    }
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name == ".netrc"
        || name == ".npmrc"
        || name == "credentials.json"
}
