use std::path::{Path, PathBuf};

use async_trait::async_trait;
use athena_tools::{ToolContext, ToolError, ToolOutput, ToolPlugin};
use athena_types::{ExtensionPermissions, ExtensionToolSpec};
use serde_json::{Value, json};

use crate::importer::safe_subpath;

#[cfg(feature = "wasm-plugins")]
static WASM_ENGINE: std::sync::OnceLock<Result<wasmtime::Engine, String>> =
    std::sync::OnceLock::new();

/// Returns `true` only after a `.wasm` tool has actually been loaded/executed.
/// Guarantees zero `wasmtime` initialization cost on `athena --help` or non-WASM runs.
pub fn is_wasm_engine_initialized() -> bool {
    #[cfg(feature = "wasm-plugins")]
    {
        WASM_ENGINE.get().is_some()
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        false
    }
}

#[cfg(feature = "wasm-plugins")]
fn get_engine() -> Result<&'static wasmtime::Engine, ToolError> {
    let res = WASM_ENGINE.get_or_init(|| {
        let mut cfg = wasmtime::Config::new();
        cfg.wasm_component_model(true);
        wasmtime::Engine::new(&cfg).map_err(|e| e.to_string())
    });
    res.as_ref().map_err(|e| ToolError::Failed(e.clone()))
}

#[cfg(feature = "wasm-plugins")]
mod bindings {
    wasmtime::component::bindgen!({
        path: "../athena-plugin-sdk/wit",
        world: "tool-plugin",
        async: false,
    });
}

/// Sandboxed WebAssembly tool plugin supporting both:
/// - Component Model `.wasm` (`wasm32-wasip2`, `athena:plugin/tool@0.1.0`)
/// - Core WASI Preview 1 `.wasm` (JSON-RPC over in-memory stdin/stdout pipes)
///
/// WASI capabilities are strictly default-deny and derived ONLY from `[permissions]`
/// declared in `athena-ext.toml`.
pub struct WasmToolPlugin {
    name: String,
    description: String,
    schema: Value,
    read_only: bool,
    wasm_path: PathBuf,
    permissions: ExtensionPermissions,
}

impl WasmToolPlugin {
    pub fn new(
        ext_root: &Path,
        spec: &ExtensionToolSpec,
        permissions: ExtensionPermissions,
    ) -> Result<Self, crate::ExtError> {
        let wasm_path = safe_subpath(ext_root, &spec.entry)?;
        Ok(Self {
            name: spec.name.clone(),
            description: spec
                .description
                .clone()
                .unwrap_or_else(|| format!("Sandboxed WASM extension tool `{}`", spec.name)),
            schema: spec
                .schema
                .clone()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            read_only: spec.read_only,
            wasm_path,
            permissions,
        })
    }

    /// Invokes `describe` inside the WASM plugin (initializes `wasmtime` lazily on first call).
    pub async fn describe_wasm(&self, workspace_root: &Path) -> Result<ToolOutput, ToolError> {
        #[cfg(feature = "wasm-plugins")]
        {
            let path = self.wasm_path.clone();
            let perms = self.permissions.clone();
            let ws = workspace_root.to_path_buf();
            tokio::task::spawn_blocking(move || run_wasm_describe(&path, &ws, &perms))
                .await
                .map_err(|e| ToolError::Failed(format!("wasm task panicked: {e}")))?
        }
        #[cfg(not(feature = "wasm-plugins"))]
        {
            let _ = workspace_root;
            Err(ToolError::Failed(
                "WASM plugins require building athena-ext with --features wasm-plugins".into(),
            ))
        }
    }
}

#[async_trait]
impl ToolPlugin for WasmToolPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    async fn execute(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput, ToolError> {
        #[cfg(feature = "wasm-plugins")]
        {
            let path = self.wasm_path.clone();
            let perms = self.permissions.clone();
            let ws = ctx.runtime.root().to_path_buf();
            let args_json = args.to_string();
            tokio::task::spawn_blocking(move || run_wasm_execute(&path, &ws, &perms, &args_json))
                .await
                .map_err(|e| ToolError::Failed(format!("wasm task panicked: {e}")))?
        }
        #[cfg(not(feature = "wasm-plugins"))]
        {
            let _ = (ctx, args);
            Err(ToolError::Failed(
                "WASM plugins require building athena-ext with --features wasm-plugins".into(),
            ))
        }
    }
}

#[cfg(feature = "wasm-plugins")]
struct HostState {
    wasi: wasmtime_wasi::WasiCtx,
    preview1: wasmtime_wasi::preview1::WasiP1Ctx,
    table: wasmtime::component::ResourceTable,
}

#[cfg(feature = "wasm-plugins")]
impl wasmtime_wasi::WasiView for HostState {
    fn ctx(&mut self) -> &mut wasmtime_wasi::WasiCtx {
        &mut self.wasi
    }
    fn table(&mut self) -> &mut wasmtime::component::ResourceTable {
        &mut self.table
    }
}

