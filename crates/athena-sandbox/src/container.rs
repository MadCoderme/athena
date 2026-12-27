use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use athena_types::SandboxExecResult;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::SandboxError;
use crate::runner::SandboxProvider;

/// Lazily detects a working rootless/standard container runtime (`docker` or `podman`).
pub fn detect_container_runtime() -> Option<&'static str> {
    static DETECTED: OnceLock<Option<&'static str>> = OnceLock::new();
    *DETECTED.get_or_init(|| {
        for bin in ["podman", "docker"] {
            let ok = std::process::Command::new(bin)
                .args(["info"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                return Some(bin);
            }
        }
        None
    })
}

/// Builds hardened CLI arguments for Docker/Podman sandbox execution.
pub fn build_container_args(
    _runtime: &str,
    sandbox_dir: &Path,
    image: &str,
    command: &str,
    network: bool,
    memory_mb: u64,
) -> Vec<String> {
    let mem = memory_mb.max(64);
    let mut args = vec!["run".to_string(), "--rm".to_string()];
    if !network {
        args.push("--network=none".to_string());
    }
    args.extend([
        "--read-only".to_string(),
        "--tmpfs".to_string(),
        "/tmp:rw,size=256m".to_string(),
        "--pids-limit=128".to_string(),
        format!("--memory={mem}m"),
        "--cpus=1".to_string(),
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges".to_string(),
        "-v".to_string(),
        format!("{}:/workspace:rw", sandbox_dir.display()),
        "-w".to_string(),
        "/workspace".to_string(),
        image.to_string(),
        "sh".to_string(),
        "-c".to_string(),
        command.to_string(),
    ]);
    args
}

/// Selects a slim container image based on the command being executed.
pub fn select_image_for_command(cmd: &str) -> &'static str {
    let lower = cmd.to_ascii_lowercase();
    if lower.contains("python") || lower.contains("pytest") {
        "python:3.12-slim"
    } else if lower.contains("node") || lower.contains("npm") || lower.contains("npx") {
        "node:22-slim"
    } else if lower.contains("cargo") || lower.contains("rustc") {
        "rust:1.85-slim"
    } else if lower.contains("go ") || lower.starts_with("go") {
        "golang:1.23-alpine"
    } else if lower.contains("cc ") || lower.contains("gcc") {
        "gcc:14"
    } else {
        "alpine:3.20"
    }
}

/// Optional strongly-isolated sandbox running inside Docker or Podman.
#[derive(Debug, Clone)]
pub struct ContainerSandbox {
    runtime: &'static str,
    image: Option<String>,
}

impl ContainerSandbox {
    pub fn docker() -> Self {
        Self {
            runtime: "docker",
            image: None,
        }
    }

    pub fn podman() -> Self {
        Self {
            runtime: "podman",
            image: None,
        }
    }

    pub fn with_image(mut self, image: impl Into<String>) -> Self {
        self.image = Some(image.into());
        self
    }
}

#[async_trait]
impl SandboxProvider for ContainerSandbox {
    fn name(&self) -> &'static str {
        if self.runtime == "podman" {
            "container:podman"
        } else {
            "container:docker"
        }
    }

    async fn exec(
        &self,
        sandbox_dir: &Path,
        command: &str,
        network: bool,
        timeout_secs: u64,
        memory_mb: u64,
    ) -> Result<SandboxExecResult, SandboxError> {
        let start = Instant::now();
        let timeout_dur = Duration::from_secs(timeout_secs.clamp(1, 300));
        let abs_dir = sandbox_dir
            .canonicalize()
            .unwrap_or_else(|_| sandbox_dir.to_path_buf());
        let image = self
            .image
            .as_deref()
            .unwrap_or_else(|| select_image_for_command(command));
        let args = build_container_args(self.runtime, &abs_dir, image, command, network, memory_mb);

        let mut cmd = Command::new(self.runtime);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            SandboxError::Provider(format!(
                "failed to spawn `{}` sandbox runtime: {e}",
                self.runtime
            ))
        })?;

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(ref mut p) = stdout_pipe {
                let _ = p.read_to_end(&mut buf).await;
            }
            buf
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(ref mut p) = stderr_pipe {
                let _ = p.read_to_end(&mut buf).await;
            }
            buf
        });

        let (exit_code, timed_out) = match tokio::time::timeout(timeout_dur, child.wait()).await {
            Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
            Ok(Err(e)) => return Err(SandboxError::Io(e)),
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                (-1, true)
            }
        };

        let stdout_bytes = tokio::time::timeout(Duration::from_secs(2), stdout_task)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        let stderr_bytes = tokio::time::timeout(Duration::from_secs(2), stderr_task)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();

        Ok(SandboxExecResult {
            exit_code,
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            timed_out,
            duration_ms: start.elapsed().as_millis() as u64,
            provider_used: self.name().to_string(),
        })
    }
}
