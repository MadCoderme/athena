use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use athena_types::{
    BrowserConfig, BrowserExternalPolicy, BudgetKind, ExtensionTrustCard, PermissionDecision,
    PermissionRequest, PlanDecision, RiskTier, SkillRiskLevel, SkillTrustCard, UserAnswer,
    UserQuestion,
};
use serde_json::Value;

use crate::CoreError;

/// Unified human-in-the-loop trait shared by CLI, CI/bench auto-policy, and future GUI.
#[async_trait]
pub trait InteractionHandler: Send + Sync {
    async fn confirm_action(&self, req: PermissionRequest)
    -> Result<PermissionDecision, CoreError>;
    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError>;
    async fn confirm_extension_install(
        &self,
        card: ExtensionTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        // Default bridge so existing InteractionHandler impls continue compiling seamlessly.
        let as_skill = SkillTrustCard {
            id: card.id,
            name: card.name,
            source_repo: card.source,
            skill_path: card.format.as_str().to_string(),
            commit_sha: card.commit_sha.unwrap_or_else(|| "local".to_string()),
            trusted: card.trusted,
            risk_level: card.risk_level,
            bundled_files: card.components_summary,
            has_scripts: card.permissions.requests_elevated_access(),
            findings: card.findings,
        };
        self.confirm_skill_install(as_skill).await
    }
    async fn ask_user(&self, req: UserQuestion) -> Result<UserAnswer, CoreError>;
    async fn review_plan(&self, plan_md: &str, plan_path: &Path)
    -> Result<PlanDecision, CoreError>;
    async fn confirm_continue_budget(
        &self,
        _kind: BudgetKind,
        _current: &str,
        _limit: &str,
    ) -> Result<bool, CoreError> {
        Ok(false)
    }
}

/// Non-interactive policy handler for `--yes`, `athena bench`, and non-TTY CI runs.
/// Strictly denies `High`-risk remote skills unless explicitly opted in.
#[derive(Debug, Clone)]
pub struct AutoPolicyHandler {
    pub allow_tier1: bool,
    pub allow_tier2: bool,
    pub allow_high_risk_skills: bool,
}

impl AutoPolicyHandler {
    /// Default safe non-interactive policy used when tests/bench construct `WorkflowEngine`
    /// without overriding `interaction` (matches previous autonomous V1 behavior while
    /// still blocking high-risk remote skills).
    pub fn workspace_default() -> Self {
        Self {
            allow_tier1: true,
            allow_tier2: true,
            allow_high_risk_skills: false,
        }
    }

    /// Policy for `--yes` CLI flag: allows Tier 1 & Tier 2 actions, still blocks High-risk skills.
    pub fn allow_all_safe() -> Self {
        Self {
            allow_tier1: true,
            allow_tier2: true,
            allow_high_risk_skills: false,
        }
    }

    /// Strict CI / non-TTY policy: allows Tier 1 if configured, denies Tier 2 and High-risk skills.
    pub fn strict_non_tty(allow_tier1: bool) -> Self {
        Self {
            allow_tier1,
            allow_tier2: false,
            allow_high_risk_skills: false,
        }
    }
}

