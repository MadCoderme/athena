use std::fs;
use std::sync::Arc;

use athena_tools::{
    BashTool, EditFileTool, GitStatusTool, ListDirTool, LocalToolRuntime, ReadFileTool, SearchTool,
    ToolContext, ToolPlugin, WriteFileTool,
};
use serde_json::json;

#[tokio::test]
async fn edit_file_rejects_noop_and_ambiguous_and_retries_whitespace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("lib.rs");
    fs::write(
        &file,
        "pub fn greet() {\n    let msg = \"hi\";\n    println!(\"{msg}\");\n}\n\npub fn dup() {\n    x();\n    x();\n}\n",
    )
    .expect("write");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);
    let tool = EditFileTool;

    // No-op rejected
    let noop = tool
        .execute(
            &ctx,
            json!({ "path": "lib.rs", "old_str": "x();", "new_str": "x();" }),
        )
        .await
        .expect("noop");
    assert!(noop.is_error);
    assert!(noop.content.contains("No-op"));

    // Ambiguous match rejected with line numbers
    let amb = tool
        .execute(
            &ctx,
            json!({ "path": "lib.rs", "old_str": "    x();", "new_str": "    y();" }),
        )
        .await
        .expect("amb");
    assert!(amb.is_error);
    assert!(amb.content.contains("7"));
    assert!(amb.content.contains("8"));

    // Whitespace-normalized retry succeeds and emits unified diff
    let ws = tool
        .execute(
            &ctx,
            json!({
                "path": "lib.rs",
                "old_str": "  let msg = \"hi\";",
                "new_str": "  let msg = \"hello\";"
            }),
        )
        .await
        .expect("ws");
    assert!(!ws.is_error, "unexpected error: {}", ws.content);
    assert_eq!(ws.diffs.len(), 1);
    assert_eq!(ws.diffs[0].added, 1);
    assert_eq!(ws.diffs[0].removed, 1);
    assert!(ws.diffs[0].unified_diff.contains("-    let msg = \"hi\";"));
    assert!(
        ws.diffs[0]
            .unified_diff
            .contains("+    let msg = \"hello\";")
    );

    // Fuzzy hint returned when missing
    let miss = tool
        .execute(
            &ctx,
            json!({
                "path": "lib.rs",
                "old_str": "println!(\"{nonexistent_var}\");",
                "new_str": "println!(\"bye\");"
            }),
        )
        .await
        .expect("miss");
    assert!(miss.is_error);
    assert!(miss.content.contains("Closest match"));
    assert!(miss.content.contains("3 |"));
}

#[tokio::test]
async fn search_respects_gitignore_and_caps_matches() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Initialize a git repo so `.gitignore` is honored by `ignore` crate.
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    fs::write(dir.path().join(".gitignore"), "ignored.log\n").expect("gitignore");
    fs::write(dir.path().join("ignored.log"), "NEEDLE ignored\n").expect("ignored");
    fs::write(dir.path().join("app.rs"), "NEEDLE 1\nNEEDLE 2\nNEEDLE 3\n").expect("app");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);
    let out = SearchTool
        .execute(&ctx, json!({ "pattern": "NEEDLE", "max_matches": 2 }))
        .await
        .expect("search");
    assert!(!out.is_error);
    assert!(!out.content.contains("ignored.log"));
    assert!(out.content.contains("app.rs:1:"));
    assert!(out.content.contains("app.rs:2:"));
    assert!(out.content.contains("truncated at 2"));
}

#[tokio::test]
async fn read_file_numbers_lines_and_blocks_escape() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").expect("write");
    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let out = ReadFileTool
        .execute(
            &ctx,
            json!({ "path": "a.txt", "start_line": 2, "end_line": 3 }),
        )
        .await
        .expect("read");
    assert!(!out.is_error);
    assert!(out.content.contains("   2 | two"));
    assert!(out.content.contains("   3 | three"));
    assert!(!out.content.contains("   1 | one"));

    let esc = ReadFileTool
        .execute(&ctx, json!({ "path": "../secret.txt" }))
        .await;
    assert!(esc.is_err());
}

#[tokio::test]
async fn bash_preserves_cwd_normalizes_pythonpath_and_times_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\nname = \"demo\"\n",
    )
    .expect("py");
    fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    // cd does not drift across calls
    let _ = BashTool
        .execute(&ctx, json!({ "command": "cd sub && pwd" }))
        .await
        .expect("cd");
    let pwd2 = BashTool
        .execute(&ctx, json!({ "command": "pwd" }))
        .await
        .expect("pwd");
    assert!(!pwd2.content.trim().ends_with("/sub"));

    // PYTHONPATH includes workspace root
    let py = BashTool
        .execute(&ctx, json!({ "command": "echo $PYTHONPATH" }))
        .await
        .expect("py");
    let canon = dir.path().canonicalize().expect("canon");
    assert!(py.content.contains(&canon.display().to_string()));

    // Timeout kills child cleanly
    let to = BashTool
        .execute(&ctx, json!({ "command": "sleep 10", "timeout_secs": 1 }))
        .await
        .expect("timeout");
    assert!(to.is_error);
    assert!(to.content.contains("timed out"));
}