#[cfg(feature = "wasm-plugins")]
fn build_wasi_builder(
    workspace_root: &Path,
    permissions: &ExtensionPermissions,
) -> Result<wasmtime_wasi::WasiCtxBuilder, ToolError> {
    let mut builder = wasmtime_wasi::WasiCtxBuilder::new();
    // Default-deny: NO inherit_stdio, NO inherit_env, NO inherit_network, NO preopened host dirs.
    for perm in &permissions.filesystem {
        if let Some(target) = perm.strip_prefix("read:") {
            let dir = resolve_perm_dir(workspace_root, target)?;
            if dir.is_dir() {
                builder
                    .preopened_dir(
                        &dir,
                        ".",
                        wasmtime_wasi::DirPerms::READ,
                        wasmtime_wasi::FilePerms::READ,
                    )
                    .map_err(|e| ToolError::Failed(format!("failed to preopen read dir: {e}")))?;
            }
        } else if let Some(target) = perm.strip_prefix("write:") {
            let dir = resolve_perm_dir(workspace_root, target)?;
            if dir.is_dir() {
                builder
                    .preopened_dir(
                        &dir,
                        ".",
                        wasmtime_wasi::DirPerms::all(),
                        wasmtime_wasi::FilePerms::all(),
                    )
                    .map_err(|e| ToolError::Failed(format!("failed to preopen write dir: {e}")))?;
            }
        }
    }

    for key in &permissions.env {
        if let Ok(val) = std::env::var(key) {
            builder.env(key, val);
        }
    }

    Ok(builder)
}

#[cfg(feature = "wasm-plugins")]
fn resolve_perm_dir(workspace_root: &Path, target: &str) -> Result<PathBuf, ToolError> {
    if target == "workspace" || target == "." {
        return Ok(workspace_root.to_path_buf());
    }
    athena_tools::resolve_safe_path(workspace_root, target)
}

#[cfg(feature = "wasm-plugins")]
fn is_component_binary(bytes: &[u8]) -> bool {
    // WebAssembly Component Model preamble: \0asm + version 0x0d 0x00 0x01 0x00
    bytes.len() >= 8 && &bytes[0..4] == b"\0asm" && &bytes[4..8] == b"\x0d\x00\x01\x00"
}

#[cfg(feature = "wasm-plugins")]
fn run_wasm_describe(
    wasm_path: &Path,
    workspace_root: &Path,
    permissions: &ExtensionPermissions,
) -> Result<ToolOutput, ToolError> {
    let bytes = std::fs::read(wasm_path).map_err(|e| {
        ToolError::Failed(format!(
            "failed to read wasm plugin `{}`: {e}",
            wasm_path.display()
        ))
    })?;
    let engine = get_engine()?;

    if is_component_binary(&bytes) {
        let component = wasmtime::component::Component::from_binary(engine, &bytes)
            .map_err(|e| ToolError::Failed(format!("invalid wasm component: {e}")))?;
        let mut linker = wasmtime::component::Linker::new(engine);
        wasmtime_wasi::add_to_linker_sync(&mut linker)
            .map_err(|e| ToolError::Failed(format!("wasi linker error: {e}")))?;

        let wasi = build_wasi_builder(workspace_root, permissions)?.build();
        let preview1 = build_wasi_builder(workspace_root, permissions)?.build_p1();
        let mut store = wasmtime::Store::new(
            engine,
            HostState {
                wasi,
                preview1,
                table: wasmtime::component::ResourceTable::new(),
            },
        );
        let instance = bindings::ToolPlugin::instantiate(&mut store, &component, &linker)
            .map_err(|e| ToolError::Failed(format!("wasm component instantiate failed: {e}")))?;
        let spec = instance
            .athena_plugin_tool()
            .call_describe(&mut store)
            .map_err(|e| ToolError::Failed(format!("wasm describe failed: {e}")))?;
        Ok(ToolOutput::ok(
            json!({
                "name": spec.name,
                "description": spec.description,
                "schema_json": spec.schema_json,
                "is_read_only": spec.is_read_only,
            })
            .to_string(),
        ))
    } else {
        let req = r#"{"id":1,"method":"describe","params":{}}"#;
        run_preview1_module(engine, &bytes, workspace_root, permissions, req)
    }
}

