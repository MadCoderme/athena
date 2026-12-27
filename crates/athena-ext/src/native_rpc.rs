use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use athena_plugin_sdk::{RpcResponse, ToolSpec};
use athena_tools::{ToolContext, ToolError, ToolOutput, ToolPlugin};
use athena_types::{ExtensionPermissions, ExtensionToolSpec};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::importer::safe_subpath;

/// Tool adapter invoking a compiled Rust binary speaking `athena_plugin_sdk::serve_stdio`
/// over newline-delimited JSON-RPC stdio.
pub struct NativeRpcToolPlugin {
    name: String,
    description: String,
    schema: Value,
    read_only: bool,
    binary_path: PathBuf,
    permissions: ExtensionPermissions,
    described: OnceLock<ToolSpec>,
}

impl NativeRpcToolPlugin {
    pub fn new(
        ext_root: &Path,
        spec: &ExtensionToolSpec,
        permissions: ExtensionPermissions,
    ) -> Result<Self, crate::ExtError> {
        let binary_path = safe_subpath(ext_root, &spec.entry)?;
        let default_schema = spec.schema.clone().unwrap_or_else(|| {
            json!({
                "type": "object",
                "properties": {}
            })
        });
        let description = spec
            .description
            .clone()
            .unwrap_or_else(|| format!("Native RPC extension tool `{}`", spec.name));
        Ok(Self {
            name: spec.name.clone(),
            description,
            schema: default_schema,
            read_only: spec.read_only,
            binary_path,
            permissions,
            described: OnceLock::new(),
        })
    }

    /// Queries `describe` once from the child binary (with 5s timeout) and caches metadata.
    pub async fn refresh_describe(&self) -> Result<ToolSpec, ToolError> {
        if let Some(cached) = self.described.get() {
            return Ok(cached.clone());
        }
        let resp = self
            .call_rpc(
                json!({ "id": 1, "method": "describe", "params": {} }),
                Duration::from_secs(5),
            )
            .await?;
        let val = resp
            .result
            .ok_or_else(|| ToolError::Failed("native_rpc describe returned no result".into()))?;
        let spec: ToolSpec = serde_json::from_value(val)
            .map_err(|e| ToolError::Failed(format!("invalid native_rpc describe response: {e}")))?;
        let _ = self.described.set(spec.clone());
        Ok(spec)
    }

    async fn call_rpc(&self, request: Value, timeout: Duration) -> Result<RpcResponse, ToolError> {
        if !self.binary_path.is_file() {
            return Err(ToolError::Failed(format!(
                "native_rpc tool binary not found: `{}`",
                self.binary_path.display()
            )));
        }

        let mut cmd = Command::new(&self.binary_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Least-privilege env scrubbing: expose ONLY minimal runtime vars + explicitly granted env keys.
        cmd.env_clear();
        for safe_key in ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"] {
            if let Ok(val) = std::env::var(safe_key) {
                cmd.env(safe_key, val);
            }
        }
        for allowed in &self.permissions.env {
            if let Ok(val) = std::env::var(allowed) {
                cmd.env(allowed, val);
            }
        }

        let mut child = cmd.spawn().map_err(|e| {
            ToolError::Failed(format!(
                "failed to spawn native_rpc tool `{}`: {e}",
                self.name
            ))
        })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ToolError::Failed("native_rpc stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::Failed("native_rpc stdout unavailable".into()))?;

        let payload = format!("{request}\n");
        let io_fut = async {
            stdin.write_all(payload.as_bytes()).await?;
            stdin.flush().await?;
            drop(stdin);
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let n = reader.read_line(&mut line).await?;
            let _ = child.wait().await;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "native_rpc tool exited without response",
                ));
            }
            Ok(line)
        };

        let line = match tokio::time::timeout(timeout, io_fut).await {
            Ok(Ok(l)) => l,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                return Err(ToolError::Failed(format!(
                    "native_rpc tool `{}` I/O error: {e}",
                    self.name
                )));
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err(ToolError::Failed(format!(
                    "native_rpc tool `{}` timed out after {}s",
                    self.name,
                    timeout.as_secs()
                )));
            }
        };

        let resp: RpcResponse = serde_json::from_str(line.trim()).map_err(|e| {
            ToolError::Failed(format!(
                "native_rpc tool `{}` returned invalid JSON-RPC: {e}",
                self.name
            ))
        })?;
        if let Some(err) = resp.error {
            return Err(ToolError::Failed(format!(
                "native_rpc tool `{}` error ({}): {}",
                self.name, err.code, err.message
            )));
        }
        Ok(resp)
    }
}

#[async_trait]
impl ToolPlugin for NativeRpcToolPlugin {
    fn name(&self) -> &str {
        self.described
            .get()
            .map(|s| s.name.as_str())
            .unwrap_or(&self.name)
    }

    fn description(&self) -> &str {
        self.described
            .get()
            .map(|s| s.description.as_str())
            .unwrap_or(&self.description)
    }

    fn schema(&self) -> Value {
        self.described
            .get()
            .map(|s| s.schema.clone())
            .unwrap_or_else(|| self.schema.clone())
    }

    fn is_read_only(&self) -> bool {
        self.described
            .get()
            .map(|s| s.is_read_only)
            .unwrap_or(self.read_only)
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        let req = json!({
            "id": 2,
            "method": "execute",
            "params": {
                "ctx": { "workspace_root": ctx.runtime.root().display().to_string() },
                "args": args
            }
        });
        let resp = self.call_rpc(req, Duration::from_secs(30)).await?;
        let val = resp
            .result
            .ok_or_else(|| ToolError::Failed("native_rpc execute returned no result".into()))?;
        let out: athena_plugin_sdk::PluginToolOutput = serde_json::from_value(val)
            .map_err(|e| ToolError::Failed(format!("invalid native_rpc output: {e}")))?;
        if out.is_error {
            Ok(ToolOutput::err(out.content))
        } else {
            Ok(ToolOutput::ok(out.content))
        }
    }
}

pub fn into_arc(plugin: NativeRpcToolPlugin) -> Arc<dyn ToolPlugin> {
    Arc::new(plugin)
}
