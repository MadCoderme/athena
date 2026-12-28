use athena_browser::{
    BrowserSessionHandle, build_ax_snapshot, discover_chromium_binary,
    downscale_factor_for_max_edge, html_to_markdown, is_localhost_url, parse_png_dimensions,
    validate_fetch_url, web_fetch, wrap_untrusted_web_content,
};
use athena_types::BrowserConfig;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn html_to_markdown_strips_noise_and_frames_untrusted_content() {
    let raw = r#"
    <!DOCTYPE html>
    <html>
      <head>
        <style>body { color: red; }</style>
        <script>alert('xss')</script>
      </head>
      <body>
        <nav><a href="/home">Home</a> | <a href="/about">About</a></nav>
        <svg><path d="M0 0"/></svg>
        <main>
          <h1>Docs Title</h1>
          <p>Read the <a href="https://example.com/guide">Guide</a> &amp; run <code>cargo test</code>.</p>
          <ul><li>First item</li><li>Second item</li></ul>
        </main>
        <footer>Copyright 2026</footer>
      </body>
    </html>
    "#;
    let md = html_to_markdown(raw);
    assert!(md.contains("# Docs Title"), "got:\n{md}");
    assert!(
        md.contains("[Guide](https://example.com/guide)"),
        "got:\n{md}"
    );
    assert!(md.contains("`cargo test`"), "got:\n{md}");
    assert!(md.contains("- First item"), "got:\n{md}");
    assert!(!md.contains("alert("), "script leaked:\n{md}");
    assert!(!md.contains("color: red"), "style leaked:\n{md}");
    assert!(!md.contains("Home"), "nav leaked:\n{md}");
    assert!(!md.contains("Copyright"), "footer leaked:\n{md}");
    assert!(!md.contains("M0 0"), "svg leaked:\n{md}");

    let framed = wrap_untrusted_web_content("https://example.com/docs", &md);
    assert!(framed.starts_with("<untrusted_web_content source=\"https://example.com/docs\">"));
    assert!(framed.ends_with("</untrusted_web_content>"));
}

#[test]
fn ssrf_filter_blocks_schemes_private_and_metadata_ips_allows_localhost_and_public() {
    for blocked in [
        "file:///etc/passwd",
        "ftp://example.com/file",
        "chrome://settings",
        "http://169.254.169.254/latest/meta-data/",
        "http://192.168.1.1/",
        "http://10.0.0.5:8080/internal",
        "http://172.16.0.1/",
        "http://metadata.google.internal/",
    ] {
        assert!(
            validate_fetch_url(blocked, &[]).is_err(),
            "expected SSRF block for {blocked}"
        );
    }

    assert!(validate_fetch_url("http://127.0.0.1:3000/health", &[]).is_ok());
    assert!(validate_fetch_url("http://localhost:5173/", &[]).is_ok());
    assert!(validate_fetch_url("https://example.com/docs", &[]).is_ok());
    assert!(validate_fetch_url("http://192.168.1.10/", &["192.168.1.10".into()]).is_ok());

    assert!(is_localhost_url("http://localhost:3000"));
    assert!(is_localhost_url("http://127.0.0.1:8080/app"));
    assert!(!is_localhost_url("https://example.com"));
}

#[tokio::test]
async fn web_fetch_converts_html_and_spills_large_body_to_blob() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let long_para = "Rust async web tooling works smoothly. ".repeat(40);
    let html_body = format!(
        "<html><body><script>bad()</script><h1>Local Test</h1><p>{long_para}</p></body></html>"
    );

    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html_body}",
                html_body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("http://127.0.0.1:{}/", addr.port());
    let out = web_fetch(&url, 300, &BrowserConfig::default(), Some(dir.path()))
        .await
        .expect("web_fetch");

    assert_eq!(out.status, 200);
    assert!(out.truncated);
    let blob_id = out.blob_id.expect("expected blob id");
    assert!(
        out.content
            .contains("<untrusted_web_content source=\"http://127.0.0.1:")
    );
    assert!(out.content.contains("# Local Test"));
    assert!(!out.content.contains("bad()"));
    assert!(out.content.contains(&format!("blob:{blob_id}")));
    let saved = std::fs::read_to_string(dir.path().join(format!("{blob_id}.txt"))).expect("blob");
    assert!(saved.len() > 800);
}