#[async_trait]
impl InteractionHandler for AutoPolicyHandler {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        let allowed = match req.tier {
            RiskTier::Tier0 => true,
            RiskTier::Tier1 => self.allow_tier1,
            RiskTier::Tier2 => self.allow_tier2,
        };
        if allowed {
            Ok(PermissionDecision::AllowOnce)
        } else {
            Ok(PermissionDecision::DenyWithReason(format!(
                "Blocked `{}` in non-interactive mode (requires interactive confirmation).",
                req.tool_name
            )))
        }
    }

    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        if card.risk_level == SkillRiskLevel::High && !self.allow_high_risk_skills {
            return Ok(PermissionDecision::DenyWithReason(format!(
                "Refused high-risk skill `{}` automatically ({} security finding(s)).",
                card.id,
                card.findings.len()
            )));
        }
        if self.allow_tier2 && card.risk_level != SkillRiskLevel::High {
            Ok(PermissionDecision::AllowOnce)
        } else {
            Ok(PermissionDecision::DenyWithReason(format!(
                "Skill install `{}` requires interactive approval.",
                card.id
            )))
        }
    }

    async fn confirm_extension_install(
        &self,
        card: ExtensionTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        if card.risk_level == SkillRiskLevel::High && !self.allow_high_risk_skills {
            return Ok(PermissionDecision::DenyWithReason(format!(
                "Refused high-risk extension `{}` automatically ({} security finding(s)).",
                card.id,
                card.findings.len()
            )));
        }
        if self.allow_tier2 && card.risk_level != SkillRiskLevel::High {
            Ok(PermissionDecision::AllowOnce)
        } else {
            Ok(PermissionDecision::DenyWithReason(format!(
                "Extension install `{}` requires interactive approval.",
                card.id
            )))
        }
    }

    async fn ask_user(&self, req: UserQuestion) -> Result<UserAnswer, CoreError> {
        let fallback = req
            .options
            .first()
            .cloned()
            .unwrap_or_else(|| "Proceed with safest reasonable default.".to_string());
        Ok(UserAnswer {
            selected_index: if req.options.is_empty() {
                None
            } else {
                Some(0)
            },
            text: fallback,
        })
    }

    async fn review_plan(
        &self,
        _plan_md: &str,
        _plan_path: &Path,
    ) -> Result<PlanDecision, CoreError> {
        Ok(PlanDecision::Approve)
    }

    async fn confirm_continue_budget(
        &self,
        _kind: BudgetKind,
        _current: &str,
        _limit: &str,
    ) -> Result<bool, CoreError> {
        Ok(false)
    }
}

/// Thread-safe session allowlist matching exact tool names or command prefixes (`gcc *`).
#[derive(Debug, Default)]
pub struct SessionAllowlist {
    patterns: Mutex<BTreeSet<String>>,
}

impl SessionAllowlist {
    pub fn add(&self, pattern: impl Into<String>) {
        let cleaned = pattern.into().trim().to_string();
        if !cleaned.is_empty()
            && let Ok(mut guard) = self.patterns.lock()
        {
            guard.insert(cleaned);
        }
    }

    pub fn is_allowed(&self, tool_name: &str, candidate_pattern: &str) -> bool {
        let Ok(guard) = self.patterns.lock() else {
            return false;
        };
        guard.iter().any(|pat| {
            if pat == tool_name || pat == candidate_pattern {
                return true;
            }
            if let Some(prefix) = pat.strip_suffix('*') {
                let prefix = prefix.trim();
                return candidate_pattern.starts_with(prefix) || tool_name.starts_with(prefix);
            }
            false
        })
    }
}

/// Result of analyzing a shell command for risk tier and safe session allowlist eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashClassification {
    pub tier: RiskTier,
    pub session_pattern: Option<String>,
    pub detail: Option<String>,
}

