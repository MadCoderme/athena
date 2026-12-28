use std::fs;
use std::process::Command;

use athena_types::AthenaConfig;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_athena")
}

#[test]
fn help_and_version_succeed() {
    let help = Command::new(bin_path())
        .arg("--help")
        .output()
        .expect("help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("setup"));
    assert!(stdout.contains("status"));
    assert!(stdout.contains("init"));
    assert!(stdout.contains("run"));
    assert!(stdout.contains("chat"));
    assert!(stdout.contains("diff"));
    assert!(stdout.contains("undo"));
    assert!(stdout.contains("bench"));
    assert!(stdout.contains("ui"));

    let ui_help = Command::new(bin_path())
        .args(["ui", "--help"])
        .output()
        .expect("ui help");
    assert!(ui_help.status.success());
    assert!(String::from_utf8_lossy(&ui_help.stdout).contains("--session"));

    let ver = Command::new(bin_path())
        .arg("--version")
        .output()
        .expect("version");
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).contains("athena"));
}

#[test]
fn status_dashboard_renders_environment_models_and_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let init = Command::new(bin_path())
        .args(["init", "--preset", "openrouter"])
        .current_dir(dir.path())
        .output()
        .expect("init");
    assert!(init.status.success());

    let status = Command::new(bin_path())
        .arg("status")
        .current_dir(dir.path())
        .output()
        .expect("status");
    assert!(status.status.success());
    let out = String::from_utf8_lossy(&status.stdout);
    assert!(out.contains("athena"));
    assert!(out.contains("Environment"));
    assert!(out.contains("Models"));
    assert!(out.contains("openrouter"));
    assert!(out.contains("API Keys"));
}

#[test]
fn init_creates_valid_athena_toml_and_diff_handles_empty_workspace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let init = Command::new(bin_path())
        .args(["init", "--preset", "hybrid"])
        .current_dir(dir.path())
        .output()
        .expect("init");
    assert!(init.status.success());

    let content = fs::read_to_string(dir.path().join("athena.toml")).expect("read");
    let cfg: AthenaConfig = toml::from_str(&content).expect("parse generated toml");
    cfg.validate().expect("valid config");

    let diff = Command::new(bin_path())
        .arg("diff")
        .current_dir(dir.path())
        .output()
        .expect("diff");
    assert!(diff.status.success());
    assert!(String::from_utf8_lossy(&diff.stdout).contains("No sessions or diffs"));
}

#[test]
fn ext_create_install_list_and_remove_smoke_test() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ext_src = dir.path().join("my-plugin");

    let create = Command::new(bin_path())
        .args(["ext", "create", "My Plugin", "--dir", "my-plugin"])
        .current_dir(dir.path())
        .output()
        .expect("ext create");
    assert!(
        create.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&create.stderr)
    );
    assert!(ext_src.join("athena-ext.toml").is_file());

    let install = Command::new(bin_path())
        .args(["ext", "install", "./my-plugin", "--link", "--yes"])
        .current_dir(dir.path())
        .output()
        .expect("ext install");
    assert!(
        install.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );

    let list = Command::new(bin_path())
        .args(["ext", "list"])
        .current_dir(dir.path())
        .output()
        .expect("ext list");
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("my-plugin"), "got:\n{list_out}");
    assert!(list_out.contains("link"), "got:\n{list_out}");

    let remove = Command::new(bin_path())
        .args(["ext", "remove", "my-plugin"])
        .current_dir(dir.path())
        .output()
        .expect("ext remove");
    assert!(remove.status.success());
}

#[test]
fn doctor_and_stats_smoke_test() {
    let dir = tempfile::tempdir().expect("tempdir");

    let doctor = Command::new(bin_path())
        .arg("doctor")
        .current_dir(dir.path())
        .output()
        .expect("doctor");
    assert!(
        doctor.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    let doc_out = String::from_utf8_lossy(&doctor.stdout);
    assert!(doc_out.contains("Athena Doctor"));
    assert!(doc_out.contains("Memory:"));
    assert!(doc_out.contains("ACP subagents:"));

    let stats = Command::new(bin_path())
        .arg("stats")
        .current_dir(dir.path())
        .output()
        .expect("stats");
    assert!(stats.status.success());
    let stats_out = String::from_utf8_lossy(&stats.stdout);
    assert!(stats_out.contains("No telemetry recorded yet"));
}
