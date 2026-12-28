use std::collections::BTreeSet;
use std::path::Path;

use athena_types::{SkillMeta, SkillRemoteSearchPolicy, SkillScope, SkillsConfig};
use regex::Regex;
use std::sync::LazyLock;

/// Result of deterministic offline skill-trigger evaluation for a user prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillTriggerDecision {
    /// Trigger 1: An installed `OnDemand` skill matches the task.
    ActivateLocal {
        skill_id: String,
        score: usize,
        hint: String,
    },
    /// Trigger 2: A specialized domain was detected with no covering local skill.
    DomainGap { domain: &'static str, hint: String },
    /// Standard/general task or remote search disabled/manual with no local match.
    None,
}

impl SkillTriggerDecision {
    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::ActivateLocal { hint, .. } | Self::DomainGap { hint, .. } => Some(hint),
            Self::None => Option::None,
        }
    }
}

struct DomainSpec {
    id: &'static str,
    strong_keywords: &'static [&'static str],
    secondary_keywords: &'static [&'static str],
    manifest_files: &'static [&'static str],
    manifest_ext: &'static [&'static str],
    dep_names: &'static [&'static str],
    local_match_tokens: &'static [&'static str],
}

const DOMAIN_SPECS: &[DomainSpec] = &[
    DomainSpec {
        id: "expo-eas",
        strong_keywords: &[
            "expo eas",
            "eas build",
            "eas submit",
            "expo-router",
            "expo-doctor",
            "expo go",
            "expo sdk",
        ],
        secondary_keywords: &[
            "expo",
            "native build",
            "react native",
            "app config",
            "ios build",
            "android build",
            "ota update",
        ],
        manifest_files: &["eas.json", "app.json", "app.config.js", "app.config.ts"],
        manifest_ext: &[],
        dep_names: &["expo", "expo-router", "eas-cli"],
        local_match_tokens: &["expo", "eas"],
    },
    DomainSpec {
        id: "stripe",
        strong_keywords: &[
            "stripe sdk",
            "stripe checkout",
            "stripe webhook",
            "stripe api",
            "stripe billing",
            "stripe cli",
            "paymentintent",
            "checkout session",
        ],
        secondary_keywords: &[
            "stripe",
            "webhook",
            "billing",
            "subscription",
            "checkout",
            "invoice",
            "payment",
        ],
        manifest_files: &[],
        manifest_ext: &[],
        dep_names: &["stripe", "@stripe/stripe-js", "@stripe/react-stripe-js"],
        local_match_tokens: &["stripe"],
    },
    DomainSpec {
        id: "playwright",
        strong_keywords: &["playwright", "playwright.config"],
        secondary_keywords: &["e2e test", "browser test", "end-to-end test", "page object"],
        manifest_files: &[
            "playwright.config.ts",
            "playwright.config.js",
            "playwright.config.mjs",
        ],
        manifest_ext: &[],
        dep_names: &["@playwright/test", "playwright"],
        local_match_tokens: &["playwright"],
    },
    DomainSpec {
        id: "terraform",
        strong_keywords: &[
            "terraform plan",
            "terraform apply",
            "terraform state",
            "terraform module",
            "terraform provider",
            "tfvars",
            "tfstate",
        ],
        secondary_keywords: &[
            "terraform",
            "iac",
            "infrastructure as code",
            "provider block",
            "remote state",
            "module",
        ],
        manifest_files: &["main.tf", "terraform.tf", "versions.tf"],
        manifest_ext: &[".tf", ".tfvars"],
        dep_names: &[],
        local_match_tokens: &["terraform", "opentofu"],
    },
    DomainSpec {
        id: "kubernetes",
        strong_keywords: &[
            "kubernetes",
            "k8s",
            "helm chart",
            "kubectl",
            "kustomize",
            "ingress",
        ],
        secondary_keywords: &[
            "deployment yaml",
            "statefulset",
            "daemonset",
            "pod",
            "namespace",
            "configmap",
        ],
        manifest_files: &["Chart.yaml", "kustomization.yaml", "helmfile.yaml"],
        manifest_ext: &[],
        dep_names: &["@kubernetes/client-node"],
        local_match_tokens: &["kubernetes", "k8s", "helm"],
    },
    DomainSpec {
        id: "docker",
        strong_keywords: &[
            "dockerfile",
            "docker compose",
            "docker-compose",
            "docker build",
            "containerize",
        ],
        secondary_keywords: &[
            "docker",
            "container image",
            "multi-stage build",
            "entrypoint",
        ],
        manifest_files: &[
            "Dockerfile",
            "docker-compose.yml",
            "docker-compose.yaml",
            "compose.yaml",
        ],
        manifest_ext: &[],
        dep_names: &[],
        local_match_tokens: &["docker", "container"],
    },
    DomainSpec {
        id: "prisma",
        strong_keywords: &["prisma", "schema.prisma", "prisma migrate", "prisma client"],
        secondary_keywords: &["orm migration", "seed script", "db push", "migration"],
        manifest_files: &["prisma/schema.prisma", "schema.prisma"],
        manifest_ext: &[".prisma"],
        dep_names: &["prisma", "@prisma/client"],
        local_match_tokens: &["prisma"],
    },
    DomainSpec {
        id: "supabase",
        strong_keywords: &["supabase", "row level security", "supabase edge function"],
        secondary_keywords: &[
            "rls policy",
            "auth trigger",
            "realtime channel",
            "storage bucket",
        ],
        manifest_files: &["supabase/config.toml"],
        manifest_ext: &[],
        dep_names: &["@supabase/supabase-js", "@supabase/ssr"],
        local_match_tokens: &["supabase"],
    },
    DomainSpec {
        id: "graphql",
        strong_keywords: &[
            "graphql",
            "apollo server",
            "apollo client",
            "gqlgen",
            "typegraphql",
        ],
        secondary_keywords: &[
            "resolver",
            "federation",
            "subgraph",
            "mutation schema",
            "codegen",
        ],
        manifest_files: &["codegen.ts", "codegen.yml", ".graphqlrc.yml"],
        manifest_ext: &[".graphql", ".gql"],
        dep_names: &["graphql", "@apollo/server", "@apollo/client", "urql"],
        local_match_tokens: &["graphql", "apollo"],
    },
    DomainSpec {
        id: "oauth",
        strong_keywords: &[
            "oauth",
            "oauth2",
            "oidc",
            "openid connect",
            "pkce",
            "nextauth",
            "auth.js",
        ],
        secondary_keywords: &[
            "refresh token",
            "callback url",
            "sso",
            "saml",
            "jwt issuer",
            "jwks",
        ],
        manifest_files: &[],
        manifest_ext: &[],
        dep_names: &["next-auth", "@auth/core", "passport-oauth2", "oauth4webapi"],
        local_match_tokens: &["oauth", "oidc", "openid", "nextauth"],
    },
    DomainSpec {
        id: "pdf-docx",
        strong_keywords: &[
            "docx",
            "pdf generation",
            "pdf parse",
            "pdf extraction",
            "xlsx",
            "pptx",
            "word document",
        ],
        secondary_keywords: &[
            "pdf",
            "spreadsheet",
            "report export",
            "mail merge",
            "document conversion",
        ],
        manifest_files: &[],
        manifest_ext: &[],
        dep_names: &[
            "pdfkit",
            "pdf-parse",
            "pypdf",
            "python-docx",
            "docx",
            "openpyxl",
            "reportlab",
            "weasyprint",
        ],
        local_match_tokens: &["pdf", "docx", "xlsx", "pptx"],
    },
    DomainSpec {
        id: "security-audit",
        strong_keywords: &[
            "security audit",
            "penetration test",
            "pentest",
            "owasp",
            "threat model",
            "vulnerability scan",
            "cve audit",
        ],
        secondary_keywords: &[
            "sql injection",
            "xss",
            "csrf",
            "ssrf",
            "rbac audit",
            "hardening",
        ],
        manifest_files: &[],
        manifest_ext: &[],
        dep_names: &[],
        local_match_tokens: &["security", "owasp", "pentest", "audit"],
    },
    DomainSpec {
        id: "aws-cdk",
        strong_keywords: &[
            "aws cdk",
            "cdk synth",
            "cdk deploy",
            "cloudformation",
            "aws-cdk",
        ],
        secondary_keywords: &["construct stack", "iam policy", "lambda stack", "s3 bucket"],
        manifest_files: &["cdk.json"],
        manifest_ext: &[],
        dep_names: &["aws-cdk-lib", "aws-cdk", "@aws-cdk/core"],
        local_match_tokens: &["aws-cdk", "cdk", "cloudformation"],
    },
    DomainSpec {
        id: "nextjs-app-router",
        strong_keywords: &[
            "nextjs",
            "next.js",
            "app router",
            "server action",
            "route handler",
            "next/navigation",
        ],
        secondary_keywords: &[
            "rsc",
            "server component",
            "middleware.ts",
            "revalidatepath",
            "isr",
        ],
        manifest_files: &["next.config.js", "next.config.mjs", "next.config.ts"],
        manifest_ext: &[],
        dep_names: &["next"],
        local_match_tokens: &["nextjs", "next"],
    },
    DomainSpec {
        id: "tauri",
        strong_keywords: &["tauri", "tauri.conf.json", "tauri command", "src-tauri"],
        secondary_keywords: &["ipc invoke", "desktop tray", "webview window", "updater"],
        manifest_files: &["src-tauri/tauri.conf.json", "tauri.conf.json"],
        manifest_ext: &[],
        dep_names: &["@tauri-apps/api", "@tauri-apps/cli", "tauri"],
        local_match_tokens: &["tauri"],
    },
];

const STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "that",
    "this",
    "from",
    "into",
    "your",
    "have",
    "when",
    "what",
    "where",
    "which",
    "will",
    "should",
    "would",
    "could",
    "make",
    "code",
    "file",
    "files",
    "app",
    "use",
    "using",
    "used",
    "add",
    "fix",
    "new",
    "run",
    "test",
    "tests",
    "help",
    "task",
    "work",
    "build",
    "write",
    "create",
    "update",
    "check",
    "data",
    "list",
    "info",
    "all",
    "are",
    "was",
    "were",
    "not",
    "but",
    "can",
    "how",
    "why",
    "who",
    "you",
    "our",
    "its",
    "skill",
    "skills",
    "guide",
    "rules",
    "rule",
    "best",
    "practices",
    "helper",
    "tool",
    "tools",
    "mode",
    "setup",
    "config",
    "project",
    "repo",
    "api",
    "web",
    "dev",
    "src",
    "md",
    "ts",
    "js",
    "rs",
    "py",
];

const LOCAL_MATCH_THRESHOLD: usize = 6;

static RE_PRISMA_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bP[1-3]\d{3}\b").expect("prisma code regex"));
static RE_TSC_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bTS\d{4}:").expect("tsc code regex"));
static RE_RUSTC_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"error\[E\d{4}\]").expect("rustc code regex"));

