use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use async_trait::async_trait;
use athena_types::{VerifierConfig, VerifierPreset};
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::CoreError;
use crate::backend::ExecutionBackend;
use crate::minify::{minify_tool_output, strip_ansi};

pub const ALREADY_VERIFIED_MARKER: &str = "(already verified in turn)";

/// Tracks mutations and passing read-only verification commands during a single turn
/// so `VerifierHook` skips redundant checks that already succeeded after the last edit.
#[derive(Debug, Default, Clone)]
pub struct TurnVerificationTracker {
    pub last_mutation_step: usize,
    pub passed_commands_since_mutation: HashSet<String>,
}

impl TurnVerificationTracker {
    pub fn record_mutation(&mut self, step: usize) {
        self.last_mutation_step = step;
        self.passed_commands_since_mutation.clear();
    }

    pub fn record_bash_success(&mut self, raw_cmd: &str) {
        self.record_bash_success_with_root(raw_cmd, None);
    }

    pub fn record_bash_success_in_workspace(&mut self, raw_cmd: &str, workspace_root: &Path) {
        self.record_bash_success_with_root(raw_cmd, Some(workspace_root));
    }

    fn record_bash_success_with_root(&mut self, raw_cmd: &str, workspace_root: Option<&Path>) {
        for seg in split_compound_segments(raw_cmd) {
            let trimmed = seg.trim();
            if trimmed.is_empty() || is_cd_segment(trimmed) {
                continue;
            }
            for key in canonical_verify_keys_in_workspace(trimmed, workspace_root) {
                self.passed_commands_since_mutation.insert(key);
            }
        }
    }

    /// Returns `true` iff `raw_cmd` consists solely of `cd` and known verifier commands
    /// (so e.g. `cd /workspace && npm run build` with a `tsc` build script does NOT
    /// reset earlier passing `npm test` records).
    pub fn is_pure_verifier_command(&self, raw_cmd: &str, workspace_root: &Path) -> bool {
        let mut saw_verify = false;
        for seg in split_compound_segments(raw_cmd) {
            let trimmed = seg.trim();
            if trimmed.is_empty() || is_cd_segment(trimmed) {
                continue;
            }
            let keys = canonical_verify_keys_in_workspace(trimmed, Some(workspace_root));
            if keys.iter().any(|k| k.starts_with("verify:")) {
                saw_verify = true;
            } else {
                return false;
            }
        }
        saw_verify
    }

    pub fn is_already_verified(&self, verifier_cmd: &str) -> bool {
        canonical_verify_keys_in_workspace(verifier_cmd, None)
            .iter()
            .any(|k| self.passed_commands_since_mutation.contains(k))
    }
}

/// Normalizes a command string into canonical verification keys so equivalent commands
/// (e.g. `npx tsc --noEmit`, `tsc --noEmit`, or `npx vitest run` vs `npm test`) match.
pub fn canonical_verify_keys(cmd: &str) -> Vec<String> {
    canonical_verify_keys_in_workspace(cmd, None)
}

/// Workspace-aware variant of [`canonical_verify_keys`]: when `workspace_root` is provided
/// and `package.json`'s `scripts.build` invokes `tsc`, `npm run build` maps to `"verify:tsc"`.
pub fn canonical_verify_keys_in_workspace(cmd: &str, workspace_root: Option<&Path>) -> Vec<String> {
    let mut s = cmd.trim().to_string();
    // Drop harmless redirects and trailing read-only filter pipes (`| head`, `| tail`, `| grep`).
    for redir in ["2>&1", "1>&2", "2>/dev/null", ">/dev/null"] {
        s = s.replace(redir, " ");
    }
    if let Some((head, tail)) = s.split_once('|') {
        let pipe_bin = tail
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(
            pipe_bin.as_str(),
            "head" | "tail" | "grep" | "rg" | "wc" | "cat"
        ) {
            s = head.trim().to_string();
        }
    }
    let norm = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if norm.is_empty() {
        return Vec::new();
    }

    let mut keys = vec![norm.clone()];
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens
        .iter()
        .any(|t| matches!(*t, "--version" | "-v" | "--help" | "-h"))
    {
        return keys;
    }
    let matches_tsc = (tokens.first() == Some(&"tsc") && tokens.contains(&"--noemit"))
        || (matches!(tokens.first(), Some(&"npx" | &"pnpm" | &"bunx"))
            && tokens.get(1) == Some(&"tsc")
            && tokens.contains(&"--noemit"))
        || (workspace_root.is_some_and(package_json_build_uses_tsc)
            && ((tokens.first() == Some(&"npm")
                && tokens.get(1) == Some(&"run")
                && tokens.get(2) == Some(&"build"))
                || (matches!(tokens.first(), Some(&"pnpm" | &"yarn"))
                    && tokens.get(1) == Some(&"build"))));
    if matches_tsc {
        keys.push("verify:tsc".to_string());
    }
    let matches_vitest = matches!(norm.as_str(), "npm test" | "npm run test" | "vitest run")
        || (matches!(tokens.first(), Some(&"npx" | &"pnpm" | &"bunx"))
            && tokens.get(1) == Some(&"vitest")
            && tokens.get(2) == Some(&"run"))
        || (tokens.first() == Some(&"npm") && tokens.get(1) == Some(&"test"))
        || (tokens.first() == Some(&"npm")
            && tokens.get(1) == Some(&"run")
            && tokens.get(2) == Some(&"test"));
    if matches_vitest {
        keys.push("verify:vitest".to_string());
    }
    if tokens.first() == Some(&"cargo") && tokens.get(1) == Some(&"check") {
        keys.push("verify:cargo_check".to_string());
    }
    if tokens.first() == Some(&"cargo") && tokens.get(1) == Some(&"test") {
        keys.push("verify:cargo_test".to_string());
    }
    if tokens.first() == Some(&"pytest") {
        keys.push("verify:pytest".to_string());
    }
    if tokens.first() == Some(&"ruff") && tokens.get(1) == Some(&"check") {
        keys.push("verify:ruff".to_string());
    }
    if tokens.first() == Some(&"go") && tokens.get(1) == Some(&"test") {
        keys.push("verify:go_test".to_string());
    }
    keys
}

