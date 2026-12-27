use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use athena_sandbox::{
    OsProcessSandbox, SandboxManager, SandboxProvider, build_container_args, filter_env_pairs,
    is_secret_env_var, run_ephemeral,
};
use athena_types::{SandboxConfig, SandboxLanguage, SandboxRunRequest};

fn init_git_repo(dir: &Path) {
    assert!(
        Command::new("git")
            .arg("init")
            .current_dir(dir)
            .status()
            .expect("git init")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(dir)
            .status()
            .expect("git email")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "user.name", "Test User"])
            .current_dir(dir)
            .status()
            .expect("git name")
            .success()
    );
    fs::write(dir.join("hello.txt"), "hello v1\n").expect("write hello");
    assert!(
        Command::new("git")
            .args(["add", "hello.txt"])
            .current_dir(dir)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(dir)
            .status()
            .expect("git commit")
            .success()
    );
}

#[tokio::test]
async fn sandbox_run_executes_python_c_and_js_leaving_zero_files() {
    let ws = tempfile::tempdir().expect("tempdir");
    let cfg = SandboxConfig::default();

    // Python
    let py = run_ephemeral(
        ws.path(),
        &cfg,
        &SandboxRunRequest {
            language: SandboxLanguage::Python,
            code: "print(21 * 2)".into(),
            files: BTreeMap::new(),
            command: None,
            network: false,
            timeout_secs: Some(15),
            memory_mb: None,
        },
    )
    .await
    .expect("python run");
    assert_eq!(py.exit_code, 0, "stderr={}", py.stderr);
    assert_eq!(py.stdout.trim(), "42");

    // C
    let c_res = run_ephemeral(
        ws.path(),
        &cfg,
        &SandboxRunRequest {
            language: SandboxLanguage::C,
            code: "#include <stdio.h>\nint main(void){ puts(\"from-c\"); return 0; }\n".into(),
            files: BTreeMap::new(),
            command: None,
            network: false,
            timeout_secs: Some(15),
            memory_mb: None,
        },
    )
    .await
    .expect("c run");
    assert_eq!(c_res.exit_code, 0, "stderr={}", c_res.stderr);
    assert_eq!(c_res.stdout.trim(), "from-c");

    // JS
    let js = run_ephemeral(
        ws.path(),
        &cfg,
        &SandboxRunRequest {
            language: SandboxLanguage::Js,
            code: "console.log('from-js-' + (3 + 4));".into(),
            files: BTreeMap::new(),
            command: None,
            network: false,
            timeout_secs: Some(15),
            memory_mb: None,
        },
    )
    .await
    .expect("js run");
    assert_eq!(js.exit_code, 0, "stderr={}", js.stderr);
    assert_eq!(js.stdout.trim(), "from-js-7");

    // Confirm zero project files created and ephemeral dirs wiped.
    let top_entries: Vec<String> = fs::read_dir(ws.path())
        .expect("read_dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(top_entries, vec![".athena"]);
    let sb_entries: Vec<_> = fs::read_dir(ws.path().join(".athena/sandboxes"))
        .expect("read sandboxes")
        .flatten()
        .collect();
    assert!(
        sb_entries.is_empty(),
        "temp sandbox dirs must be cleaned up"
    );
}

#[tokio::test]
async fn secret_env_vars_are_scrubbed_and_home_is_jailed() {
    assert!(is_secret_env_var("OPENAI_API_KEY"));
    assert!(is_secret_env_var("GROQ_API_KEY"));
    assert!(is_secret_env_var("AWS_SECRET_ACCESS_KEY"));
    assert!(is_secret_env_var("DATABASE_URL"));
    assert!(is_secret_env_var("MY_CUSTOM_TOKEN"));
    assert!(is_secret_env_var("GITHUB_TOKEN"));
    assert!(!is_secret_env_var("PATH"));
    assert!(!is_secret_env_var("LANG"));

    let dir = tempfile::tempdir().expect("tempdir");
    let fake_env = vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("OPENAI_API_KEY".into(), "sk-secret".into()),
        ("GROQ_API_KEY".into(), "gsk-secret".into()),
        ("AWS_SECRET_ACCESS_KEY".into(), "aws-secret".into()),
        ("DATABASE_URL".into(), "postgres://secret".into()),
        ("LANG".into(), "C.UTF-8".into()),
    ];
    let filtered = filter_env_pairs(fake_env, dir.path());
    let keys: Vec<&str> = filtered.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains(&"PATH"));
    assert!(keys.contains(&"LANG"));
    assert!(keys.contains(&"HOME"));
    assert!(!keys.contains(&"OPENAI_API_KEY"));
    assert!(!keys.contains(&"GROQ_API_KEY"));
    assert!(!keys.contains(&"AWS_SECRET_ACCESS_KEY"));
    assert!(!keys.contains(&"DATABASE_URL"));

    let home_val = filtered
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| v.as_str());
    assert_eq!(home_val, Some(dir.path().to_string_lossy().as_ref()));

    // Live subprocess check: zero secret-matching keys and HOME jailed to sandbox dir.
    let res = OsProcessSandbox
        .exec(dir.path(), "env", false, 10, 256)
        .await
        .expect("exec env");
    assert_eq!(res.exit_code, 0);
    let canon = dir.path().canonicalize().expect("canon");
    assert!(
        res.stdout.contains(&format!("HOME={}", canon.display())),
        "stdout={}",
        res.stdout
    );
    for line in res.stdout.lines() {
        if let Some((k, _)) = line.split_once('=') {
            assert!(!is_secret_env_var(k), "secret var leaked into sandbox: {k}");
        }
    }
}