/// Strict quote-aware shell-segment risk classifier.
/// - Returns `Tier0` ONLY when every segment passes all disqualifiers AND matches a
///   harmless read-only/inspect/compiler/test command (or workspace-local `cd` paired with one).
/// - Never offers `session_pattern` on compound commands or generic wrappers (`cd`, `sleep`, `echo`, etc.).
pub fn classify_bash_command(cmd: &str, workspace_root: &Path) -> BashClassification {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return BashClassification {
            tier: RiskTier::Tier2,
            session_pattern: None,
            detail: Some("Empty command.".to_string()),
        };
    }

    // Strip harmless stderr/dev-null redirects (`2>&1`, `1>&2`, `>/dev/null`, `2>/dev/null`, etc.)
    // outside quotes before checking for real file output redirections.
    let cleaned_cmd = strip_harmless_redirects(trimmed);

    // Immediate disqualifiers outside single quotes: output redirection, command/process substitution.
    if has_redirection_or_substitution(&cleaned_cmd) {
        return BashClassification {
            tier: RiskTier::Tier2,
            session_pattern: None,
            detail: Some(
                "Contains output redirection, command substitution, or process substitution."
                    .to_string(),
            ),
        };
    }

    let segments = split_shell_segments(&cleaned_cmd);
    if segments.is_empty() {
        return BashClassification {
            tier: RiskTier::Tier2,
            session_pattern: None,
            detail: None,
        };
    }

    let is_compound = segments.len() > 1;
    let mut all_tier0_or_tier1 = true;
    let mut saw_non_cd_tier0 = false;
    let mut saw_tier1_mkdir = false;
    let mut detail: Option<String> = None;
    let mut sensitive_hit = false;

    for seg in &segments {
        let tokens = tokenize_shell_segment(seg);
        if tokens.is_empty() {
            continue;
        }

        // Check every token for sensitive file paths (`.env`, `~/.ssh/id_rsa`, `*.pem`, etc.).
        for tok in &tokens {
            if tok.starts_with('-') && !tok.contains('=') {
                continue;
            }
            let path_part = tok.split_once('=').map(|(_, v)| v).unwrap_or(tok.as_str());
            let cleaned = strip_quotes(path_part);
            if !cleaned.is_empty() && token_hits_sensitive_path(&cleaned) {
                sensitive_hit = true;
                all_tier0_or_tier1 = false;
                detail = Some(format!(
                    "References sensitive file path (`{cleaned}`); refusing auto-allow."
                ));
                break;
            }
        }
        if sensitive_hit {
            break;
        }

        let bin = tokens[0].as_str();
        let rest = &tokens[1..];

        if is_dangerous_segment(bin, rest) {
            all_tier0_or_tier1 = false;
            if detail.is_none() {
                detail = Some(format!(
                    "Command uses potentially mutating or privileged operation (`{bin}`)."
                ));
            }
            continue;
        }

        if bin == "cd" {
            if is_compound && is_safe_workspace_cd(rest, workspace_root) {
                continue;
            }
            all_tier0_or_tier1 = false;
            if detail.is_none() {
                detail = Some("Directory change outside workspace or standalone `cd`.".to_string());
            }
            continue;
        }

        if bin == "mkdir" {
            if is_safe_workspace_mkdir(rest, workspace_root) {
                saw_tier1_mkdir = true;
                continue;
            }
            all_tier0_or_tier1 = false;
            if detail.is_none() {
                detail = Some(
                    "`mkdir` targets a path outside workspace or uses unsupported flags."
                        .to_string(),
                );
            }
            continue;
        }

        if is_tier0_segment(bin, rest) {
            saw_non_cd_tier0 = true;
        } else {
            all_tier0_or_tier1 = false;
        }
    }

    if all_tier0_or_tier1 && saw_non_cd_tier0 && !saw_tier1_mkdir && !sensitive_hit {
        return BashClassification {
            tier: RiskTier::Tier0,
            session_pattern: None,
            detail: None,
        };
    }

    if all_tier0_or_tier1 && saw_tier1_mkdir && !sensitive_hit {
        return BashClassification {
            tier: RiskTier::Tier1,
            session_pattern: if !is_compound {
                Some("mkdir *".to_string())
            } else {
                None
            },
            detail: Some("Create directory inside workspace.".to_string()),
        };
    }

    // Never offer `[a] Allow pattern (...)` for compound commands, sensitive hits, or generic wrappers.
    let session_pattern = if !is_compound && !sensitive_hit {
        let tokens = tokenize_shell_segment(&segments[0]);
        tokens.first().and_then(|bin| {
            let bare = bin.rsplit('/').next().unwrap_or(bin.as_str());
            const DISALLOWED_PATTERNS: &[&str] = &[
                "cd", "sleep", "echo", "env", "export", "nohup", "sh", "bash", "zsh", "dash",
                "sudo", "su", "time", "timeout", "eval", "exec",
            ];
            if bare.is_empty() || DISALLOWED_PATTERNS.contains(&bare) {
                None
            } else {
                Some(format!("{bare} *"))
            }
        })
    } else {
        None
    };

    BashClassification {
        tier: RiskTier::Tier2,
        session_pattern,
        detail,
    }
}

