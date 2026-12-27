use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Embedded WIT interface contract matching `athena:plugin/tool@0.1.0`.
pub const TOOL_WIT: &str = include_str!("../wit/tool.wit");

/// Metadata describing an Athena tool plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
    #[serde(default)]
    pub is_read_only: bool,
}

/// Host execution context passed into every tool invocation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostContext {
    pub workspace_root: String,
}

/// Structured output returned from a plugin tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginToolOutput {
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
}

impl PluginToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }
}

/// Minimal trait implemented by Rust tool plugin authors.
pub trait AthenaTool {
    fn spec(&self) -> ToolSpec;
    fn execute(&self, ctx: &HostContext, args: Value) -> Result<PluginToolOutput, String>;
}

/// Newline-delimited JSON-RPC request frame used by `native_rpc` and preview1 WASM tools.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Newline-delimited JSON-RPC response frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcResponse {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i32, message: impl Into<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct ExecuteParams {
    #[serde(default)]
    ctx: HostContext,
    #[serde(default)]
    args: Value,
}

/// Dispatches a single newline-delimited JSON-RPC line against `tool` and returns
/// the serialized JSON-RPC response line (without trailing newline).
pub fn handle_rpc_line<T: AthenaTool>(tool: &T, line: &str) -> String {
    let req: RpcRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => {
            let resp = RpcResponse::err(0, -32700, format!("invalid JSON-RPC request: {e}"));
            return serde_json::to_string(&resp).unwrap_or_else(|_| {
                r#"{"id":0,"error":{"code":-32700,"message":"parse error"}}"#.into()
            });
        }
    };

    let resp = match req.method.as_str() {
        "describe" => match serde_json::to_value(tool.spec()) {
            Ok(val) => RpcResponse::ok(req.id, val),
            Err(e) => RpcResponse::err(req.id, -32603, format!("failed to serialize spec: {e}")),
        },
        "execute" => {
            let params: ExecuteParams = if req.params.is_null() {
                ExecuteParams::default()
            } else {
                match serde_json::from_value(req.params) {
                    Ok(p) => p,
                    Err(e) => {
                        let resp = RpcResponse::err(
                            req.id,
                            -32602,
                            format!("invalid execute params: {e}"),
                        );
                        return serde_json::to_string(&resp).unwrap_or_else(|_| {
                            r#"{"id":0,"error":{"code":-32602,"message":"invalid params"}}"#.into()
                        });
                    }
                }
            };
            match tool.execute(&params.ctx, params.args) {
                Ok(out) => match serde_json::to_value(out) {
                    Ok(val) => RpcResponse::ok(req.id, val),
                    Err(e) => {
                        RpcResponse::err(req.id, -32603, format!("failed to serialize output: {e}"))
                    }
                },
                Err(msg) => RpcResponse::err(req.id, -32000, msg),
            }
        }
        other => RpcResponse::err(req.id, -32601, format!("unknown method `{other}`")),
    };

    serde_json::to_string(&resp).unwrap_or_else(|_| {
        json!({"id": req.id, "error": {"code": -32603, "message": "serialization failed"}})
            .to_string()
    })
}

/// Runs a newline-delimited JSON-RPC server on stdin/stdout for a native Rust tool binary.
pub fn serve_stdio<T: AthenaTool>(tool: &T) -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = handle_rpc_line(tool, trimmed);
        writeln!(writer, "{resp}")?;
        writer.flush()?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoTool;

    impl AthenaTool for EchoTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "echo".to_string(),
                description: "Echoes message".to_string(),
                schema: json!({ "type": "object", "properties": { "msg": { "type": "string" } } }),
                is_read_only: true,
            }
        }

        fn execute(&self, ctx: &HostContext, args: Value) -> Result<PluginToolOutput, String> {
            if args.get("fail").and_then(Value::as_bool) == Some(true) {
                return Err("forced failure".to_string());
            }
            let msg = args.get("msg").and_then(Value::as_str).unwrap_or("");
            Ok(PluginToolOutput::ok(format!(
                "{}:{msg}",
                ctx.workspace_root
            )))
        }
    }

    #[test]
    fn rpc_describe_and_execute_succeed() {
        let desc_raw = handle_rpc_line(&EchoTool, r#"{"id":1,"method":"describe","params":{}}"#);
        let desc: RpcResponse = serde_json::from_str(&desc_raw).expect("parse desc");
        assert_eq!(desc.id, 1);
        assert!(desc.error.is_none());
        let spec: ToolSpec = serde_json::from_value(desc.result.expect("result")).expect("spec");
        assert_eq!(spec.name, "echo");
        assert!(spec.is_read_only);

        let exec_raw = handle_rpc_line(
            &EchoTool,
            r#"{"id":2,"method":"execute","params":{"ctx":{"workspace_root":"/ws"},"args":{"msg":"hi"}}}"#,
        );
        let exec: RpcResponse = serde_json::from_str(&exec_raw).expect("parse exec");
        assert_eq!(exec.id, 2);
        let out: PluginToolOutput =
            serde_json::from_value(exec.result.expect("result")).expect("out");
        assert_eq!(out.content, "/ws:hi");
        assert!(!out.is_error);
    }

    #[test]
    fn rpc_handles_errors_unknown_method_and_invalid_json() {
        let fail_raw = handle_rpc_line(
            &EchoTool,
            r#"{"id":3,"method":"execute","params":{"ctx":{"workspace_root":"/ws"},"args":{"fail":true}}}"#,
        );
        let fail: RpcResponse = serde_json::from_str(&fail_raw).expect("parse fail");
        assert_eq!(fail.id, 3);
        assert_eq!(fail.error.expect("err").message, "forced failure");

        let unk_raw = handle_rpc_line(&EchoTool, r#"{"id":4,"method":"nope"}"#);
        let unk: RpcResponse = serde_json::from_str(&unk_raw).expect("parse unk");
        assert_eq!(unk.error.expect("err").code, -32601);

        let bad_raw = handle_rpc_line(&EchoTool, "{not json");
        let bad: RpcResponse = serde_json::from_str(&bad_raw).expect("parse bad");
        assert_eq!(bad.error.expect("err").code, -32700);
    }

    #[test]
    fn wit_contract_is_embedded() {
        assert!(TOOL_WIT.contains("package athena:plugin@0.1.0;"));
        assert!(TOOL_WIT.contains("interface tool"));
    }
}
