use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

/// Structured diagnosis produced by [`SelfHealController`] when the agent loops or stalls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealDiagnosis {
    /// File hash bounced `A -> B -> A` (reverting its own change).
    FileOscillation { path: String },
    /// Repeated no-op edits producing the identical file hash.
    NoopEdits { path: String, count: usize },
    /// Same normalized verifier error signature repeated across cycles.
    RepeatedErrorSignature { signature: String, count: usize },
}

impl HealDiagnosis {
    pub fn summary(&self) -> String {
        match self {
            Self::FileOscillation { path } => {
                format!("File oscillation detected on `{path}` (state bounced A -> B -> A).")
            }
            Self::NoopEdits { path, count } => {
                format!("No-op edits detected on `{path}` ({count} unchanged consecutive writes).")
            }
            Self::RepeatedErrorSignature { signature, count } => {
                format!("Repeated verifier error signature `{signature}` ({count}x).")
            }
        }
    }
}

/// Tracks edit hash trajectories and verifier error signatures to detect thrashing early.
#[derive(Debug, Default, Clone)]
pub struct SelfHealController {
    file_hashes: HashMap<String, Vec<[u8; 32]>>,
    noop_counts: HashMap<String, usize>,
    error_counts: HashMap<String, usize>,
    diagnoses: Vec<HealDiagnosis>,
}

impl SelfHealController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the post-edit SHA-256 hash for `path`.
    /// Returns a [`HealDiagnosis`] on `A -> B -> A` oscillation or `>= 2` consecutive no-op edits.
    pub fn record_file_hash(&mut self, path: &str, hash: [u8; 32]) -> Option<HealDiagnosis> {
        let hist = self.file_hashes.entry(path.to_string()).or_default();
        if hist.last() == Some(&hash) {
            let count = self.noop_counts.entry(path.to_string()).or_insert(0);
            *count += 1;
            if *count >= 2 {
                let diag = HealDiagnosis::NoopEdits {
                    path: path.to_string(),
                    count: *count,
                };
                self.push_unique(diag.clone());
                return Some(diag);
            }
            return None;
        }

        self.noop_counts.insert(path.to_string(), 0);
        hist.push(hash);

        let len = hist.len();
        if len >= 3 && hist[len - 3] == hash && hist[len - 2] != hash {
            let diag = HealDiagnosis::FileOscillation {
                path: path.to_string(),
            };
            self.push_unique(diag.clone());
            return Some(diag);
        }
        None
    }

    /// Records a normalized verifier error signature.
    /// Returns [`HealDiagnosis::RepeatedErrorSignature`] when seen `>= 2` times.
    pub fn record_error_signature(&mut self, signature: &str) -> Option<HealDiagnosis> {
        if signature.trim().is_empty() {
            return None;
        }
        let count = self.error_counts.entry(signature.to_string()).or_insert(0);
        *count += 1;
        if *count >= 2 {
            let diag = HealDiagnosis::RepeatedErrorSignature {
                signature: signature.to_string(),
                count: *count,
            };
            self.push_unique(diag.clone());
            return Some(diag);
        }
        None
    }

    pub fn diagnoses(&self) -> &[HealDiagnosis] {
        &self.diagnoses
    }

    /// Renders a concise pivot instruction block for repair/escalation prompts.
    pub fn format_pivot_diagnosis(&self) -> Option<String> {
        if self.diagnoses.is_empty() {
            return None;
        }
        let mut out = String::from("### Self-Heal Pivot Diagnosis\n");
        for d in &self.diagnoses {
            out.push_str("- ");
            out.push_str(&d.summary());
            out.push('\n');
        }
        out.push_str(
            "Action: Do NOT repeat the prior edit pattern. Step back, re-read the failing contract, and address the root cause with a different strategy.\n",
        );
        Some(out)
    }

    fn push_unique(&mut self, diag: HealDiagnosis) {
        if !self.diagnoses.contains(&diag) {
            self.diagnoses.push(diag);
        }
    }
}

/// Deterministic classification of a verifier failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifierFailureClass {
    MissingDependency {
        package: String,
        suggested_install: String,
        detail: String,
    },
    PortOrLockError {
        detail: String,
    },
    CodeError,
}