/// Classifies browser and web tools according to `[browser] external_policy` and localhost status.
/// Returns `Err(reason)` when blocked outright (e.g. disabled or `localhost_only` violation).
pub fn classify_browser_tool_risk(
    tool_name: &str,
    args: &Value,
    browser_cfg: &BrowserConfig,
    session_is_localhost: bool,
) -> Result<PermissionRequest, String> {
    if !browser_cfg.enabled {
        return Err(
            "Blocked: browser and web tools are disabled ([browser] enabled = false).".into(),
        );
    }
    let url = args.get("url").and_then(Value::as_str).unwrap_or("");
    match tool_name {
        "browser_snapshot" | "browser_screenshot" | "browser_logs" | "browser_close" => {
            Ok(PermissionRequest {
                tool_name: tool_name.to_string(),
                tier: RiskTier::Tier0,
                action_summary: tool_name.to_string(),
                session_pattern: None,
                detail: None,
            })
        }
        "web_search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            match browser_cfg.external_policy {
                BrowserExternalPolicy::LocalhostOnly => Err(
                    "Blocked: web_search is disabled when [browser] external_policy = \"localhost_only\"."
                        .into(),
                ),
                BrowserExternalPolicy::Auto => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: format!("web_search({query})"),
                    session_pattern: None,
                    detail: None,
                }),
                BrowserExternalPolicy::Ask => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier1,
                    action_summary: format!("web_search({query})"),
                    session_pattern: Some("web_search".to_string()),
                    detail: Some("Search public web index".to_string()),
                }),
            }
        }
        "web_fetch" => {
            let is_local = athena_browser::is_localhost_url(url);
            if is_local {
                return Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: format!("web_fetch({url})"),
                    session_pattern: None,
                    detail: None,
                });
            }
            match browser_cfg.external_policy {
                BrowserExternalPolicy::LocalhostOnly => Err(format!(
                    "Blocked: web_fetch({url}) refused under [browser] external_policy = \"localhost_only\"."
                )),
                BrowserExternalPolicy::Auto => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: format!("web_fetch({url})"),
                    session_pattern: None,
                    detail: None,
                }),
                BrowserExternalPolicy::Ask => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier1,
                    action_summary: format!("web_fetch({url})"),
                    session_pattern: Some("web_fetch".to_string()),
                    detail: Some(format!("Fetch external URL `{url}`")),
                }),
            }
        }
        "browser_open" => {
            let is_local = athena_browser::is_localhost_url(url);
            if is_local {
                return Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: format!("browser_open({url})"),
                    session_pattern: None,
                    detail: None,
                });
            }
            match browser_cfg.external_policy {
                BrowserExternalPolicy::LocalhostOnly => Err(format!(
                    "Blocked: browser_open({url}) refused under [browser] external_policy = \"localhost_only\"."
                )),
                BrowserExternalPolicy::Auto => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: format!("browser_open({url})"),
                    session_pattern: None,
                    detail: None,
                }),
                BrowserExternalPolicy::Ask => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier2,
                    action_summary: format!("browser_open({url})"),
                    session_pattern: None,
                    detail: Some(format!("Open external URL `{url}` in isolated browser")),
                }),
            }
        }
        "browser_act" | "browser_eval" => {
            if session_is_localhost {
                return Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: tool_name.to_string(),
                    session_pattern: None,
                    detail: None,
                });
            }
            match browser_cfg.external_policy {
                BrowserExternalPolicy::LocalhostOnly => Err(format!(
                    "Blocked: `{tool_name}` on non-localhost page refused under external_policy = \"localhost_only\"."
                )),
                BrowserExternalPolicy::Auto => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: tool_name.to_string(),
                    session_pattern: None,
                    detail: None,
                }),
                BrowserExternalPolicy::Ask => Ok(PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier2,
                    action_summary: tool_name.to_string(),
                    session_pattern: None,
                    detail: Some(format!(
                        "Execute `{tool_name}` on external (non-localhost) browser page."
                    )),
                }),
            }
        }
        _ => Ok(PermissionRequest {
            tool_name: tool_name.to_string(),
            tier: RiskTier::Tier2,
            action_summary: tool_name.to_string(),
            session_pattern: None,
            detail: None,
        }),
    }
}