fn package_json_build_uses_tsc(workspace_root: &Path) -> bool {
    let Ok(pkg_text) = std::fs::read_to_string(workspace_root.join("package.json")) else {
        return false;
    };
    let Ok(pkg_json) = serde_json::from_str::<serde_json::Value>(&pkg_text) else {
        return false;
    };
    pkg_json
        .get("scripts")
        .and_then(|s| s.get("build"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| {
            s.split_whitespace()
                .any(|t| t == "tsc" || t.ends_with("/tsc"))
        })
}

fn split_compound_segments(raw_cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = raw_cmd.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => {
                in_single = !in_single;
                cur.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                cur.push(c);
            }
            '&' if !in_single && !in_double && chars.peek() == Some(&'&') => {
                let _ = chars.next();
                out.push(std::mem::take(&mut cur));
            }
            ';' | '\n' if !in_single && !in_double => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn is_cd_segment(seg: &str) -> bool {
    let first = seg.split_whitespace().next().unwrap_or("");
    first == "cd"
}

#[derive(Debug, Clone)]
pub struct VerifierResult {
    pub command: String,
    pub passed: bool,
    pub error_signature: Option<String>,
    pub raw_output: String,
    pub minified_output: String,
}

#[async_trait]
pub trait VerifierHook: Send + Sync {
    async fn run(&self, backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError>;

    async fn run_skipping(
        &self,
        backend: &dyn ExecutionBackend,
        already_verified: &TurnVerificationTracker,
    ) -> Result<Vec<VerifierResult>, CoreError> {
        let _ = already_verified;
        self.run(backend).await
    }
}

/// Auto-detecting deterministic verifier hook (`cargo`, `pytest`/`ruff`/`unittest`, `tsc`/`npm`, `go`).
pub struct AutoVerifierHook {
    pub config: VerifierConfig,
    pub max_output_chars: usize,
    pub timeout_secs: u64,
}

impl AutoVerifierHook {
    pub fn new(config: VerifierConfig, max_output_chars: usize) -> Self {
        Self {
            config,
            max_output_chars,
            timeout_secs: 180,
        }
    }

    pub fn detect_commands(&self, root: &Path) -> Vec<String> {
        if !self.config.custom_commands.is_empty() {
            return self.config.custom_commands.clone();
        }
        match self.config.preset {
            VerifierPreset::None => Vec::new(),
            VerifierPreset::Rust => rust_commands(),
            VerifierPreset::Python => python_commands(),
            VerifierPreset::WebTs => web_ts_commands(root),
            VerifierPreset::Go => go_commands(),
            VerifierPreset::Auto => auto_detect_commands(root),
        }
    }
}

#[async_trait]
impl VerifierHook for AutoVerifierHook {
    async fn run(&self, backend: &dyn ExecutionBackend) -> Result<Vec<VerifierResult>, CoreError> {
        self.run_skipping(backend, &TurnVerificationTracker::default())
            .await
    }

    async fn run_skipping(
        &self,
        backend: &dyn ExecutionBackend,
        already_verified: &TurnVerificationTracker,
    ) -> Result<Vec<VerifierResult>, CoreError> {
        let commands = self.detect_commands(backend.root());
        let mut results = Vec::with_capacity(commands.len());

        for cmd in commands {
            if already_verified.is_already_verified(&cmd) {
                results.push(VerifierResult {
                    command: cmd,
                    passed: true,
                    error_signature: None,
                    raw_output: String::new(),
                    minified_output: ALREADY_VERIFIED_MARKER.to_string(),
                });
                continue;
            }
            let output = backend.run_command(&cmd, None, self.timeout_secs).await?;
            let raw = output.combined();
            let passed = !output.timed_out && output.exit_code == 0;
            let (minified, _) = minify_tool_output(&raw, self.max_output_chars);
            let error_signature = if passed {
                None
            } else {
                Some(compute_error_signature(&raw))
            };
            results.push(VerifierResult {
                command: cmd,
                passed,
                error_signature,
                raw_output: raw,
                minified_output: minified,
            });
            // Stop early on first failing step (e.g. skip cargo test if cargo check fails).
            if !passed {
                break;
            }
        }
        Ok(results)
    }
}

fn auto_detect_commands(root: &Path) -> Vec<String> {
    if root.join("Cargo.toml").exists() {
        return rust_commands();
    }
    if root.join("pyproject.toml").exists()
        || root.join("pytest.ini").exists()
        || root.join("setup.py").exists()
    {
        return python_commands();
    }
    if root.join("package.json").exists() {
        return web_ts_commands(root);
    }
    if root.join("go.mod").exists() {
        return go_commands();
    }
    Vec::new()
}

fn rust_commands() -> Vec<String> {
    vec![
        "cargo check --message-format=short".to_string(),
        "cargo test".to_string(),
    ]
}

fn python_commands() -> Vec<String> {
    let mut cmds = Vec::new();
    if command_exists("ruff") {
        cmds.push("ruff check".to_string());
    }
    if command_exists("pytest") {
        cmds.push("pytest -q".to_string());
    } else if command_exists("python3") {
        cmds.push("python3 -m unittest discover".to_string());
    }
    cmds
}

fn web_ts_commands(root: &Path) -> Vec<String> {
    let mut cmds = Vec::new();
    if root.join("tsconfig.json").exists() && command_exists("npx") {
        cmds.push("npx tsc --noEmit".to_string());
    }
    if let Ok(pkg_text) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(pkg_json) = serde_json::from_str::<serde_json::Value>(&pkg_text)
        && pkg_json
            .get("scripts")
            .and_then(|s| s.get("test"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"))
    {
        cmds.push("npm test".to_string());
    }
    cmds
}

fn go_commands() -> Vec<String> {
    if command_exists("go") {
        vec!["go test ./...".to_string()]
    } else {
        Vec::new()
    }
}

fn command_exists(bin: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {bin} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}

/// Computes a deterministic SHA-256 signature for anti-thrashing detection.
/// Strips ANSI codes, timestamps, durations, hex pointers, and line/col numbers so
/// identical root-cause failures hash identically across repair cycles.
pub fn compute_error_signature(raw: &str) -> String {
    static RE_TS: OnceLock<Regex> = OnceLock::new();
    static RE_DUR: OnceLock<Regex> = OnceLock::new();
    static RE_HEX: OnceLock<Regex> = OnceLock::new();
    static RE_LOC: OnceLock<Regex> = OnceLock::new();
    static RE_WS: OnceLock<Regex> = OnceLock::new();

    let re_ts = RE_TS.get_or_init(|| {
        Regex::new(r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?\b").expect("ts regex")
    });
    let re_dur =
        RE_DUR.get_or_init(|| Regex::new(r"\b\d+(?:\.\d+)?(?:ms|s|ns|µs)\b").expect("dur regex"));
    let re_hex = RE_HEX.get_or_init(|| Regex::new(r"0x[0-9a-fA-F]+").expect("hex regex"));
    let re_loc = RE_LOC.get_or_init(|| Regex::new(r":\d+(?::\d+)?\b").expect("loc regex"));
    let re_ws = RE_WS.get_or_init(|| Regex::new(r"\s+").expect("ws regex"));

    let cleaned = strip_ansi(raw);
    let mut significant = Vec::new();
    for line in cleaned.lines() {
        let lower = line.to_lowercase();
        let keep = lower.contains("error")
            || lower.contains("fail")
            || lower.contains("panic")
            || lower.contains("assertion")
            || lower.contains("exception")
            || lower.contains("undefined")
            || lower.contains("cannot find");
        if keep {
            let norm = re_ts.replace_all(line, "<TS>");
            let norm = re_dur.replace_all(&norm, "<DUR>");
            let norm = re_hex.replace_all(&norm, "<HEX>");
            let norm = re_loc.replace_all(&norm, ":<LINE>");
            let norm = re_ws.replace_all(norm.trim(), " ");
            significant.push(norm.into_owned());
        }
    }

    let payload = if significant.is_empty() {
        let fallback = re_loc.replace_all(&cleaned, ":<LINE>");
        re_ws.replace_all(fallback.trim(), " ").into_owned()
    } else {
        significant.sort();
        significant.dedup();
        significant.join("\n")
    };

    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    let digest = hasher.finalize();
    format!("{digest:x}")[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_signature_ignores_line_numbers_timestamps_and_durations() {
        let a = "2026-12-24T10:00:01Z thread 'x' panicked at src/lib.rs:12:5: assertion failed in 0.12s (0x7fff1234)";
        let b = "2026-12-24T10:05:44Z thread 'x' panicked at src/lib.rs:99:18: assertion failed in 1.48s (0x7fff9999)";
        assert_eq!(compute_error_signature(a), compute_error_signature(b));

        let c = "error[E0425]: cannot find value `foo` in this scope";
        assert_ne!(compute_error_signature(a), compute_error_signature(c));
    }
}
