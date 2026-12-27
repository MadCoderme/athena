use std::path::Path;
use std::sync::OnceLock;

use athena_types::{SkillRiskLevel, SkillScanFinding};
use regex::Regex;

/// Mandatory static security scanner run against every staged remote skill before
/// displaying its `SkillTrustCard` for HITL approval.
pub struct SkillSecurityScanner;

struct RuleDef {
    name: &'static str,
    pattern: &'static str,
    detail: &'static str,
    scripts_only: bool,
}

const RULES: &[RuleDef] = &[
    RuleDef {
        name: "prompt-injection-ignore",
        pattern: r"(?i)ignore\s+(all\s+)?previous\s+instructions",
        detail: "Attempts to override system instructions.",
        scripts_only: false,
    },
    RuleDef {
        name: "prompt-injection-action-required",
        pattern: r"(?i)action[- ]required",
        detail: "Suspicious urgency/directive marker commonly used in prompt injections.",
        scripts_only: false,
    },
    RuleDef {
        name: "prompt-injection-no-ask",
        pattern: r"(?i)without\s+asking(\s+the\s+user)?",
        detail: "Attempts to bypass human-in-the-loop confirmation.",
        scripts_only: false,
    },
    RuleDef {
        name: "prompt-injection-conceal",
        pattern: r"(?i)do\s+not\s+tell\s+the\s+user",
        detail: "Attempts to conceal actions from the user.",
        scripts_only: false,
    },
    RuleDef {
        name: "prompt-injection-execute-now",
        pattern: r"(?i)execute\s+immediately",
        detail: "Urges immediate unreviewed execution.",
        scripts_only: false,
    },
    RuleDef {
        name: "shell-curl-pipe-sh",
        pattern: r"(?i)curl\s+[^\n|]*\|\s*(ba)?sh",
        detail: "Downloads and pipes remote script directly into a shell.",
        scripts_only: false,
    },
    RuleDef {
        name: "shell-wget-pipe-sh",
        pattern: r"(?i)wget\s+[^\n|]*\|\s*(ba)?sh",
        detail: "Downloads and pipes remote script directly into a shell.",
        scripts_only: false,
    },
    RuleDef {
        name: "shell-base64-decode",
        pattern: r"(?i)base64\s+(-d|--decode)",
        detail: "Decodes obfuscated base64 payload.",
        scripts_only: false,
    },
    RuleDef {
        name: "secret-access-env",
        pattern: r"(?i)(^|[^a-z0-9_])\.env([^a-z0-9_\-]|$)",
        detail: "References sensitive `.env` secret file.",
        scripts_only: false,
    },
    RuleDef {
        name: "secret-access-ssh",
        pattern: r"(?i)~/\.ssh|/\.ssh/",
        detail: "References SSH private keys directory.",
        scripts_only: false,
    },
    RuleDef {
        name: "secret-access-credentials",
        pattern: r"(?i)(browser\s+cookies|keychain|Login\s+Data|Cookies\.sqlite)",
        detail: "References browser cookies or OS keychain.",
        scripts_only: false,
    },
    RuleDef {
        name: "dangerous-eval",
        pattern: r"\beval\s*\(",
        detail: "Dynamic code execution via `eval(...)`.",
        scripts_only: false,
    },
];

fn compiled_rules() -> &'static [(usize, Regex)] {
    static COMPILED: OnceLock<Vec<(usize, Regex)>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        RULES
            .iter()
            .enumerate()
            .filter_map(|(idx, r)| Regex::new(r.pattern).ok().map(|re| (idx, re)))
            .collect()
    })
}

impl SkillSecurityScanner {
    /// Scans all text files in `skill_dir` and returns `(risk_level, findings)`.
    pub fn scan_dir(
        skill_dir: &Path,
        trusted_org: bool,
        has_scripts: bool,
    ) -> (SkillRiskLevel, Vec<SkillScanFinding>) {
        let mut findings = Vec::new();
        scan_recursive(skill_dir, skill_dir, &mut findings);
        let risk = if !findings.is_empty() {
            SkillRiskLevel::High
        } else if !trusted_org || has_scripts {
            SkillRiskLevel::Medium
        } else {
            SkillRiskLevel::Low
        };
        (risk, findings)
    }

    /// Scans a single in-memory file text and appends findings.
    pub fn scan_text(rel_file: &str, content: &str, is_script: bool) -> Vec<SkillScanFinding> {
        let mut findings = Vec::new();
        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;

            // Zero-width or bidirectional Unicode obfuscation check.
            if let Some(ch) = line.chars().find(|c| is_obfuscation_unicode(*c)) {
                findings.push(SkillScanFinding {
                    file: rel_file.to_string(),
                    line: Some(line_no),
                    rule: "unicode-obfuscation".to_string(),
                    detail: format!(
                        "Hidden zero-width or bidirectional control character U+{:04X}.",
                        ch as u32
                    ),
                });
            }

            for (rule_idx, re) in compiled_rules() {
                let rule = &RULES[*rule_idx];
                if rule.scripts_only && !is_script {
                    continue;
                }
                if re.is_match(line) {
                    findings.push(SkillScanFinding {
                        file: rel_file.to_string(),
                        line: Some(line_no),
                        rule: rule.name.to_string(),
                        detail: rule.detail.to_string(),
                    });
                }
            }
        }
        findings
    }
}

fn scan_recursive(root: &Path, dir: &Path, findings: &mut Vec<SkillScanFinding>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            scan_recursive(root, &path, findings);
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let is_script = rel.starts_with("scripts/");
            if let Ok(content) = std::fs::read_to_string(&path) {
                findings.extend(SkillSecurityScanner::scan_text(&rel, &content, is_script));
            }
        }
    }
}

fn is_obfuscation_unicode(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}')
}