#[tokio::test]
async fn env_secret_files_are_blocked_in_search_read_list_and_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".env"), "API_KEY=super-secret-value\n").expect("env");
    fs::write(dir.path().join(".env.example"), "API_KEY=replace-me\n").expect("example");
    fs::write(dir.path().join("app.rs"), "fn main() {}\n").expect("app");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let read_env = ReadFileTool
        .execute(&ctx, json!({ "path": ".env" }))
        .await
        .expect("read env");
    assert!(read_env.is_error);
    assert!(
        read_env
            .content
            .contains("Blocked: refusing to read sensitive secret file")
    );

    let read_ex = ReadFileTool
        .execute(&ctx, json!({ "path": ".env.example" }))
        .await
        .expect("read example");
    assert!(!read_ex.is_error);
    assert!(read_ex.content.contains("replace-me"));

    let search_all = SearchTool
        .execute(&ctx, json!({ "pattern": ".*" }))
        .await
        .expect("search");
    assert!(!search_all.content.contains("super-secret-value"));
    assert!(!search_all.content.contains(".env:"));
    assert!(search_all.content.contains("app.rs"));

    let listing = ListDirTool
        .execute(&ctx, json!({ "path": "." }))
        .await
        .expect("list_dir");
    assert!(!listing.content.contains("\n.env\n"));
    assert!(!listing.content.starts_with(".env\n"));
    assert!(listing.content.contains(".env.example"));

    let write_env = WriteFileTool
        .execute(&ctx, json!({ "path": ".env", "content": "HACK=1" }))
        .await
        .expect("write env");
    assert!(write_env.is_error);
}

#[tokio::test]
async fn list_dir_and_write_file_work_as_expected() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("sub/nested")).expect("mkdir");
    fs::write(dir.path().join("sub/nested/deep.txt"), "hi").expect("deep");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let listing = ListDirTool
        .execute(&ctx, json!({ "path": ".", "max_depth": 2 }))
        .await
        .expect("list_dir");
    assert!(!listing.is_error);
    assert!(listing.content.contains("sub/"));
    assert!(listing.content.contains("sub/nested/"));
    assert!(!listing.content.contains("deep.txt"));

    let written = WriteFileTool
        .execute(
            &ctx,
            json!({ "path": "hello.py", "content": "print('hi')\n" }),
        )
        .await
        .expect("write_file");
    assert!(!written.is_error);
    assert_eq!(written.diffs.len(), 1);
    assert_eq!(written.diffs[0].added, 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("hello.py")).expect("read"),
        "print('hi')\n"
    );
}

#[tokio::test]
async fn git_status_in_subdirectory_never_leaks_parent_files() {
    let parent = tempfile::tempdir().expect("parent");
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(parent.path())
        .status()
        .expect("git init");
    fs::write(parent.path().join("parent_secret.txt"), "parent\n").expect("parent file");
    let sub = parent.path().join("example");
    fs::create_dir_all(&sub).expect("mkdir sub");
    fs::write(sub.join("local.txt"), "local\n").expect("local file");

    let runtime = Arc::new(LocalToolRuntime::new(&sub).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let status = GitStatusTool
        .execute(&ctx, json!({}))
        .await
        .expect("git_status");
    assert!(!status.is_error);
    assert!(!status.content.contains("parent_secret.txt"));
    assert!(!status.content.contains("../"));
}

#[tokio::test]
async fn edit_file_returns_full_snippet_for_small_and_context_for_large_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let small_path = dir.path().join("small.rs");
    fs::write(
        &small_path,
        "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n",
    )
    .expect("write small");

    let mut medium_lines = Vec::new();
    for i in 1..=45 {
        medium_lines.push(format!("const v{i} = {i};"));
    }
    let medium_path = dir.path().join("medium.ts");
    fs::write(&medium_path, medium_lines.join("\n") + "\n").expect("write medium");

    let mut large_lines = Vec::new();
    for i in 1..=80 {
        large_lines.push(format!("line_{i} = {i}"));
    }
    let large_path = dir.path().join("large.txt");
    fs::write(&large_path, large_lines.join("\n") + "\n").expect("write large");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let small_out = EditFileTool
        .execute(
            &ctx,
            json!({
                "path": "small.rs",
                "old_str": "let x = 1;",
                "new_str": "let x = 2;"
            }),
        )
        .await
        .expect("edit small");
    assert!(!small_out.is_error);
    assert!(small_out.content.contains("   1 | fn main() {"));
    assert!(small_out.content.contains("   2 |     let x = 2;"));
    assert!(small_out.content.contains("   4 | }"));

    // A 45-line file MUST return a compact ±2 line snippet (<= 15 lines total), never the full file.
    let medium_out = EditFileTool
        .execute(
            &ctx,
            json!({
                "path": "medium.ts",
                "old_str": "const v20 = 20;",
                "new_str": "const v20 = 200;"
            }),
        )
        .await
        .expect("edit medium");
    assert!(!medium_out.is_error);
    assert!(
        medium_out.content.lines().count() <= 15,
        "expected <= 15 lines, got {}:\n{}",
        medium_out.content.lines().count(),
        medium_out.content
    );
    assert!(medium_out.content.contains("  18 | const v18 = 18;"));
    assert!(medium_out.content.contains("  20 | const v20 = 200;"));
    assert!(medium_out.content.contains("  22 | const v22 = 22;"));
    assert!(!medium_out.content.contains("   1 | const v1 = 1;"));
    assert!(!medium_out.content.contains("  45 | const v45 = 45;"));

    let large_out = EditFileTool
        .execute(
            &ctx,
            json!({
                "path": "large.txt",
                "old_str": "line_40 = 40",
                "new_str": "line_40 = 999"
            }),
        )
        .await
        .expect("edit large");
    assert!(!large_out.is_error);
    assert!(large_out.content.contains("  38 | line_38 = 38"));
    assert!(large_out.content.contains("  40 | line_40 = 999"));
    assert!(large_out.content.contains("  42 | line_42 = 42"));
    assert!(!large_out.content.contains("  35 | line_35 = 35"));
    assert!(!large_out.content.contains("   1 | line_1 = 1"));
    assert!(!large_out.content.contains("  80 | line_80 = 80"));
}

