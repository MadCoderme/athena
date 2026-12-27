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
    assert!(out.contains("ATHENA"));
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