#[test]
fn ax_tree_snapshot_assigns_compact_stable_refs() {
    let mut nodes = vec![
        json!({
            "nodeId": "1",
            "ignored": false,
            "role": { "value": "RootWebArea" },
            "name": { "value": "Login" }
        }),
        json!({
            "nodeId": "2",
            "ignored": true,
            "role": { "value": "generic" },
            "name": { "value": "hidden wrapper" }
        }),
        json!({
            "nodeId": "3",
            "backendDOMNodeId": 101,
            "ignored": false,
            "role": { "value": "textbox" },
            "name": { "value": "Email" },
            "value": { "value": "" }
        }),
        json!({
            "nodeId": "4",
            "backendDOMNodeId": 202,
            "ignored": false,
            "role": { "value": "button" },
            "name": { "value": "Submit" }
        }),
        json!({
            "nodeId": "5",
            "ignored": false,
            "role": { "value": "heading" },
            "name": { "value": "Welcome Back" }
        }),
    ];
    // Pad with ignored noise nodes to verify dramatic compaction ratio.
    for i in 6..120 {
        nodes.push(json!({
            "nodeId": i.to_string(),
            "ignored": true,
            "role": { "value": "generic" },
            "name": { "value": "layout div noise padding padding padding" }
        }));
    }
    let raw = json!({ "nodes": nodes });
    let raw_len = raw.to_string().len();

    let snap = build_ax_snapshot(&raw, 80);
    assert_eq!(snap.elements.len(), 2);
    assert_eq!(snap.elements[0].ref_id, "e1");
    assert_eq!(snap.elements[0].backend_dom_node_id, 101);
    assert_eq!(snap.elements[1].ref_id, "e2");
    assert_eq!(snap.elements[1].backend_dom_node_id, 202);
    assert!(
        snap.formatted.contains("[e1] textbox \"Email\" value=\"\""),
        "{}",
        snap.formatted
    );
    assert!(
        snap.formatted.contains("[e2] button \"Submit\""),
        "{}",
        snap.formatted
    );
    assert!(
        snap.formatted.contains("## Welcome Back"),
        "{}",
        snap.formatted
    );
    assert!(
        snap.formatted.len() * 10 < raw_len,
        "expected >10x compaction ({} vs {})",
        snap.formatted.len(),
        raw_len
    );
}

#[test]
fn png_dimensions_and_downscale_factor() {
    let mut header = vec![137u8, 80, 78, 71, 13, 10, 26, 10];
    header.extend_from_slice(&13u32.to_be_bytes());
    header.extend_from_slice(b"IHDR");
    header.extend_from_slice(&3000u32.to_be_bytes());
    header.extend_from_slice(&2000u32.to_be_bytes());
    assert_eq!(parse_png_dimensions(&header), Some((3000, 2000)));
    let scale = downscale_factor_for_max_edge(3000, 2000, 1568);
    assert!((scale - (1568.0 / 3000.0)).abs() < 1e-6);
    assert_eq!(downscale_factor_for_max_edge(1280, 800, 1568), 1.0);
    assert_eq!(parse_png_dimensions(b"not a png"), None);
}

#[tokio::test]
#[ignore = "requires local Chromium/Chrome binary"]
async fn live_headless_chromium_smoke_test() {
    if discover_chromium_binary(None).is_none() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body =
                "<html><title>Smoke</title><body><h1>Hi</h1><button>Go</button></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let handle = BrowserSessionHandle::new();
    let cfg = BrowserConfig::default();
    let summary = handle
        .open(
            &format!("http://127.0.0.1:{}/", addr.port()),
            Some(true),
            Some("1280x800"),
            &cfg,
        )
        .await
        .expect("open");
    assert_eq!(summary.title, "Smoke");
    assert!(summary.snapshot.contains("button \"Go\""));
    handle.close().await;
}