#[tokio::test]
async fn edit_file_multi_hunk_applies_atomically_and_rolls_back_on_mismatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("store.ts");
    let initial = "\
import { a } from './a';

export interface Store {
  count: number;
}

export function createStore(): Store {
  return { count: 0 };
}
";
    fs::write(&target, initial).expect("write store.ts");

    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    // Failing hunk 2 must abort atomically without modifying the file on disk.
    let fail_out = EditFileTool
        .execute(
            &ctx,
            json!({
                "path": "store.ts",
                "edits": [
                    { "old_str": "import { a } from './a';", "new_str": "import { a, b } from './a';" },
                    { "old_str": "  missingField: boolean;", "new_str": "  active: boolean;" },
                    { "old_str": "return { count: 0 };", "new_str": "return { count: 1 };" }
                ]
            }),
        )
        .await
        .expect("fail multi-hunk");
    assert!(fail_out.is_error);
    assert!(
        fail_out.content.contains("hunk 2/3"),
        "expected hunk index in error: {}",
        fail_out.content
    );
    assert!(
        fail_out.content.contains("Closest match"),
        "expected fuzzy hint: {}",
        fail_out.content
    );
    assert_eq!(
        fs::read_to_string(&target).expect("read"),
        initial,
        "file must remain unchanged when any hunk fails"
    );

    // Valid 3-hunk edit applies all hunks in one call.
    let ok_out = EditFileTool
        .execute(
            &ctx,
            json!({
                "path": "store.ts",
                "edits": [
                    { "old_str": "import { a } from './a';", "new_str": "import { a, b } from './a';" },
                    { "old_str": "  count: number;", "new_str": "  count: number;\n  ready: boolean;" },
                    { "old_str": "return { count: 0 };", "new_str": "return { count: 0, ready: true };" }
                ]
            }),
        )
        .await
        .expect("ok multi-hunk");
    assert!(!ok_out.is_error, "error: {}", ok_out.content);
    let updated = fs::read_to_string(&target).expect("read updated");
    assert!(updated.contains("import { a, b } from './a';"));
    assert!(updated.contains("ready: boolean;"));
    assert!(updated.contains("return { count: 0, ready: true };"));
    assert!(
        ok_out.content.contains("3 hunks"),
        "got: {}",
        ok_out.content
    );
    assert!(
        ok_out.content.lines().count() <= 15,
        "expected <= 15 lines, got {}:\n{}",
        ok_out.content.lines().count(),
        ok_out.content
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bash_terminates_orphan_background_processes_on_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = Arc::new(LocalToolRuntime::new(dir.path()).expect("runtime"));
    let ctx = ToolContext::new(runtime);

    let start = std::time::Instant::now();
    let out = BashTool
        .execute(
            &ctx,
            json!({ "command": "sleep 30 & echo $! > pid.txt && echo done" }),
        )
        .await
        .expect("bash");
    let elapsed = start.elapsed();

    assert!(!out.is_error, "stderr/out: {}", out.content);
    assert!(out.content.contains("done"), "got: {}", out.content);
    assert!(
        elapsed.as_secs() < 5,
        "bash should not hang waiting for background child (took {elapsed:?})"
    );

    let pid_str = fs::read_to_string(dir.path().join("pid.txt"))
        .expect("read pid.txt")
        .trim()
        .to_string();
    let pid: u32 = pid_str.parse().expect("valid pid");

    // On Linux containers without instant subreaping, a terminated process may briefly
    // remain in state `Z` (zombie) where `kill -0` still succeeds. Check `/proc/<pid>/stat`.
    let mut alive = true;
    for _ in 0..10 {
        let proc_stat = format!("/proc/{pid}/stat");
        if let Ok(stat) = fs::read_to_string(&proc_stat) {
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .unwrap_or("");
            if state == "Z" {
                alive = false;
                break;
            }
        } else {
            alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        !alive,
        "background child pid {pid} should have been terminated when bash exited"
    );
}
