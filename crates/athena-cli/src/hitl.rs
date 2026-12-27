use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use athena_core::{CoreError, InteractionHandler};
use athena_types::{
    BudgetKind, ExtensionTrustCard, PermissionDecision, PermissionRequest, PlanDecision, RiskTier,
    SkillRiskLevel, SkillTrustCard, UserAnswer, UserQuestion,
};

use crate::stdin_broker::StdinBroker;

/// Interactive terminal HITL handler for `athena run` and `athena chat` when stdin is a TTY.
/// When constructed with a [`StdinBroker`], it coordinates cleanly with the live mid-turn
/// steering listener so stdin reads never race.
#[derive(Clone, Default)]
pub struct CliInteractionHandler {
    broker: Option<Arc<StdinBroker>>,
}

impl CliInteractionHandler {
    pub fn with_broker(broker: Arc<StdinBroker>) -> Self {
        Self {
            broker: Some(broker),
        }
    }

    async fn read_line(&self, prompt: &str) -> Result<String, CoreError> {
        if let Some(broker) = &self.broker {
            let line = broker.read_line(prompt).await.map_err(CoreError::Io)?;
            return Ok(line.map(|s| s.trim().to_string()).unwrap_or_default());
        }
        let p = prompt.to_string();
        tokio::task::spawn_blocking(move || read_line_blocking(&p))
            .await
            .map_err(|e| CoreError::Backend(format!("prompt task failed: {e}")))?
    }
}

fn read_line_blocking(prompt: &str) -> Result<String, CoreError> {
    print!("{prompt}");
    io::stdout().flush().map_err(CoreError::Io)?;
    let mut buf = String::new();
    let n = io::stdin().read_line(&mut buf).map_err(CoreError::Io)?;
    if n == 0 {
        return Ok(String::new());
    }
    Ok(buf.trim().to_string())
}