#[cfg(feature = "wasm-plugins")]
fn run_wasm_execute(
    wasm_path: &Path,
    workspace_root: &Path,
    permissions: &ExtensionPermissions,
    args_json: &str,
) -> Result<ToolOutput, ToolError> {
    let bytes = std::fs::read(wasm_path).map_err(|e| {
        ToolError::Failed(format!(
            "failed to read wasm plugin `{}`: {e}",
            wasm_path.display()
        ))
    })?;
    let engine = get_engine()?;

    if is_component_binary(&bytes) {
        let component = wasmtime::component::Component::from_binary(engine, &bytes)
            .map_err(|e| ToolError::Failed(format!("invalid wasm component: {e}")))?;
        let mut linker = wasmtime::component::Linker::new(engine);
        wasmtime_wasi::add_to_linker_sync(&mut linker)
            .map_err(|e| ToolError::Failed(format!("wasi linker error: {e}")))?;

        let wasi = build_wasi_builder(workspace_root, permissions)?.build();
        let preview1 = build_wasi_builder(workspace_root, permissions)?.build_p1();
        let mut store = wasmtime::Store::new(
            engine,
            HostState {
                wasi,
                preview1,
                table: wasmtime::component::ResourceTable::new(),
            },
        );
        let instance = bindings::ToolPlugin::instantiate(&mut store, &component, &linker)
            .map_err(|e| ToolError::Failed(format!("wasm component instantiate failed: {e}")))?;
        let host_ctx = bindings::exports::athena::plugin::tool::HostContext {
            workspace_root: workspace_root.display().to_string(),
        };
        let res = instance
            .athena_plugin_tool()
            .call_execute(&mut store, &host_ctx, args_json)
            .map_err(|e| ToolError::Failed(format!("wasm execute trap: {e}")))?;
        match res {
            Ok(out) => {
                if out.is_error {
                    Ok(ToolOutput::err(out.content))
                } else {
                    Ok(ToolOutput::ok(out.content))
                }
            }
            Err(msg) => Ok(ToolOutput::err(msg)),
        }
    } else {
        let req = json!({
            "id": 2,
            "method": "execute",
            "params": {
                "ctx": { "workspace_root": workspace_root.display().to_string() },
                "args": serde_json::from_str::<Value>(args_json).unwrap_or(Value::Null),
            }
        })
        .to_string();
        run_preview1_module(engine, &bytes, workspace_root, permissions, &req)
    }
}

#[cfg(feature = "wasm-plugins")]
fn run_preview1_module(
    engine: &wasmtime::Engine,
    bytes: &[u8],
    workspace_root: &Path,
    permissions: &ExtensionPermissions,
    stdin_payload: &str,
) -> Result<ToolOutput, ToolError> {
    let module = wasmtime::Module::from_binary(engine, bytes)
        .map_err(|e| ToolError::Failed(format!("invalid wasm module: {e}")))?;
    let mut linker: wasmtime::Linker<HostState> = wasmtime::Linker::new(engine);
    wasmtime_wasi::preview1::add_to_linker_sync(&mut linker, |s| &mut s.preview1)
        .map_err(|e| ToolError::Failed(format!("wasi preview1 linker error: {e}")))?;

    let stdout_pipe = wasmtime_wasi::pipe::MemoryOutputPipe::new(64 * 1024);
    let stderr_pipe = wasmtime_wasi::pipe::MemoryOutputPipe::new(16 * 1024);

    let wasi = build_wasi_builder(workspace_root, permissions)?.build();
    let mut p1_builder = build_wasi_builder(workspace_root, permissions)?;
    p1_builder.stdin(wasmtime_wasi::pipe::MemoryInputPipe::new(format!(
        "{stdin_payload}\n"
    )));
    p1_builder.stdout(stdout_pipe.clone());
    p1_builder.stderr(stderr_pipe.clone());
    let preview1 = p1_builder.build_p1();

    let mut store = wasmtime::Store::new(
        engine,
        HostState {
            wasi,
            preview1,
            table: wasmtime::component::ResourceTable::new(),
        },
    );
    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(|e| ToolError::Failed(format!("wasm instantiate failed: {e}")))?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|e| ToolError::Failed(format!("wasm module missing _start: {e}")))?;

    let call_res = start.call(&mut store, ());
    let stdout_text = String::from_utf8_lossy(&stdout_pipe.contents())
        .trim()
        .to_string();
    let stderr_text = String::from_utf8_lossy(&stderr_pipe.contents())
        .trim()
        .to_string();

    if let Err(trap) = call_res {
        let msg = if stderr_text.is_empty() {
            format!("wasm execution trapped: {trap}")
        } else {
            format!("wasm execution trapped: {trap}\n{stderr_text}")
        };
        return Ok(ToolOutput::err(msg));
    }

    if stdout_text.is_empty() {
        return Ok(ToolOutput::ok(stderr_text));
    }
    if let Ok(resp) = serde_json::from_str::<athena_plugin_sdk::RpcResponse>(&stdout_text) {
        if let Some(err) = resp.error {
            return Ok(ToolOutput::err(err.message));
        }
        if let Some(val) = resp.result
            && let Ok(out) = serde_json::from_value::<athena_plugin_sdk::PluginToolOutput>(val)
        {
            return if out.is_error {
                Ok(ToolOutput::err(out.content))
            } else {
                Ok(ToolOutput::ok(out.content))
            };
        }
    }
    Ok(ToolOutput::ok(stdout_text))
}