impl VerifierFailureClass {
    pub fn format_diagnosis(&self) -> Option<String> {
        match self {
            Self::MissingDependency {
                package,
                suggested_install,
                detail,
            } => Some(format!(
                "### Self-Heal Diagnosis: Missing Dependency\nMissing: `{package}` ({detail})\nSuggested fix: run `{suggested_install}` (requires user approval if outside Tier 0) or update imports/manifests if the dependency is unused.\n"
            )),
            Self::PortOrLockError { detail } => Some(format!(
                "### Self-Heal Diagnosis: Port / Lock Contention\nDetected: {detail}\nSuggested fix: free the bound port or stale lock file, or use an ephemeral port (`0`) in tests instead of editing unrelated code.\n"
            )),
            Self::CodeError => None,
        }
    }
}

/// Classifies a verifier failure deterministically into missing dependency, port/lock contention,
/// or ordinary code error. Relative Node imports (`./`, `../`) are explicitly treated as `CodeError`.
pub fn classify_verifier_failure(command: &str, raw_output: &str) -> VerifierFailureClass {
    static NODE_MISSING_RE: OnceLock<Regex> = OnceLock::new();
    static PY_MISSING_RE: OnceLock<Regex> = OnceLock::new();
    static CARGO_MISSING_RE: OnceLock<Regex> = OnceLock::new();
    static CMD_NOT_FOUND_RE: OnceLock<Regex> = OnceLock::new();

    let node_re = NODE_MISSING_RE
        .get_or_init(|| Regex::new(r#"Cannot find module ['"]([^'"]+)['"]"#).expect("valid regex"));
    for cap in node_re.captures_iter(raw_output) {
        let raw_mod = cap[1].trim();
        if raw_mod.starts_with("./") || raw_mod.starts_with("../") || raw_mod.starts_with('/') {
            continue;
        }
        let pkg = if raw_mod.starts_with('@') {
            let mut parts = raw_mod.splitn(3, '/');
            match (parts.next(), parts.next()) {
                (Some(scope), Some(name)) => format!("{scope}/{name}"),
                _ => raw_mod.to_string(),
            }
        } else {
            raw_mod.split('/').next().unwrap_or(raw_mod).to_string()
        };
        return VerifierFailureClass::MissingDependency {
            suggested_install: format!("npm install {pkg}"),
            detail: format!("Cannot find module '{raw_mod}'"),
            package: pkg,
        };
    }

    let py_re = PY_MISSING_RE.get_or_init(|| {
        Regex::new(r#"ModuleNotFoundError:\s*No module named ['"]([^'"]+)['"]"#)
            .expect("valid regex")
    });
    if let Some(cap) = py_re.captures(raw_output) {
        let raw_mod = cap[1].trim();
        let pkg = raw_mod.split('.').next().unwrap_or(raw_mod).to_string();
        return VerifierFailureClass::MissingDependency {
            suggested_install: format!("pip install {pkg}"),
            detail: format!("ModuleNotFoundError: No module named '{raw_mod}'"),
            package: pkg,
        };
    }

    let cargo_re = CARGO_MISSING_RE
        .get_or_init(|| Regex::new(r#"no matching package named `([^`]+)`"#).expect("valid regex"));
    if let Some(cap) = cargo_re.captures(raw_output) {
        let pkg = cap[1].trim().to_string();
        return VerifierFailureClass::MissingDependency {
            suggested_install: format!("cargo add {pkg}"),
            detail: format!("no matching package named `{pkg}`"),
            package: pkg,
        };
    }

    let cmd_re = CMD_NOT_FOUND_RE.get_or_init(|| {
        Regex::new(r#"(?m)(?:^|[\s:/])([A-Za-z0-9._-]+):\s*(?:line \d+:\s*)?command not found"#)
            .expect("valid regex")
    });
    if let Some(cap) = cmd_re.captures(raw_output) {
        let bin = cap[1].trim().to_string();
        return VerifierFailureClass::MissingDependency {
            suggested_install: format!("install `{bin}` or ensure it is on PATH (for `{command}`)"),
            detail: format!("`{bin}` command not found"),
            package: bin,
        };
    }

    let lower = raw_output.to_lowercase();
    for marker in [
        "eaddrinuse",
        "address already in use",
        "index.lock",
        "database is locked",
    ] {
        if lower.contains(marker) {
            return VerifierFailureClass::PortOrLockError {
                detail: format!("matched `{marker}` during `{command}`"),
            };
        }
    }

    VerifierFailureClass::CodeError
}