/// Deterministic 3-trigger skill decision engine (offline for Triggers 1 & 2,
/// deterministic signature matching for Trigger 3).
pub struct SkillTriggerEngine;

impl SkillTriggerEngine {
    /// Evaluates Trigger 1 (local catalog match) and Trigger 2 (specialized domain gap)
    /// completely offline in sub-millisecond time.
    pub fn evaluate_prompt(
        prompt: &str,
        workspace_root: &Path,
        installed: &[SkillMeta],
        cfg: &SkillsConfig,
    ) -> SkillTriggerDecision {
        // Trigger 1: Local catalog match suppresses remote search.
        if let Some((skill_id, score)) = Self::match_local_skill(prompt, installed) {
            return SkillTriggerDecision::ActivateLocal {
                hint: format_local_hint(&skill_id),
                skill_id,
                score,
            };
        }

        // Trigger 2: Specialized domain gap detection (prompt + workspace manifests).
        let Some(domain_id) = Self::detect_prompt_domain(prompt, workspace_root) else {
            return SkillTriggerDecision::None;
        };

        // If any local skill already covers this domain, prefer local activation.
        if let Some(local) = find_covering_local_skill(domain_id, installed) {
            return SkillTriggerDecision::ActivateLocal {
                hint: format_local_hint(&local.id),
                skill_id: local.id.clone(),
                score: LOCAL_MATCH_THRESHOLD,
            };
        }

        // Respect remote_search policy: Off and Manual emit no domain-gap hints.
        if matches!(
            cfg.remote_search,
            SkillRemoteSearchPolicy::Off | SkillRemoteSearchPolicy::Manual
        ) {
            return SkillTriggerDecision::None;
        }

        SkillTriggerDecision::DomainGap {
            domain: domain_id,
            hint: format_domain_gap_hint(domain_id),
        }
    }

