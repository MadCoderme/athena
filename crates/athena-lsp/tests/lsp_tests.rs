use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use athena_lsp::{DiagnosticSeverity, LanguageId, LspManagerHandle};
use athena_types::{LspConfig, LspServerOverride};

fn write_mock_lsp_script(dir: &std::path::Path, mode: &str) -> Vec<String> {
    let script = dir.join(format!("mock_lsp_{mode}.py"));
    let body = r#"import json, os, sys, time

MODE = sys.argv[1] if len(sys.argv) > 1 else "normal"
DOC_VERSIONS = {}

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode("ascii").split(":", 1)
        headers[k.strip().lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    body = sys.stdin.buffer.read(n)
    if len(body) < n:
        return None
    return json.loads(body.decode("utf-8"))

def send_msg(obj):
    raw = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii") + raw)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}

    if method == "initialize":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"textDocumentSync": 1}}})
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
    elif method == "textDocument/didOpen":
        td = params["textDocument"]
        uri = td["uri"]
        ver = td["version"]
        DOC_VERSIONS[uri] = ver
        if MODE == "stall":
            time.sleep(5)
            continue
        send_msg({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "diagnostics": [{
                    "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 12}},
                    "severity": 1,
                    "code": "TS2304",
                    "message": f"Cannot find name 'MISSING' (v{ver})"
                }]
            }
        })
    elif method == "textDocument/didChange":
        uri = params["textDocument"]["uri"]
        ver = params["textDocument"]["version"]
        DOC_VERSIONS[uri] = ver
        send_msg({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "diagnostics": [{
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                    "severity": 1,
                    "code": "TS2304",
                    "message": f"Updated diagnostic (v{ver})"
                }]
            }
        })
    elif method == "textDocument/definition":
        uri = params["textDocument"]["uri"]
        send_msg({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "uri": uri,
                "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 8}}
            }
        })
    elif method == "textDocument/references":
        uri = params["textDocument"]["uri"]
        send_msg({
            "jsonrpc": "2.0",
            "id": mid,
            "result": [
                {"uri": uri, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}},
                {"uri": uri, "range": {"start": {"line": 3, "character": 4}, "end": {"line": 3, "character": 7}}}
            ]
        })
    elif method == "textDocument/hover":
        send_msg({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "contents": {"kind": "markdown", "value": "```ts\nfunction greet(name: string): string\n```"}
            }
        })