#[async_trait]
impl InteractionHandler for CliInteractionHandler {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        let tier_label = match req.tier {
            RiskTier::Tier0 => "TIER 0 (read-only)",
            RiskTier::Tier1 => "TIER 1 (write/verify)",
            RiskTier::Tier2 => "TIER 2 (privileged/shell)",
        };
        println!("\n┌─ Permission Required [{tier_label}]");
        println!("│ Tool:   {}", req.tool_name);
        println!("│ Action: {}", req.action_summary);
        if let Some(detail) = &req.detail {
            println!("│ Note:   {detail}");
        }
        println!("├─ [y] Allow once");
        if let Some(pat) = &req.session_pattern {
            println!("│  [a] Allow pattern for this session ({pat})");
        }
        println!("│  [n] Deny");
        println!("│  [e] Deny & explain why");
        let prompt = if req.session_pattern.is_some() {
            "└─ Choice [y/a/n/e]: "
        } else {
            "└─ Choice [y/n/e]: "
        };
        loop {
            let choice = self.read_line(prompt).await?.to_lowercase();
            match choice.as_str() {
                "y" | "yes" => return Ok(PermissionDecision::AllowOnce),
                "a" | "always" if req.session_pattern.is_some() => {
                    if let Some(pat) = req.session_pattern {
                        return Ok(PermissionDecision::AllowSessionPattern(pat));
                    }
                }
                "n" | "no" | "" => return Ok(PermissionDecision::Deny),
                "e" | "explain" => {
                    let reason = self.read_line("   Reason: ").await?;
                    return if reason.is_empty() {
                        Ok(PermissionDecision::Deny)
                    } else {
                        Ok(PermissionDecision::DenyWithReason(reason))
                    };
                }
                _ => {
                    if req.session_pattern.is_some() {
                        println!("   Please enter y, a, n, or e.");
                    } else {
                        println!("   Please enter y, n, or e.");
                    }
                }
            }
        }
    }

    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        let badge = if card.trusted {
            "[trusted]"
        } else {
            "[community]"
        };
        let risk = match card.risk_level {
            SkillRiskLevel::Low => "LOW",
            SkillRiskLevel::Medium => "MEDIUM",
            SkillRiskLevel::High => "HIGH (!)",
        };
        println!("\n┌─ Skill Install Trust Card {badge}");
        println!("│ Skill:  {} (`{}`)", card.name, card.id);
        println!("│ Source: {} ({})", card.source_repo, card.skill_path);
        println!("│ Commit: {}", card.commit_sha);
        println!("│ Risk:   {risk}");
        println!("│ Files:  {}", card.bundled_files.join(", "));
        if card.has_scripts {
            println!("│ Notice: Bundle contains executable scripts under scripts/.");
        }
        if !card.findings.is_empty() {
            println!("│ Security Scanner Findings ({}):", card.findings.len());
            for f in &card.findings {
                let loc = f
                    .line
                    .map(|l| format!("{}:{l}", f.file))
                    .unwrap_or_else(|| f.file.clone());
                println!("│   ! [{}] {loc} — {}", f.rule, f.detail);
            }
        }
        println!("├─ [y] Install pinned skill");
        println!("│  [n] Deny & discard staging dir");
        println!("│  [e] Deny & explain why");
        loop {
            let choice = self.read_line("└─ Choice [y/n/e]: ").await?.to_lowercase();
            match choice.as_str() {
                "y" | "yes" => return Ok(PermissionDecision::AllowOnce),
                "n" | "no" | "" => return Ok(PermissionDecision::Deny),
                "e" | "explain" => {
                    let reason = self.read_line("   Reason: ").await?;
                    return if reason.is_empty() {
                        Ok(PermissionDecision::Deny)
                    } else {
                        Ok(PermissionDecision::DenyWithReason(reason))
                    };
                }
                _ => println!("   Please enter y, n, or e."),
            }
        }
    }

    async fn confirm_extension_install(
        &self,
        card: ExtensionTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        let badge = if card.trusted {
            "[trusted]"
        } else {
            "[community]"
        };
        let risk = match card.risk_level {
            SkillRiskLevel::Low => "LOW",
            SkillRiskLevel::Medium => "MEDIUM",
            SkillRiskLevel::High => "HIGH (!)",
        };
        println!("\n┌─ Extension Install Trust Card {badge}");
        println!(
            "│ Ext:     {} v{} (`{}` · {})",
            card.name,
            card.version,
            card.id,
            card.format.as_str()
        );
        println!("│ Source:  {}", card.source);
        if let Some(sha) = &card.commit_sha {
            println!("│ Commit:  {sha}");
        }
        println!("│ Risk:    {risk}");
        println!(
            "│ Context: ~{} est. tokens | Components: {}",
            card.est_context_tokens,
            if card.components_summary.is_empty() {
                "none".to_string()
            } else {
                card.components_summary.join(", ")
            }
        );
        if !card.permissions.is_empty() {
            println!(
                "│ Perms:   fs={:?} net={:?} env={:?}",
                card.permissions.filesystem, card.permissions.network, card.permissions.env
            );
        }
        if !card.findings.is_empty() {
            println!("│ Security Scanner Findings ({}):", card.findings.len());
            for f in &card.findings {
                let loc = f
                    .line
                    .map(|l| format!("{}:{l}", f.file))
                    .unwrap_or_else(|| f.file.clone());
                println!("│   ! [{}] {loc} — {}", f.rule, f.detail);
            }
        }
        println!("├─ [y] Install extension");
        println!("│  [n] Deny & discard staging dir");
        println!("│  [e] Deny & explain why");
        loop {
            let choice = self.read_line("└─ Choice [y/n/e]: ").await?.to_lowercase();
            match choice.as_str() {
                "y" | "yes" => return Ok(PermissionDecision::AllowOnce),
                "n" | "no" | "" => return Ok(PermissionDecision::Deny),
                "e" | "explain" => {
                    let reason = self.read_line("   Reason: ").await?;
                    return if reason.is_empty() {
                        Ok(PermissionDecision::Deny)
                    } else {
                        Ok(PermissionDecision::DenyWithReason(reason))
                    };
                }
                _ => println!("   Please enter y, n, or e."),
            }
        }
    }

    async fn ask_user(&self, req: UserQuestion) -> Result<UserAnswer, CoreError> {
        println!("\n┌─ Question from Athena");
        println!("│ {}", req.question);
        for (idx, opt) in req.options.iter().enumerate() {
            println!("│  [{}] {opt}", idx + 1);
        }
        if req.allow_freeform || req.options.is_empty() {
            println!("│  [0] Other (type custom answer)");
        }
        loop {
            let raw = self.read_line("└─ Answer: ").await?;
            if req.options.is_empty() {
                return Ok(UserAnswer {
                    selected_index: None,
                    text: raw,
                });
            }
            if raw == "0" && req.allow_freeform {
                let custom = self.read_line("   Custom answer: ").await?;
                return Ok(UserAnswer {
                    selected_index: None,
                    text: custom,
                });
            }
            if let Ok(num) = raw.parse::<usize>()
                && num >= 1
                && num <= req.options.len()
            {
                return Ok(UserAnswer {
                    selected_index: Some(num - 1),
                    text: req.options[num - 1].clone(),
                });
            }
            if req.allow_freeform && !raw.is_empty() {
                return Ok(UserAnswer {
                    selected_index: None,
                    text: raw,
                });
            }
            println!(
                "   Enter a number from 1 to {} (or 0 for custom).",
                req.options.len()
            );
        }
    }

    async fn review_plan(
        &self,
        plan_md: &str,
        plan_path: &Path,
    ) -> Result<PlanDecision, CoreError> {
        let ansi = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let rendered_plan = crate::markdown::render_markdown(plan_md, ansi);
        println!("\n┌─ Plan Review ({})", plan_path.display());
        for line in rendered_plan.lines().take(60) {
            println!("│ {line}");
        }
        if rendered_plan.lines().count() > 60 {
            println!("│ ... (open {} to view full plan)", plan_path.display());
        }
        println!("├─ [a] Approve & execute");
        println!("│  [e] Edit in $EDITOR");
        println!("│  [r] Revise with feedback");
        println!("│  [c] Cancel");
        loop {
            let choice = self
                .read_line("└─ Choice [a/e/r/c]: ")
                .await?
                .to_lowercase();
            match choice.as_str() {
                "a" | "approve" => return Ok(PlanDecision::Approve),
                "e" | "edit" => {
                    let editor = std::env::var("EDITOR")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "vi".to_string());
                    let path = plan_path.to_path_buf();
                    let status = if let Some(broker) = &self.broker {
                        let _guard = broker.hold_exclusive().await;
                        tokio::task::spawn_blocking(move || {
                            Command::new(&editor).arg(&path).status()
                        })
                        .await
                        .map_err(|e| CoreError::Backend(format!("editor task failed: {e}")))?
                    } else {
                        tokio::task::spawn_blocking(move || {
                            Command::new(&editor).arg(&path).status()
                        })
                        .await
                        .map_err(|e| CoreError::Backend(format!("editor task failed: {e}")))?
                    };
                    match status {
                        Ok(_) => return Ok(PlanDecision::EditInEditor),
                        Err(e) => {
                            println!("   Failed to launch editor: {e}");
                        }
                    }
                }
                "r" | "revise" => {
                    let fb = self.read_line("   Feedback: ").await?;
                    return Ok(PlanDecision::Revise(fb));
                }
                "c" | "cancel" | "" => return Ok(PlanDecision::Cancel),
                _ => println!("   Please enter a, e, r, or c."),
            }
        }
    }

    async fn confirm_continue_budget(
        &self,
        kind: BudgetKind,
        current: &str,
        limit: &str,
    ) -> Result<bool, CoreError> {
        let prompt = match kind {
            BudgetKind::StepLimit => {
                println!(
                    "\n▲ Step limit reached ({current}/{limit}) while task is still in progress."
                );
                "Continue for +15 more steps? [y/n]: "
            }
            BudgetKind::CostLimit => {
                println!(
                    "\n▲ Cost limit reached ({current} / {limit}) while task is still in progress."
                );
                "Continue with +50% budget? [y/n]: "
            }
        };
        let choice = self.read_line(prompt).await?.to_lowercase();
        Ok(matches!(choice.as_str(), "y" | "yes" | "c" | "continue"))
    }
}