/// Classifies a tool invocation into Tier 0 / Tier 1 / Tier 2 and computes its
/// human-readable summary and safe optional session allowlist pattern.
pub fn classify_tool_risk(
    tool_name: &str,
    args: &Value,
    workspace_root: &Path,
) -> PermissionRequest {
    if tool_name.starts_with("browser_") || tool_name.starts_with("web_") {
        return classify_browser_tool_risk(tool_name, args, &BrowserConfig::default(), false)
            .unwrap_or_else(|reason| PermissionRequest {
                tool_name: tool_name.to_string(),
                tier: RiskTier::Tier2,
                action_summary: tool_name.to_string(),
                session_pattern: None,
                detail: Some(reason),
            });
    }
    match tool_name {
        "list_dir" | "search" | "read_file" | "read_blob" | "ast_repo_map" | "ast_outline"
        | "read_symbol" | "git_status" | "git_diff" | "delegate_scout" | "activate_skill"
        | "search_skills" | "ask_user" | "sandbox_diff" | "sandbox_discard" | "review_diff"
        | "load_tools" | "lsp_diagnostics" | "lsp_definition" | "lsp_references" | "lsp_hover" => {
            PermissionRequest {
                tool_name: tool_name.to_string(),
                tier: RiskTier::Tier0,
                action_summary: tool_name.to_string(),
                session_pattern: None,
                detail: None,
            }
        }
        "sandbox_run" | "sandbox_fork" => {
            let network = args
                .get("network")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if network {
                PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier2,
                    action_summary: format!("{tool_name}(network=true)"),
                    session_pattern: None,
                    detail: Some("Network-enabled sandbox requires confirmation.".to_string()),
                }
            } else {
                PermissionRequest {
                    tool_name: tool_name.to_string(),
                    tier: RiskTier::Tier0,
                    action_summary: tool_name.to_string(),
                    session_pattern: None,
                    detail: None,
                }
            }
        }
        "sandbox_promote" => {
            let id = args
                .get("sandbox_id")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            PermissionRequest {
                tool_name: tool_name.to_string(),
                tier: RiskTier::Tier1,
                action_summary: format!("sandbox_promote({id})"),
                session_pattern: Some("sandbox_promote".to_string()),
                detail: Some("Apply verified sandbox diff into the real workspace.".to_string()),
            }
        }
        "write_file" | "edit_file" => {
            let path = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            PermissionRequest {
                tool_name: tool_name.to_string(),
                tier: RiskTier::Tier1,
                action_summary: format!("{tool_name}({path})"),
                session_pattern: Some(tool_name.to_string()),
                detail: Some(format!("Modify workspace file `{path}`")),
            }
        }
        "install_skill" => {
            let repo = args.get("repo").and_then(Value::as_str).unwrap_or("?");
            let skill_path = args
                .get("skill_path")
                .and_then(Value::as_str)
                .unwrap_or("?");
            PermissionRequest {
                tool_name: tool_name.to_string(),
                tier: RiskTier::Tier2,
                action_summary: format!("install_skill({repo}/{skill_path})"),
                session_pattern: None,
                detail: Some(format!(
                    "Download and install skill from `{repo}/{skill_path}`"
                )),
            }
        }
        "bash" => {
            let cmd = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let classified = classify_bash_command(cmd, workspace_root);
            let is_skill_script = cmd.contains("/scripts/") || cmd.contains("skills/");
            let detail = if is_skill_script && classified.detail.is_none() {
                Some("Executes a script inside a skills directory.".to_string())
            } else {
                classified.detail
            };
            PermissionRequest {
                tool_name: "bash".to_string(),
                tier: classified.tier,
                action_summary: cmd.to_string(),
                session_pattern: classified.session_pattern,
                detail,
            }
        }
        other => PermissionRequest {
            tool_name: other.to_string(),
            tier: RiskTier::Tier2,
            action_summary: format!("{other}({args})"),
            session_pattern: Some(other.to_string()),
            detail: None,
        },
    }
}

