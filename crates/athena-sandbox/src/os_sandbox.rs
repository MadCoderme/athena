use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use athena_types::SandboxExecResult;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::SandboxError;
use crate::env_scrub::scrubbed_host_env;
use crate::runner::SandboxProvider;

/// Lazily probes whether `bwrap` (bubblewrap) can create user/net namespaces on this host.
/// In container environments without userns, `bwrap` may exist on `PATH` yet fail at runtime.
pub fn is_bwrap_available() -> bool {
    static BWRAP_OK: OnceLock<bool> = OnceLock::new();
    *BWRAP_OK.get_or_init(|| {
        #[cfg(target_os = "linux")]
        {
            std::process::Command::new("bwrap")
                .args([
                    "--ro-bind",
                    "/",
                    "/",
                    "--unshare-net",
                    "--die-with-parent",
                    "--",
                    "true",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    })
}

/// RAII guard killing the entire Unix process group on exit, timeout, or drop.
struct ProcessGroupGuard {
    #[cfg(unix)]
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            Self { pid }
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            Self {}
        }
    }

    fn kill_now(&mut self) {
        #[cfg(unix)]
        if let Some(raw_pid) = self.pid.take() {
            let _ = std::process::Command::new("kill")
                .args(["-9", "--", &format!("-{raw_pid}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    async fn terminate_group_gracefully(&mut self) {
        #[cfg(unix)]
        if let Some(raw_pid) = self.pid.take() {
            let pgid = format!("-{raw_pid}");
            let term = tokio::process::Command::new("kill")
                .args(["-TERM", "--", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            if term.is_ok_and(|s| s.success()) {
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let alive = tokio::process::Command::new("kill")
                        .args(["-0", "--", &pgid])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await
                        .is_ok_and(|s| s.success());
                    if !alive {
                        return;
                    }
                }
                let _ = tokio::process::Command::new("kill")
                    .args(["-KILL", "--", &pgid])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// Default zero-dependency OS-isolated sandbox (`< 20ms` startup).
/// - Linux: uses `bwrap` when user namespaces are supported.
/// - macOS: uses `sandbox-exec` Seatbelt profile.
/// - Fallback: `process_group(0)` + strict secret env scrubbing + jailed `HOME`/`TMPDIR` + CPU cap.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsProcessSandbox;

#[async_trait]
impl SandboxProvider for OsProcessSandbox {
    fn name(&self) -> &'static str {
        if is_bwrap_available() {
            "os:bwrap"
        } else if cfg!(target_os = "macos") {
            "os:seatbelt"
        } else {
            "os:process"
        }
    }

    async fn exec(
        &self,
        sandbox_dir: &Path,
        command: &str,
        network: bool,
        timeout_secs: u64,
        _memory_mb: u64,
    ) -> Result<SandboxExecResult, SandboxError> {
        let start = Instant::now();
        let timeout_secs = timeout_secs.clamp(1, 300);
        let timeout_dur = Duration::from_secs(timeout_secs);
        let abs_dir = sandbox_dir
            .canonicalize()
            .unwrap_or_else(|_| sandbox_dir.to_path_buf());
        let dir_str = abs_dir.display().to_string();

        let (mut cmd, provider_used) = if is_bwrap_available() {
            let mut c = Command::new("bwrap");
            c.args([
                "--ro-bind",
                "/",
                "/",
                "--bind",
                &dir_str,
                &dir_str,
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
            ]);
            if !network {
                c.arg("--unshare-net");
            }
            c.args([
                "--die-with-parent",
                "--chdir",
                &dir_str,
                "--",
                "sh",
                "-c",
                command,
            ]);
            (c, "os:bwrap")
        } else if cfg!(target_os = "macos") {
            let profile = seatbelt_profile(&dir_str, network);
            let mut c = Command::new("sandbox-exec");
            c.args(["-p", &profile, "sh", "-c", command]);
            c.current_dir(&abs_dir);
            (c, "os:seatbelt")
        } else {
            let wrapped = format!("ulimit -t {timeout_secs} 2>/dev/null || true; {command}");
            let mut c = Command::new("sh");
            c.arg("-c").arg(wrapped);
            c.current_dir(&abs_dir);
            (c, "os:process")
        };

        cmd.env_clear();
        for (k, v) in scrubbed_host_env(&abs_dir) {
            cmd.env(k, v);
        }
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn()?;
        let mut pg_guard = ProcessGroupGuard::new(child.id());

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf).await;
            }
            buf
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf).await;
            }
            buf
        });

        let (exit_code, timed_out) = match tokio::time::timeout(timeout_dur, child.wait()).await {
            Ok(Ok(status)) => {
                pg_guard.terminate_group_gracefully().await;
                (status.code().unwrap_or(-1), false)
            }
            Ok(Err(e)) => {
                pg_guard.kill_now();
                return Err(SandboxError::Io(e));
            }
            Err(_) => {
                pg_guard.kill_now();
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
            provider_used: provider_used.to_string(),
        })
    }
}

fn seatbelt_profile(sandbox_dir: &str, network: bool) -> String {
    let escaped = sandbox_dir.replace('"', "\\\"");
    let net_rule = if network {
        "(allow network*)"
    } else {
        "(deny network*)"
    };
    format!(
        "(version 1)(allow default)(deny file-write*)(allow file-write* (subpath \"{escaped}\") (subpath \"/tmp\") (subpath \"/private/tmp\")){net_rule}(deny file-read* (regex #\"/\\.ssh(/|$)\") (regex #\"/\\.aws(/|$)\") (regex #\"/\\.env$\"))"
    )
}