    /// Trigger 1: scores installed `SkillScope::OnDemand` skills against `prompt`.
    /// Returns `(skill_id, score)` for the best match with `score >= 6` (tie-break by `id`).
    pub fn match_local_skill(prompt: &str, installed: &[SkillMeta]) -> Option<(String, usize)> {
        let norm_prompt = normalize_phrase(prompt);
        if norm_prompt.is_empty() {
            return None;
        }
        let prompt_words: BTreeSet<&str> = norm_prompt.split(' ').collect();

        let mut best: Option<(&str, usize)> = None;
        for skill in installed {
            if skill.scope != SkillScope::OnDemand {
                continue;
            }
            let score = score_skill(&norm_prompt, &prompt_words, skill);
            if score < LOCAL_MATCH_THRESHOLD {
                continue;
            }
            match best {
                None => best = Some((skill.id.as_str(), score)),
                Some((best_id, best_score)) => {
                    if score > best_score || (score == best_score && skill.id.as_str() < best_id) {
                        best = Some((skill.id.as_str(), score));
                    }
                }
            }
        }
        best.map(|(id, score)| (id.to_string(), score))
    }

    fn detect_prompt_domain(prompt: &str, workspace_root: &Path) -> Option<&'static str> {
        static RE_ANALOGY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)\b[a-z0-9_]+-(?:style|like|inspired)\b").expect("analogy regex")
        });
        let stripped = RE_ANALOGY.replace_all(prompt, " ");
        let norm_prompt = normalize_phrase(&stripped);
        if norm_prompt.is_empty() {
            return None;
        }

        // First pass: strong keyword match anywhere in prompt.
        for spec in DOMAIN_SPECS {
            if spec
                .strong_keywords
                .iter()
                .any(|kw| contains_phrase(&norm_prompt, kw))
            {
                return Some(spec.id);
            }
        }

        // Second pass: secondary keyword match corroborated by local workspace manifests.
        let snapshot = WorkspaceManifests::load(workspace_root);
        for spec in DOMAIN_SPECS {
            let has_secondary = spec
                .secondary_keywords
                .iter()
                .any(|kw| contains_phrase(&norm_prompt, kw));
            if has_secondary && snapshot.matches_spec(spec) {
                return Some(spec.id);
            }
        }

        None
    }
}