#[tokio::test]
async fn sandbox_fork_discard_leaves_workspace_byte_identical() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_git_repo(dir.path());
    let mgr = SandboxManager::new(dir.path());

    let info = mgr.fork(Some("failed-exp")).expect("fork");
    assert!(info.path.is_dir());

    let mut edits = BTreeMap::new();
    edits.insert("hello.txt".into(), "mutated in sandbox\n".into());
    edits.insert("extra.txt".into(), "temp file\n".into());
    mgr.write_files(&info.id, &edits).expect("write");

    let run = mgr
        .exec(&info.id, "exit 1", false, &SandboxConfig::default())
        .await
        .expect("exec fail");
    assert_eq!(run.exit_code, 1);

    mgr.discard(&info.id).expect("discard");
    assert!(!info.path.exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("hello.txt")).expect("read"),
        "hello v1\n"
    );
    assert!(!dir.path().join("extra.txt").exists());
    assert!(mgr.list().is_empty());
}

#[tokio::test]
async fn sandbox_fork_diff_and_promote_apply_modified_and_new_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_git_repo(dir.path());
    let mgr = SandboxManager::new(dir.path());

    let info = mgr.fork(Some("winning-exp")).expect("fork");
    let mut edits = BTreeMap::new();
    edits.insert("hello.txt".into(), "hello v2\n".into());
    edits.insert("new_mod.rs".into(), "pub fn ok() -> bool { true }\n".into());
    mgr.write_files(&info.id, &edits).expect("write");

    let diff = mgr.diff(&info.id).expect("diff");
    assert!(diff.contains("hello.txt"), "diff={diff}");
    assert!(diff.contains("new_mod.rs"), "diff={diff}");
    assert!(diff.contains("+hello v2"), "diff={diff}");

    let promoted = mgr.promote(&info.id).expect("promote");
    assert_eq!(promoted.diffs.len(), 2);
    assert!(!info.path.exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("hello.txt")).expect("read"),
        "hello v2\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("new_mod.rs")).expect("read new"),
        "pub fn ok() -> bool { true }\n"
    );
}

#[test]
fn container_args_include_all_hardened_flags() {
    let args = build_container_args(
        "docker",
        Path::new("/tmp/sb"),
        "python:3.12-slim",
        "python3 main.py",
        false,
        512,
    );
    for expected in [
        "run",
        "--rm",
        "--network=none",
        "--read-only",
        "--tmpfs",
        "/tmp:rw,size=256m",
        "--pids-limit=128",
        "--memory=512m",
        "--cpus=1",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
    ] {
        assert!(
            args.iter().any(|a| a == expected),
            "missing {expected} in {args:?}"
        );
    }

    let net_args = build_container_args(
        "podman",
        Path::new("/tmp/sb"),
        "alpine:3.20",
        "echo hi",
        true,
        256,
    );
    assert!(!net_args.iter().any(|a| a == "--network=none"));
    assert!(net_args.iter().any(|a| a == "--memory=256m"));
}

#[cfg(unix)]
#[tokio::test]
async fn os_sandbox_terminates_orphan_background_processes_on_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let res = OsProcessSandbox
        .exec(
            dir.path(),
            "sleep 30 & echo $! > bg.pid; echo done",
            false,
            10,
            256,
        )
        .await
        .expect("exec");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout.trim(), "done");

    let pid_str = fs::read_to_string(dir.path().join("bg.pid"))
        .expect("read pid")
        .trim()
        .to_string();
    let stat_path = format!("/proc/{pid_str}/stat");
    // Child must either be gone or already terminated (zombie state 'Z' before container subreap).
    if let Ok(stat) = fs::read_to_string(&stat_path) {
        let state = stat
            .rsplit(')')
            .next()
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or("");
        assert_eq!(state, "Z", "background child still running: {stat}");
    }
}
