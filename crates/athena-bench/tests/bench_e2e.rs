use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use athena_types::MapSecretResolver;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_fixing_mock_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let call_counter = Arc::new(AtomicUsize::new(0));

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let cnt = Arc::clone(&call_counter);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let mut total = 0;
                loop {
                    match socket.read(&mut buf[total..]).await {
                        Ok(0) => break,
                        Ok(n) => {
                            total += n;
                            let req_str = String::from_utf8_lossy(&buf[..total]);
                            if let Some(header_end) = req_str.find("\r\n\r\n") {
                                let content_len = req_str[..header_end]
                                    .lines()
                                    .find_map(|l| {
                                        let lower = l.to_lowercase();
                                        lower
                                            .strip_prefix("content-length:")
                                            .and_then(|v| v.trim().parse::<usize>().ok())
                                    })
                                    .unwrap_or(0);
                                if total >= header_end + 4 + content_len {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let raw = String::from_utf8_lossy(&buf[..total]);
                let body_str = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                let parsed: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);

                let has_tool_result = parsed
                    .get("messages")
                    .and_then(Value::as_array)
                    .is_some_and(|msgs| {
                        msgs.iter()
                            .any(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
                    });
                let full_text = body_str.to_string();
                let is_scout = full_text.contains("Athena Scout");

                let sse = if is_scout || has_tool_result {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Done.\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":20,\"prompt_tokens_details\":{\"cached_tokens\":800}}}\n\n",
                        "data: [DONE]\n\n"
                    )
                    .to_string()
                } else {
                    let call_id = format!("call_{}", cnt.fetch_add(1, Ordering::SeqCst));
                    let args =
                        if full_text.contains("rust_adder") || full_text.contains("src/lib.rs") {
                            json!({
                                "path": "src/lib.rs",
                                "old_str": "a - b",
                                "new_str": "a + b"
                            })
                        } else if full_text.contains("parser.py") {
                            json!({
                                "path": "parser.py",
                                "old_str": "return raw.split(\",\")",
                                "new_str": "return [item.strip() for item in raw.split(\",\")]"
                            })
                        } else {
                            json!({
                                "path": "formatter.mjs",
                                "old_str": "return tag.toUpperCase();",
                                "new_str": "return tag.trim().toLowerCase();"
                            })
                        };
                    let args_str = serde_json::to_string(&args).expect("args");
                    let frame1 = json!({
                        "choices": [{
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": call_id,
                                    "function": {
                                        "name": "edit_file",
                                        "arguments": args_str
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    });
                    let frame2 = json!({
                        "choices": [],
                        "usage": {
                            "prompt_tokens": 2000,
                            "completion_tokens": 60,
                            "prompt_tokens_details": { "cached_tokens": 1500 }
                        }
                    });
                    format!("data: {frame1}\n\ndata: {frame2}\n\ndata: [DONE]\n\n")
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    format!("http://{addr}")
}

#[tokio::test]
async fn bench_suite_passes_rust_python_and_ts_fixtures() {
    let url = spawn_fixing_mock_server().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let matrix_path = temp.path().join("matrix.toml");
    let matrix_toml = format!(
        r#"
[[configs]]
name = "hybrid"
[configs.workspace]
backend = "git_worktree"
max_task_cost_usd = 1.50
baseline_model = "anthropic/claude-opus"
[configs.models.scout]
provider = "ollama"
model = "qwen2.5-coder:3b"
base_url = "{url}"
[configs.models.coder]
provider = "openai-compat"
model = "gpt-5-mini"
base_url = "{url}"
api_key_env = "MOCK_KEY"

[[configs]]
name = "baseline-single"
[configs.workspace]
backend = "git_worktree"
max_task_cost_usd = 1.50
baseline_model = "anthropic/claude-opus"
[configs.models.coder]
provider = "openai-compat"
model = "claude-opus-4-8"
base_url = "{url}"
api_key_env = "MOCK_KEY"
"#
    );
    std::fs::write(&matrix_path, matrix_toml).expect("write matrix");

    let suite_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("bench");
    let secrets = MapSecretResolver::new([("MOCK_KEY", "sk-mock")]);

    let report = athena_bench::run_suite(&suite_dir, &matrix_path, &secrets)
        .await
        .expect("run_suite");

    let md = report.to_markdown();
    assert!(md.contains("Pass Rate"));
    assert!(md.contains("Median Time"));
    assert!(md.contains("Cache Hit %"));
    assert!(md.contains("Total Cost"));
    assert!(md.contains("% Saved"));
    assert!(md.contains("3/3 (100%)"), "unexpected report:\n{md}");
    assert_eq!(report.summaries.len(), 2);
    assert!(report.summaries[0].avg_cache_hit_pct > 70.0);
    assert!(report.summaries[0].avg_saved_pct > 80.0);
}