/// Returns an installed `OnDemand` skill covering `domain`, if any.
pub fn find_covering_local_skill<'a>(
    domain: &str,
    installed: &'a [SkillMeta],
) -> Option<&'a SkillMeta> {
    let domain_norm = normalize_phrase(domain);
    let mut match_tokens: Vec<String> = Vec::new();

    if let Some(spec) = DOMAIN_SPECS.iter().find(|s| s.id == domain) {
        for tok in spec.local_match_tokens {
            match_tokens.push(normalize_phrase(tok));
        }
    } else {
        match_tokens.push(domain_norm.clone());
        for tok in domain_norm.split(' ') {
            if tok.len() >= 3 && !is_stopword(tok) {
                match_tokens.push(tok.to_string());
            }
        }
    }

    installed
        .iter()
        .filter(|s| s.scope == SkillScope::OnDemand)
        .find(|s| {
            let id_norm = normalize_phrase(&s.id);
            let name_norm = normalize_phrase(&s.name);
            let id_words: BTreeSet<&str> = id_norm.split(' ').collect();
            let name_words: BTreeSet<&str> = name_norm.split(' ').collect();
            let tag_norms: Vec<String> = s.tags.iter().map(|t| normalize_phrase(t)).collect();

            if id_norm == domain_norm || name_norm == domain_norm {
                return true;
            }
            if tag_norms.iter().any(|t| t == &domain_norm) {
                return true;
            }
            match_tokens.iter().any(|tok| {
                tok == &id_norm
                    || id_words.contains(tok.as_str())
                    || name_words.contains(tok.as_str())
                    || tag_norms.iter().any(|t| {
                        t == tok
                            || t.split(' ').any(|w| w == tok.as_str())
                            || contains_phrase(t, tok)
                    })
            })
        })
}

/// Trigger 3: deterministically maps a failing verifier command and raw output
/// to a framework/tool domain slug for skill-guided repair recovery.
/// Returns `None` for generic or unknown errors so normal escalation proceeds untouched.
pub fn detect_verifier_error_domain(command: &str, raw_output: &str) -> Option<&'static str> {
    let cmd = command.to_lowercase();
    let out = raw_output.to_lowercase();

    if cmd.contains("expo-doctor")
        || cmd.contains("eas build")
        || cmd.contains("eas ")
        || cmd.contains("expo ")
        || cmd == "expo"
        || out.contains("expo-doctor")
        || out.contains("eas build")
    {
        return Some("expo-eas");
    }
    if cmd.contains("prisma") || out.contains("prisma") || RE_PRISMA_CODE.is_match(raw_output) {
        return Some("prisma");
    }
    if cmd.contains("playwright") || out.contains("playwright") {
        return Some("playwright");
    }
    if cmd.contains("vitest") || out.contains("vitest") {
        return Some("vitest");
    }
    if cmd.contains("terraform") || out.contains("terraform") {
        return Some("terraform");
    }
    if cmd.contains("docker") || out.contains("docker compose") || out.contains("dockerfile") {
        return Some("docker");
    }
    if cmd.contains("tauri") || out.contains("tauri") {
        return Some("tauri");
    }
    if cmd.contains("stripe") || out.contains("stripe") {
        return Some("stripe");
    }
    if cmd.contains("tsc") || RE_TSC_CODE.is_match(raw_output) {
        return Some("typescript");
    }
    if cmd.contains("cargo") || cmd.contains("rustc") || RE_RUSTC_CODE.is_match(raw_output) {
        return Some("rust");
    }
    if cmd.contains("pytest") || cmd.contains("ruff") {
        return Some("python");
    }

    None
}