"#;
    std::fs::write(&script, body).expect("write mock lsp");
    vec![
        "python3".to_string(),
        script.display().to_string(),
        mode.to_string(),
    ]
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn lsp_lazy_lifecycle_didopen_didchange_semantic_queries_and_shutdown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ts_file = dir.path().join("app.ts");
    let txt_file = dir.path().join("notes.txt");
    let env_file = dir.path().join(".env");
    std::fs::write(&ts_file, "const a = 1;\nfunction greet() {}\nMISSING;\n").unwrap();
    std::fs::write(&txt_file, "hello").unwrap();
    std::fs::write(&env_file, "SECRET=123").unwrap();

    let mut servers = BTreeMap::new();
    servers.insert(
        "typescript".to_string(),
        LspServerOverride {
            command: write_mock_lsp_script(dir.path(), "normal"),
        },
    );
    servers.insert(
        "rust".to_string(),
        LspServerOverride {
            command: vec!["/nonexistent/mock-rust-analyzer".to_string()],
        },
    );

    let cfg = LspConfig {
        enabled: true,
        inline_diagnostics: true,
        diagnostic_timeout_ms: 1_500,
        idle_shutdown_secs: 60,
        max_inline_diagnostics: 10,
        servers,
    };
    let mgr = LspManagerHandle::new(dir.path().to_path_buf(), cfg);

    // Init spawns 0 servers.
    assert!(mgr.status_all().await.is_empty());

    // Unsupported extension (.txt) spawns 0 servers.
    assert!(
        mgr.notify_and_format_inline_diagnostics(&txt_file, "hello")
            .await
            .is_none()
    );
    assert!(mgr.status_all().await.is_empty());

    // Sensitive file (.env) is refused before touching any LSP server.
    assert!(
        mgr.notify_and_format_inline_diagnostics(&env_file, "SECRET=123")
            .await
            .is_none()
    );
    assert!(mgr.diagnostics(Some(&env_file), None).await.is_err());
    assert!(mgr.status_all().await.is_empty());

    // First .ts edit lazily spawns ONLY TypeScript server and receives didOpen diagnostics.
    let first = mgr
        .notify_and_format_inline_diagnostics(&ts_file, "const x = MISSING;")
        .await
        .expect("expected inline diag");
    assert!(
        first.contains("LSP diagnostics (1 error):"),
        "got:\n{first}"
    );
    assert!(
        first.contains("app.ts:3:5 error TS2304: Cannot find name 'MISSING' (v1)"),
        "got:\n{first}"
    );

    let statuses = mgr.status_all().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].language, "typescript");
    let pid = statuses[0].pid.expect("pid");

    // Second .ts edit reuses exact same PID and sends didChange (version 2).
    let second = mgr
        .notify_and_format_inline_diagnostics(&ts_file, "const y = MISSING;")
        .await
        .expect("expected inline diag v2");
    assert!(second.contains("Updated diagnostic (v2)"), "got:\n{second}");
    assert_eq!(mgr.status_all().await[0].pid, Some(pid));

    // Semantic queries work accurately.
    let diags = mgr
        .diagnostics(None, Some(DiagnosticSeverity::Error))
        .await
        .expect("diags");
    assert_eq!(diags.len(), 1);
    let defs = mgr.definition(&ts_file, 1, 1).await.expect("def");
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].line, 2);
    let refs = mgr.references(&ts_file, 1, 1, 30).await.expect("refs");
    assert_eq!(refs.len(), 2);
    let hover = mgr
        .hover(&ts_file, 2, 10)
        .await
        .expect("hover")
        .expect("some");
    assert!(hover.contains("function greet"), "got: {hover}");

    // Missing Rust binary caches `unavailable` cleanly without error/hang.
    assert!(mgr.get_or_spawn(LanguageId::Rust).await.is_none());
    assert!(
        mgr.status_all()
            .await
            .iter()
            .any(|s| s.language == "rust" && s.status == "unavailable")
    );

    // Shutdown cleanly kills the child process group (no orphan PID).
    mgr.shutdown_all().await;
    #[cfg(unix)]
    {
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!pid_alive(pid), "orphan LSP PID {pid} still alive!");
    }
}

#[tokio::test]
async fn lsp_diagnostic_timeout_and_idle_reaper_work_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ts_file = dir.path().join("slow.ts");
    std::fs::write(&ts_file, "const a = 1;").unwrap();

    let mut servers = BTreeMap::new();
    servers.insert(
        "typescript".to_string(),
        LspServerOverride {
            command: write_mock_lsp_script(dir.path(), "stall"),
        },
    );
    let cfg = LspConfig {
        enabled: true,
        inline_diagnostics: true,
        diagnostic_timeout_ms: 200,
        idle_shutdown_secs: 1,
        max_inline_diagnostics: 5,
        servers,
    };
    let mgr = LspManagerHandle::new(dir.path().to_path_buf(), cfg);

    let t0 = Instant::now();
    let res = mgr
        .notify_and_format_inline_diagnostics(&ts_file, "const a = 2;")
        .await;
    assert!(res.is_none());
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "timeout not respected ({:?})",
        t0.elapsed()
    );

    let pid = mgr.status_all().await[0].pid.expect("pid");
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    let reaped = mgr.reap_idle_servers().await;
    // Either our explicit reap caught it or the background reaper already did.
    assert!(reaped <= 1);
    #[cfg(unix)]
    {
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!pid_alive(pid), "idle LSP PID {pid} was not reaped!");
    }
}
