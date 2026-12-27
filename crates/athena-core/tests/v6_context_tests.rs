use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use athena_core::{BackendToolRuntime, BlobStore, ContextResolver, ExecutionBackend, LocalBackend};
use athena_tools::{ToolContext, ToolPlugin, WriteFileTool};
use athena_types::{ContextRef, LineRange};
use serde_json::json;

#[tokio::test]
async fn context_resolver_blocks_sensitive_secret_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".env"), "API_KEY=supersecret\n").expect("write .env");
    fs::write(dir.path().join("id_rsa"), "PRIVATE KEY\n").expect("write key");

    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let tool_ctx = ToolContext::new(Arc::new(BackendToolRuntime::new(Arc::clone(&backend))));
    let resolver = ContextResolver {
        backend: backend.as_ref(),
        tool_ctx: &tool_ctx,
        blob_store: None,
        last_verifier_errors: None,
    };

    let err_env = resolver
        .resolve(&[ContextRef::File {
            path: PathBuf::from(".env"),
            line_range: None,
        }])
        .await
        .expect_err(".env must be blocked");
    assert!(
        err_env.to_string().contains("sensitive") || err_env.to_string().contains("Blocked"),
        "unexpected error: {err_env}"
    );

    let err_key = resolver
        .resolve(&[ContextRef::File {
            path: PathBuf::from("id_rsa"),
            line_range: None,
        }])
        .await
        .expect_err("id_rsa must be blocked");
    assert!(
        err_key.to_string().contains("sensitive") || err_key.to_string().contains("Blocked"),
        "unexpected error: {err_key}"
    );
}

#[tokio::test]
async fn context_resolver_folder_skips_vendor_and_env_and_spills_large_folders() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::create_dir_all(dir.path().join("node_modules/pkg")).expect("mkdir nm");
    fs::write(dir.path().join("src/.env"), "SECRET=1\n").expect("write secret");
    fs::write(dir.path().join("node_modules/pkg/index.js"), "evil\n").expect("write nm");

    // Make folder exceed MAX_FOLDER_INLINE_CHARS (8,000) so it overflows cleanly to BlobStore.
    let big_body = format!(
        "export function bigFn() {{\n  return \"{}\";\n}}\n",
        "x".repeat(9_500)
    );
    fs::write(dir.path().join("src/big.ts"), &big_body).expect("write big.ts");
    fs::write(
        dir.path().join("src/small.ts"),
        "export function smallFn(): number { return 1; }\n",
    )
    .expect("write small.ts");

    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let blob_store = BlobStore::for_session(dir.path(), "s-folder");
    let tool_ctx = ToolContext::new(Arc::new(BackendToolRuntime::new(Arc::clone(&backend))))
        .with_blob_dir(blob_store.dir().to_path_buf());
    let resolver = ContextResolver {
        backend: backend.as_ref(),
        tool_ctx: &tool_ctx,
        blob_store: Some(&blob_store),
        last_verifier_errors: None,
    };

    let resolved = resolver
        .resolve(&[ContextRef::Folder {
            path: PathBuf::from("src"),
        }])
        .await
        .expect("resolve folder");
    assert_eq!(resolved.len(), 1);
    let item = &resolved[0];
    assert_eq!(item.label, "@src/");
    assert!(item.content.contains("src/small.ts"));
    assert!(item.content.contains("src/big.ts"));
    assert!(!item.content.contains(".env"));
    assert!(!item.content.contains("node_modules"));
    assert!(item.blob_id.is_some(), "large folder should spill to blob");
    assert!(item.content.contains("read_blob("));
    assert!(item.content.len() < 9_000);
}

#[tokio::test]
async fn context_resolver_symbol_and_file_register_files_seen_for_write_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    let store_src = "\
export function otherFn(): number {
  return 1;
}

export function recordClick(id: string): number {
  return id.length;
}
";
    fs::write(dir.path().join("src/store.ts"), store_src).expect("write store.ts");

    let backend: Arc<dyn ExecutionBackend> =
        Arc::new(LocalBackend::new(dir.path()).expect("local"));
    let files_seen = Arc::new(Mutex::new(HashMap::new()));
    let tool_ctx = ToolContext::new(Arc::new(BackendToolRuntime::new(Arc::clone(&backend))))
        .with_files_seen(Arc::clone(&files_seen));
    let resolver = ContextResolver {
        backend: backend.as_ref(),
        tool_ctx: &tool_ctx,
        blob_store: None,
        last_verifier_errors: Some("error TS2322: bad type"),
    };

    let sym_res = resolver
        .resolve(&[
            ContextRef::Symbol {
                path: PathBuf::from("src/store.ts"),
                name: "recordClick".into(),
            },
            ContextRef::File {
                path: PathBuf::from("src/store.ts"),
                line_range: Some(LineRange { start: 1, end: 3 }),
            },
            ContextRef::LastVerifierErrors,
        ])
        .await
        .expect("resolve");

    assert_eq!(sym_res.len(), 3);
    assert!(sym_res[0].content.contains("recordClick"));
    assert!(sym_res[0].content.contains("return id.length;"));
    assert!(!sym_res[0].content.contains("otherFn"));
    assert!(sym_res[1].content.contains("otherFn"));
    assert!(sym_res[2].content.contains("TS2322"));

    // Because `@src/store.ts` was resolved, `write_file` stale-overwrite guard MUST allow updating it.
    let write_out = WriteFileTool
        .execute(
            &tool_ctx,
            json!({ "path": "src/store.ts", "content": "export const ok = true;\n" }),
        )
        .await
        .expect("write_file");
    assert!(
        !write_out.is_error,
        "unexpected error: {}",
        write_out.content
    );
}