fn score_skill(norm_prompt: &str, prompt_words: &BTreeSet<&str>, skill: &SkillMeta) -> usize {
    let mut score = 0usize;

    let id_norm = normalize_phrase(&skill.id);
    let name_norm = normalize_phrase(&skill.name);
    if (!id_norm.is_empty() && contains_phrase(norm_prompt, &id_norm))
        || (!name_norm.is_empty() && contains_phrase(norm_prompt, &name_norm))
    {
        score += 12;
    }

    // Exact tag matches (+6 each, deduped across normalized tag strings).
    let mut matched_tags = BTreeSet::new();
    for tag in &skill.tags {
        let tn = normalize_phrase(tag);
        if !tn.is_empty()
            && !matched_tags.contains(&tn)
            && (contains_phrase(norm_prompt, &tn) || prompt_words.contains(tn.as_str()))
        {
            matched_tags.insert(tn);
            score += 6;
        }
    }

    // Non-stopword segments from id/name (+5 each, deduped).
    let mut id_name_segments = BTreeSet::new();
    for seg in id_norm.split(' ').chain(name_norm.split(' ')) {
        if seg.len() >= 3 && !is_stopword(seg) {
            id_name_segments.insert(seg);
        }
    }
    for seg in id_name_segments {
        if prompt_words.contains(seg) {
            score += 5;
        }
    }

    // Significant words from description (+2 each, deduped).
    let desc_norm = normalize_phrase(&skill.description);
    let mut desc_words = BTreeSet::new();
    for w in desc_norm.split(' ') {
        if w.len() >= 4 && !is_stopword(w) {
            desc_words.insert(w);
        }
    }
    for w in desc_words {
        if prompt_words.contains(w) {
            score += 2;
        }
    }

    score
}

fn format_local_hint(skill_id: &str) -> String {
    format!(
        "[skill-hint: installed skill '{skill_id}' matches this task; call activate_skill(\"{skill_id}\").]"
    )
}

fn format_domain_gap_hint(domain: &str) -> String {
    format!(
        "[skill-hint: specialized domain '{domain}' has no installed skill; call search_skills(\"{domain}\") if specialized guidance is needed.]"
    )
}

fn normalize_phrase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim_end().to_string()
}

fn contains_phrase(norm_haystack: &str, raw_needle: &str) -> bool {
    let needle = normalize_phrase(raw_needle);
    if needle.is_empty() || norm_haystack.is_empty() {
        return false;
    }
    if norm_haystack == needle {
        return true;
    }
    let haystack_padded = format!(" {norm_haystack} ");
    let needle_padded = format!(" {needle} ");
    haystack_padded.contains(&needle_padded)
}

fn is_stopword(w: &str) -> bool {
    STOPWORDS.contains(&w)
}

struct WorkspaceManifests {
    root: std::path::PathBuf,
    root_entries: Vec<String>,
    manifest_text: String,
}

impl WorkspaceManifests {
    fn load(root: &Path) -> Self {
        let root_entries = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .collect();

        let mut manifest_text = String::new();
        for name in ["package.json", "Cargo.toml", "pyproject.toml", "app.json"] {
            let path = root.join(name);
            if let Ok(content) = std::fs::read_to_string(&path) {
                let capped: String = content.chars().take(16_000).collect();
                manifest_text.push_str(&capped.to_lowercase());
                manifest_text.push('\n');
            }
        }

        Self {
            root: root.to_path_buf(),
            root_entries,
            manifest_text,
        }
    }

    fn matches_spec(&self, spec: &DomainSpec) -> bool {
        if spec
            .manifest_files
            .iter()
            .any(|rel| self.root.join(rel).is_file())
        {
            return true;
        }
        if spec.manifest_ext.iter().any(|ext| {
            self.root_entries
                .iter()
                .any(|entry| entry.to_lowercase().ends_with(ext))
        }) {
            return true;
        }
        spec.dep_names.iter().any(|dep| {
            let needle = dep.to_lowercase();
            // Require quoted dep key in JSON/TOML or explicit key token to avoid substring noise.
            self.manifest_text.contains(&format!("\"{needle}\""))
                || self.manifest_text.contains(&format!("'{needle}'"))
                || self.manifest_text.contains(&format!("\n{needle} "))
                || self.manifest_text.contains(&format!("\n{needle}="))
        })
    }
}