fn strip_harmless_redirects(cmd: &str) -> String {
    const PATTERNS: &[&str] = &[
        "&> /dev/null",
        "&>/dev/null",
        "2> /dev/null",
        "2>/dev/null",
        "1> /dev/null",
        "1>/dev/null",
        "> /dev/null",
        ">/dev/null",
        "2>&1",
        "1>&2",
    ];
    let bytes = cmd.as_bytes();
    let mut out = String::with_capacity(cmd.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            out.push(b as char);
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            out.push('\\');
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            out.push('"');
            i += 1;
            continue;
        }

        if !in_single && !in_double {
            let rem = &cmd[i..];
            let mut matched_len = None;
            for pat in PATTERNS {
                if let Some(after) = rem.strip_prefix(pat) {
                    let boundary_ok = after.is_empty()
                        || after.starts_with(|c: char| {
                            c.is_whitespace() || matches!(c, ';' | '|' | '&' | '\n')
                        });
                    if boundary_ok {
                        matched_len = Some(pat.len());
                        break;
                    }
                }
            }
            if let Some(len) = matched_len {
                out.push(' ');
                i += len;
                continue;
            }
        }

        if let Some(ch) = cmd[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_safe_workspace_mkdir(rest: &[String], workspace_root: &Path) -> bool {
    let mut saw_target = false;
    for arg in rest {
        if arg.starts_with('-') {
            if !matches!(arg.as_str(), "-p" | "--parents" | "-v" | "--verbose") {
                return false;
            }
            continue;
        }
        if token_hits_sensitive_path(arg) {
            return false;
        }
        if athena_tools::resolve_safe_path(workspace_root, arg).is_err() {
            return false;
        }
        saw_target = true;
    }
    saw_target
}

fn has_redirection_or_substitution(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single {
            // Command substitution `...` or $(...)
            if b == b'`' {
                return true;
            }
            if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                return true;
            }
            if !in_double {
                // Process substitution <(...) or >(...)
                if (b == b'<' || b == b'>') && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    return true;
                }
                // Output redirection >, >>, >|, 2>, 1>, &>
                if b == b'>' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn split_shell_segments(cmd: &str) -> Vec<String> {
    let chars: Vec<char> = cmd.chars().collect();
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if escaped {
            current.push(c);
            escaped = false;
            i += 1;
            continue;
        }
        if c == '\\' && !in_single {
            current.push(c);
            escaped = true;
            i += 1;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            current.push(c);
            i += 1;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            current.push(c);
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if c == ';' || c == '\n' {
                let s = current.trim().to_string();
                if !s.is_empty() {
                    segments.push(s);
                }
                current.clear();
                i += 1;
                continue;
            }
            if c == '&' && i + 1 < chars.len() && chars[i + 1] == '&' {
                let s = current.trim().to_string();
                if !s.is_empty() {
                    segments.push(s);
                }
                current.clear();
                i += 2;
                continue;
            }
            if c == '|' {
                let s = current.trim().to_string();
                if !s.is_empty() {
                    segments.push(s);
                }
                current.clear();
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
        }
        current.push(c);
        i += 1;
    }
    let tail = current.trim().to_string();
    if !tail.is_empty() {
        segments.push(tail);
    }
    segments
}

fn tokenize_shell_segment(seg: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for c in seg.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if !in_single && !in_double && c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn strip_quotes(s: &str) -> String {
    s.trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn token_hits_sensitive_path(tok: &str) -> bool {
    if athena_tools::is_sensitive_path(Path::new(tok)) {
        return true;
    }
    let lower = tok.to_lowercase();
    lower.contains(".ssh/")
        || lower.ends_with("/.ssh")
        || lower == ".env"
        || lower.ends_with("/.env")
}

fn is_dangerous_segment(bin: &str, rest: &[String]) -> bool {
    let bare = bin.rsplit('/').next().unwrap_or(bin);
    const DANGEROUS_BINS: &[&str] = &[
        "rm", "mv", "chmod", "chown", "sudo", "su", "curl", "wget", "nc", "netcat", "ssh", "scp",
        "rsync", "pkill", "kill", "killall", "dd", "mkfs", "python", "python3", "sh", "bash",
        "zsh", "dash", "eval", "exec", "xargs", "tee",
    ];
    if DANGEROUS_BINS.contains(&bare) {
        return true;
    }
    if bare == "node" {
        return !(rest.len() == 1 && matches!(rest[0].as_str(), "--version" | "-v" | "-V"));
    }
    if bare == "sed" {
        return rest.iter().any(|a| a == "-i" || a.starts_with("-i"));
    }
    if bare == "find" {
        return rest
            .iter()
            .any(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-delete"));
    }
    if bare == "git" {
        let Some(sub) = rest.first().map(String::as_str) else {
            return false;
        };
        if matches!(
            sub,
            "push"
                | "reset"
                | "clean"
                | "checkout"
                | "commit"
                | "rebase"
                | "merge"
                | "cherry-pick"
                | "stash"
                | "apply"
                | "am"
                | "rm"
                | "mv"
                | "restore"
        ) {
            return true;
        }
        if sub == "branch" {
            return rest.iter().skip(1).any(|a| {
                matches!(
                    a.as_str(),
                    "-d" | "-D" | "-m" | "-M" | "--delete" | "--move"
                )
            });
        }
    }
    if matches!(bare, "npm" | "pnpm" | "yarn") {
        return rest.first().is_some_and(|sub| {
            matches!(
                sub.as_str(),
                "install" | "i" | "add" | "remove" | "uninstall" | "publish"
            )
        });
    }
    if matches!(bare, "pip" | "pip3" | "cargo") && rest.first().is_some_and(|s| s == "install") {
        return true;
    }
    false
}

fn is_safe_workspace_cd(rest: &[String], workspace_root: &Path) -> bool {
    if rest.len() != 1 {
        return false;
    }
    athena_tools::resolve_safe_path(workspace_root, &rest[0]).is_ok()
}

fn is_tier0_segment(bin: &str, rest: &[String]) -> bool {
    let bare = bin.rsplit('/').next().unwrap_or(bin);

    // Simple version checks: `<tool> --version` / `-v` / `-V`
    if rest.len() == 1 && matches!(rest[0].as_str(), "--version" | "-v" | "-V") {
        return true;
    }

    const READ_UTILS: &[&str] = &[
        "ls", "ll", "pwd", "head", "tail", "cat", "wc", "stat", "file", "which", "type", "dirname",
        "basename", "realpath", "tree", "grep", "rg", "diff", "sort", "uniq", "cut", "tr", "echo",
        "printf", "true", "false", "test", "[", "find",
    ];
    if READ_UTILS.contains(&bare) {
        return true;
    }

    if bare == "git" {
        return rest.first().is_some_and(|sub| {
            matches!(
                sub.as_str(),
                "status" | "diff" | "log" | "show" | "rev-parse" | "branch"
            )
        });
    }

    // Safe non-mutating compiler/test checks.
    if bare == "tsc" {
        return rest.iter().any(|a| a == "--noEmit");
    }
    if bare == "npx" {
        if rest.first().is_some_and(|s| s == "tsc") && rest.iter().any(|a| a == "--noEmit") {
            return true;
        }
        if rest.len() >= 2 && rest[0] == "vitest" && rest[1] == "run" {
            return true;
        }
        return false;
    }
    if bare == "cargo" {
        return rest
            .first()
            .is_some_and(|sub| matches!(sub.as_str(), "check" | "test" | "clippy"));
    }
    if bare == "pytest" {
        return true;
    }
    if bare == "ruff" {
        return rest.first().is_some_and(|sub| sub == "check");
    }
    if bare == "vitest" {
        return rest.first().is_some_and(|sub| sub == "run");
    }
    if bare == "npm" {
        return matches!(rest.first().map(String::as_str), Some("test"))
            || (rest.len() >= 2 && rest[0] == "run" && rest[1] == "test");
    }
    if bare == "go" {
        return rest
            .first()
            .is_some_and(|sub| matches!(sub.as_str(), "test" | "vet"));
    }

    false
}
