use std::sync::Arc;

use athena_core::{
    BlobStore, CheckpointMetadata, ContextState, ContextStrategy, DefaultContextStrategy,
    compact_session_history, should_compact,
};
use athena_tools::{LocalToolRuntime, ReadBlobTool, ToolContext, ToolPlugin};
use athena_types::{ContextConfig, Message};
use serde_json::json;

#[tokio::test]
async fn large_output_spills_to_blob_and_read_blob_retrieves_exact_lines_and_pattern() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = BlobStore::for_session(dir.path(), "sess-blob");

    let mut raw = String::new();
    for i in 1..=350 {
        if i == 217 {
            raw.push_str("line 217: CRITICAL_NEEDLE=xyz999\n");
        } else {
            raw.push_str(&format!("line {i}: ordinary noisy diagnostic output\n"));
        }
    }
    assert!(raw.len() > 4_000);

    let (inline, hidden_chars, blob_id) = store
        .compress_output("bash", &raw, true, 4_000)
        .expect("compress");
    let id = blob_id.expect("expected blob handle");
    assert!(hidden_chars > 0);
    assert!(inline.contains(&format!("blob:{id}")));
    assert!(inline.contains("read_blob"));
    assert!(store.dir().join(format!("{id}.txt")).is_file());

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime).with_blob_dir(store.dir().to_path_buf());
    let tool = ReadBlobTool;

    let range = tool
        .execute(
            &ctx,
            json!({ "id": id, "start_line": 215, "end_line": 220 }),
        )
        .await
        .expect("range");
    assert!(!range.is_error);
    assert!(
        range
            .content
            .contains("217| line 217: CRITICAL_NEEDLE=xyz999")
    );

    let grep = tool
        .execute(
            &ctx,
            json!({ "id": format!("blob:{id}"), "pattern": "CRITICAL_NEEDLE" }),
        )
        .await
        .expect("grep");
    assert!(!grep.is_error);
    assert!(grep.content.contains("1 matches"));
    assert!(grep.content.contains("xyz999"));

    // Path traversal & non-hex IDs must be rejected.
    assert!(
        tool.execute(&ctx, json!({ "id": "../../etc/passwd" }))
            .await
            .is_err()
    );
    assert!(
        tool.execute(&ctx, json!({ "id": "not-hex!" }))
            .await
            .is_err()
    );
}

#[test]
fn prefix_stays_byte_identical_until_threshold_compaction_writes_checkpoint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let strategy = DefaultContextStrategy::from_config(&ContextConfig::default());

    let mut state = ContextState {
        system_prompt: "STATIC_SYSTEM".into(),
        repo_map: Some("STATIC_REPO_MAP".into()),
        task_spec: "Implement cache-preserving compression".into(),
        packet: None,
        attachments: Vec::new(),
        history: vec![
            Message::user_text("turn 1"),
            Message::assistant_text("ok 1"),
        ],
    };
    let turn1 = strategy.prepare_messages(&mut state);
    state.history.push(Message::user_text("turn 2"));
    state.history.push(Message::assistant_text("ok 2"));
    let turn2 = strategy.prepare_messages(&mut state);

    assert_eq!(turn1[0], turn2[0]);
    assert_eq!(turn1[1], turn2[1]);
    assert_eq!(turn1[2], turn2[2]);
    assert_eq!(turn1[3], turn2[3]);

    assert!(!should_compact(70_000, 100_000, 75, 0));
    assert!(should_compact(75_000, 100_000, 75, 0));
    // Default absolute soft token cap (18k) triggers compaction even on a 200k context window.
    assert!(!should_compact(17_999, 200_000, 75, 18_000));
    assert!(should_compact(18_000, 200_000, 75, 18_000));

    // Seed a real source file so checkpoint.md captures workspace files + AST symbol map.
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    std::fs::write(
        dir.path().join("src/store.ts"),
        "export interface Item { id: string }\nexport function loadItems(): Item[] { return []; }\n",
    )
    .expect("write src/store.ts");

    let mut history = Vec::new();
    for i in 1..=6 {
        history.push(Message::user_text(format!(
            "user turn {i} {}",
            "x".repeat(400)
        )));
        history.push(Message::assistant_text(format!(
            "assistant turn {i} {}",
            "y".repeat(400)
        )));
    }

    let mut meta = CheckpointMetadata {
        original_goal: "Implement cache-preserving compression".into(),
        decisions: vec!["Keep prefix immutable".into()],
        verifier_status: Some("passed".into()),
        ..Default::default()
    };
    meta.modified_files
        .insert("crates/athena-core/src/blobs.rs".into());
    meta.blob_handles.insert("abcdef123456".into());

    let outcome =
        compact_session_history(dir.path(), "s-compact", &history, &meta, 2, Some(80_000))
            .expect("compact");
    assert!(outcome.checkpoint_path.is_file());
    assert_eq!(outcome.before_tokens, 80_000);
    assert!(outcome.after_tokens < outcome.before_tokens);
    // 1 anchor message + 2 recent turns * 2 messages = 5 messages.
    assert_eq!(outcome.compacted_history.len(), 5);

    let md = std::fs::read_to_string(&outcome.checkpoint_path).expect("read checkpoint");
    assert!(md.contains("Implement cache-preserving compression"));
    assert!(md.contains("crates/athena-core/src/blobs.rs"));
    assert!(md.contains("Keep prefix immutable"));
    assert!(md.contains("blob:abcdef123456"));
    assert!(md.contains("## Workspace Files"), "got:\n{md}");
    assert!(md.contains("src/store.ts"), "got:\n{md}");
    assert!(md.contains("## AST Symbol Map"), "got:\n{md}");
    assert!(md.contains("loadItems"), "got:\n{md}");
}
