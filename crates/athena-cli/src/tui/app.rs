use std::path::Path;
use std::time::Instant;

use async_trait::async_trait;
use athena_core::{CoreError, InteractionHandler};
use athena_types::{
    AgentEvent, BudgetKind, ExtensionTrustCard, ModelRole, PermissionDecision, PermissionRequest,
    PlanDecision, RunStatus, SessionUsage, SkillTrustCard, SwarmWorkerStatus, UserAnswer,
    UserQuestion,
};
use tokio::sync::{mpsc, oneshot};

use crate::resume::ResumePickerState;
use crate::tui::composer::{Composer, ContextChip, TriggerKind};
use crate::tui::ext_overlay::ExtBrowserState;
use crate::tui::popup::{PopupState, WorkspaceIndex};

/// Incoming HITL request emitted from `TuiInteractionHandler` over an unbounded channel.
pub enum PendingHitlRequest {
    Permission {
        req: PermissionRequest,
        reply: oneshot::Sender<PermissionDecision>,
    },
    SkillInstall {
        card: SkillTrustCard,
        reply: oneshot::Sender<PermissionDecision>,
    },
    ExtensionInstall {
        card: ExtensionTrustCard,
        reply: oneshot::Sender<PermissionDecision>,
    },
    AskUser {
        req: UserQuestion,
        reply: oneshot::Sender<UserAnswer>,
    },
    ReviewPlan {
        plan_md: String,
        plan_path: String,
        reply: oneshot::Sender<PlanDecision>,
    },
    ContinueBudget {
        kind: BudgetKind,
        current: String,
        limit: String,
        reply: oneshot::Sender<bool>,
    },
}

/// Non-blocking `InteractionHandler` bridging `athena-core` directly to docked TUI cards.
/// Zero stdin locking!
#[derive(Clone)]
pub struct TuiInteractionHandler {
    tx: mpsc::UnboundedSender<PendingHitlRequest>,
}

impl TuiInteractionHandler {
    pub fn new(tx: mpsc::UnboundedSender<PendingHitlRequest>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl InteractionHandler for TuiInteractionHandler {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        let (reply, rx) = oneshot::channel();
        let _ = self.tx.send(PendingHitlRequest::Permission { req, reply });
        Ok(rx.await.unwrap_or(PermissionDecision::Deny))
    }

    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .tx
            .send(PendingHitlRequest::SkillInstall { card, reply });
        Ok(rx.await.unwrap_or(PermissionDecision::Deny))
    }

    async fn confirm_extension_install(
        &self,
        card: ExtensionTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        let (reply, rx) = oneshot::channel();
        let _ = self
            .tx
            .send(PendingHitlRequest::ExtensionInstall { card, reply });
        Ok(rx.await.unwrap_or(PermissionDecision::Deny))
    }

    async fn ask_user(&self, req: UserQuestion) -> Result<UserAnswer, CoreError> {
        let (reply, rx) = oneshot::channel();
        let _ = self.tx.send(PendingHitlRequest::AskUser { req, reply });
        Ok(rx.await.unwrap_or(UserAnswer {
            selected_index: None,
            text: String::new(),
        }))
    }

    async fn review_plan(
        &self,
        plan_md: &str,
        plan_path: &Path,
    ) -> Result<PlanDecision, CoreError> {
        let (reply, rx) = oneshot::channel();
        let _ = self.tx.send(PendingHitlRequest::ReviewPlan {
            plan_md: plan_md.to_string(),
            plan_path: plan_path.display().to_string(),
            reply,
        });
        Ok(rx.await.unwrap_or(PlanDecision::Cancel))
    }

    async fn confirm_continue_budget(
        &self,
        kind: BudgetKind,
        current: &str,
        limit: &str,
    ) -> Result<bool, CoreError> {
        let (reply, rx) = oneshot::channel();
        let _ = self.tx.send(PendingHitlRequest::ContinueBudget {
            kind,
            current: current.to_string(),
            limit: limit.to_string(),
            reply,
        });
        Ok(rx.await.unwrap_or(false))
    }
}

#[derive(Debug, Clone)]
pub struct ToolItemState {
    pub call_id: String,
    pub name: String,
    pub args_preview: String,
    pub duration_ms: Option<u64>,
    pub truncated_chars: usize,
    pub ok: Option<bool>,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub enum TranscriptEntry {
    User {
        text: String,
        chips: Vec<(String, u64)>,
    },
    NodeBanner {
        label: String,
    },
    Thinking {
        text: String,
    },
    Assistant {
        text: String,
    },
    ToolBatch {
        parallel: bool,
        tools: Vec<ToolItemState>,
    },
    Diff {
        path: String,
        unified_diff: String,
        added: usize,
        removed: usize,
    },
    Verifier {
        command: String,
        passed: bool,
        already_verified: bool,
        minified_output: String,
    },
    Timing {
        line: String,
    },
    BtwCard {
        question: String,
        answer: String,
    },
    Notice {
        text: String,
        level: NoticeLevel,
    },
    TurnHud {
        #[allow(dead_code)]
        route: String,
        verifiers: Vec<(String, bool)>,
        turn_secs: f64,
        turn_tokens: u64,
        #[allow(dead_code)]
        session_tokens: u64,
        cache_pct: f64,
        cost_usd: f64,
        baseline_cost_usd: f64,
        baseline_label: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
    Steer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitlInputMode {
    Shortcuts,
    ExplainReason,
    ReviseFeedback,
    FreeformAnswer,
}

/// Live display state for one worker in the compact TUI swarm bar.
#[derive(Debug, Clone)]
pub struct SwarmWorkerDisplay {
    pub worker_id: String,
    pub label: String,
    pub status: SwarmWorkerStatus,
    pub step: usize,
    pub max_steps: usize,
    pub tokens: u64,
    pub cost_usd: f64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ActiveSwarmState {
    #[allow(dead_code)]
    pub topology: String,
    pub active: bool,
    pub workers: Vec<SwarmWorkerDisplay>,
}

impl ActiveSwarmState {
    pub fn total_cost_usd(&self) -> f64 {
        self.workers.iter().map(|w| w.cost_usd).sum()
    }
}

/// Pure UI state for the Athena V6 interactive TUI cockpit.
pub struct TuiApp {
    pub version: String,
    pub workspace_name: String,
    pub git_branch: Option<String>,
    pub session_id: String,
    pub coder_label: String,
    pub baseline_model: String,
    pub plan_mode: bool,
    pub show_thinking: bool,
    pub expanded_details: bool,
    pub mouse_capture: bool,
    pub tools_summary: String,
    pub missing_api_key_hint: Option<String>,

    pub transcript: Vec<TranscriptEntry>,
    pub scroll_from_bottom: usize,
    pub auto_follow: bool,
    pub last_transcript_height: usize,
    pub last_content_lines: usize,

    pub is_busy: bool,
    pub btw_in_flight: bool,
    pub spinner_label: String,
    pub spinner_phase: &'static str,
    pub spinner_started: Instant,
    pub spinner_frame: usize,
    pub queued_steer: Option<String>,
    pub idle_ctrl_c_armed: bool,

    pub session_usage: SessionUsage,
    pub turn_usage: SessionUsage,
    pub prior_session_tokens: u64,
    pub trail: Vec<String>,
    pub turn_verifiers: Vec<(String, bool)>,
    pub assistant_header_emitted: bool,
    pub last_assistant_reply: String,

    pub composer: Composer,
    pub popup: Option<PopupState>,
    pub workspace_index: WorkspaceIndex,
    pub recent_sessions: Vec<(String, String, String)>,

    pub pending_hitl: Option<PendingHitlRequest>,
    pub hitl_input_mode: HitlInputMode,
    pub hitl_selected_option: usize,
    pub hitl_plan_scroll: usize,

    pub resume_overlay: Option<ResumePickerState>,
    pub ext_overlay: Option<ExtBrowserState>,
    pub active_swarm: Option<ActiveSwarmState>,
    pub status_toast: Option<(String, NoticeLevel)>,
}

impl TuiApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        version: String,
        workspace_name: String,
        git_branch: Option<String>,
        session_id: String,
        coder_label: String,
        baseline_model: String,
        plan_mode: bool,
        show_thinking: bool,
        composer: Composer,
    ) -> Self {
        Self {
            version,
            workspace_name,
            git_branch,
            session_id,
            coder_label,
            baseline_model,
            plan_mode,
            show_thinking,
            expanded_details: false,
            mouse_capture: true,
            tools_summary: "lazy (10 core)".to_string(),
            missing_api_key_hint: None,
            transcript: Vec::new(),
            scroll_from_bottom: 0,
            auto_follow: true,
            last_transcript_height: 0,
            last_content_lines: 0,
            is_busy: false,
            btw_in_flight: false,
            spinner_label: String::new(),
            spinner_phase: "waiting...",
            spinner_started: Instant::now(),
            spinner_frame: 0,
            queued_steer: None,
            idle_ctrl_c_armed: false,
            session_usage: SessionUsage::default(),
            turn_usage: SessionUsage::default(),
            prior_session_tokens: 0,
            trail: Vec::new(),
            turn_verifiers: Vec::new(),
            assistant_header_emitted: false,
            last_assistant_reply: String::new(),
            composer,
            popup: None,
            workspace_index: WorkspaceIndex::default(),
            recent_sessions: Vec::new(),
            pending_hitl: None,
            hitl_input_mode: HitlInputMode::Shortcuts,
            hitl_selected_option: 0,
            hitl_plan_scroll: 0,
            resume_overlay: None,
            ext_overlay: None,
            active_swarm: None,
            status_toast: None,
        }
    }

    pub fn start_turn(&mut self, user_text: &str, chips: &[ContextChip]) {
        self.is_busy = true;
        self.spinner_label = format!("coder({})", short_name(&self.coder_label));
        self.spinner_phase = "thinking...";
        self.spinner_started = Instant::now();
        self.queued_steer = None;
        self.trail.clear();
        self.turn_verifiers.clear();
        self.assistant_header_emitted = false;
        self.turn_usage = SessionUsage::default();
        self.prior_session_tokens =
            self.session_usage.total.total_input() + self.session_usage.total.output;
        let chip_pairs: Vec<(String, u64)> = chips
            .iter()
            .map(|c| (c.label.clone(), c.est_tokens))
            .collect();
        self.transcript.push(TranscriptEntry::User {
            text: user_text.to_string(),
            chips: chip_pairs,
        });
        self.jump_to_bottom();
    }

    pub fn finish_turn(&mut self) {
        self.is_busy = false;
        self.queued_steer = None;
        self.active_swarm = None;
        self.spinner_label.clear();
    }

    pub fn tick_spinner(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    pub fn scroll_up(&mut self, lines: usize) {
        let max_scroll = self
            .last_content_lines
            .saturating_sub(self.last_transcript_height);
        self.scroll_from_bottom = (self.scroll_from_bottom + lines).min(max_scroll);
        if self.scroll_from_bottom > 0 {
            self.auto_follow = false;
        }
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines);
        if self.scroll_from_bottom == 0 {
            self.auto_follow = true;
        }
    }

    pub fn scroll_to_top(&mut self) {
        let max_scroll = self
            .last_content_lines
            .saturating_sub(self.last_transcript_height);
        self.scroll_from_bottom = max_scroll;
        self.auto_follow = max_scroll == 0;
    }

    pub fn jump_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
        self.auto_follow = true;
    }

    pub fn push_notice(&mut self, text: impl Into<String>, level: NoticeLevel) {
        self.transcript.push(TranscriptEntry::Notice {
            text: text.into(),
            level,
        });
        if self.auto_follow {
            self.scroll_from_bottom = 0;
        }
    }

    pub fn refresh_popup(&mut self) {
        match self.composer.detect_trigger() {
            Some(TriggerKind::SlashCommand { query }) => {
                let p = PopupState::for_slash_command(&query);
                self.popup = (!p.items.is_empty()).then_some(p);
            }
            Some(TriggerKind::SlashArg { command, query }) => {
                let p = PopupState::for_slash_arg(&command, &query, &self.recent_sessions);
                self.popup = (!p.items.is_empty()).then_some(p);
            }
            Some(TriggerKind::Mention { at_col, query, .. }) => {
                let p = PopupState::for_mention(at_col, &query, &self.workspace_index);
                self.popup = (!p.items.is_empty()).then_some(p);
            }
            None => self.popup = None,
        }
    }

    pub fn apply_agent_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::SessionStarted { session_id, .. } => {
                self.session_id = session_id;
            }
            AgentEvent::GraphNodeEntered { role, model, .. } => {
                let label = format!("{}({})", role.as_str(), short_name(&model));
                self.trail.push(label.clone());
                self.spinner_label = label;
                self.spinner_phase = "waiting...";
                self.spinner_started = Instant::now();
                // Emit `◆ athena` strictly once at the start of an assistant turn.
                if !self.assistant_header_emitted {
                    self.assistant_header_emitted = true;
                    self.transcript.push(TranscriptEntry::NodeBanner {
                        label: "athena".to_string(),
                    });
                }
            }
            AgentEvent::TokenDelta {
                text, is_thinking, ..
            } => {
                if is_thinking {
                    self.spinner_phase = "thinking...";
                    if let Some(TranscriptEntry::Thinking { text: buf }) =
                        self.transcript.last_mut()
                    {
                        buf.push_str(&text);
                    } else {
                        self.transcript.push(TranscriptEntry::Thinking { text });
                    }
                } else {
                    self.spinner_phase = "streaming...";
                    if let Some(TranscriptEntry::Assistant { text: buf }) =
                        self.transcript.last_mut()
                    {
                        buf.push_str(&text);
                    } else {
                        self.transcript.push(TranscriptEntry::Assistant { text });
                    }
                }
            }
            AgentEvent::ToolBatchStarted { calls, parallel } => {
                self.spinner_phase = "running tools...";
                let tools = calls
                    .into_iter()
                    .map(|c| ToolItemState {
                        call_id: c.call_id,
                        name: c.name,
                        args_preview: c.args_preview,
                        duration_ms: None,
                        truncated_chars: 0,
                        ok: None,
                        summary: String::new(),
                    })
                    .collect();
                self.transcript
                    .push(TranscriptEntry::ToolBatch { parallel, tools });
            }
            AgentEvent::ToolCompleted {
                call_id,
                name: _,
                duration_ms,
                truncated_chars,
                ok,
                summary,
            } => {
                for entry in self.transcript.iter_mut().rev() {
                    if let TranscriptEntry::ToolBatch { tools, .. } = entry
                        && let Some(t) = tools.iter_mut().find(|t| t.call_id == call_id)
                    {
                        t.duration_ms = Some(duration_ms);
                        t.truncated_chars = truncated_chars;
                        t.ok = Some(ok);
                        t.summary = summary;
                        break;
                    }
                }
            }
            AgentEvent::DiffProposed {
                path,
                unified_diff,
                added,
                removed,
            } => {
                self.transcript.push(TranscriptEntry::Diff {
                    path,
                    unified_diff,
                    added,
                    removed,
                });
            }
            AgentEvent::VerifierFinished {
                command,
                passed,
                minified_output,
                ..
            } => {
                let mark = if passed { "✓" } else { "✗" };
                let short = command.split_whitespace().next().unwrap_or(&command);
                self.trail.push(format!("verify({short} {mark})"));
                self.turn_verifiers.push((short.to_string(), passed));
                let already_verified =
                    passed && minified_output == athena_core::ALREADY_VERIFIED_MARKER;
                self.transcript.push(TranscriptEntry::Verifier {
                    command,
                    passed,
                    already_verified,
                    minified_output,
                });
            }
            AgentEvent::EscalationTriggered {
                reason,
                from_role,
                to_role,
            } => {
                self.push_notice(
                    format!(
                        "escalate: {} → {} ({reason})",
                        from_role.as_str(),
                        to_role.as_str()
                    ),
                    NoticeLevel::Warn,
                );
            }
            AgentEvent::ProviderRetry {
                status,
                delay_ms,
                attempt,
                max_attempts,
                reason,
                ..
            } => {
                let msg = if status == Some(413) && delay_ms == 0 {
                    format!("↻ {reason}")
                } else {
                    let s = status
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "net".to_string());
                    format!(
                        "↻ provider {s}, retrying in {:.1}s (attempt {attempt}/{max_attempts})",
                        delay_ms as f64 / 1000.0
                    )
                };
                self.push_notice(msg, NoticeLevel::Warn);
            }
            AgentEvent::StepTiming {
                role,
                model,
                ttft_ms,
                total_ms,
                input_tokens,
                output_tokens,
                cached_tokens,
            } => {
                let gen_s = (total_ms as f64 - ttft_ms as f64).max(1.0) / 1000.0;
                let tok_s = output_tokens as f64 / gen_s;
                self.transcript.push(TranscriptEntry::Timing {
                    line: format!(
                        "[timing] {}({}) ttft={:.1}s total={:.1}s tok/s={tok_s:.1} in={input_tokens} cached={cached_tokens} out={output_tokens}",
                        role.as_str(),
                        short_name(&model),
                        ttft_ms as f64 / 1000.0,
                        total_ms as f64 / 1000.0
                    ),
                });
            }
            AgentEvent::UsageUpdated { usage, .. } => {
                self.turn_usage = usage;
            }
            AgentEvent::ContextCompacted {
                before_tokens,
                after_tokens,
                ..
            } => {
                self.push_notice(
                    format!(
                        "─ compacted {} → {} ─",
                        crate::renderer::format_tokens(before_tokens),
                        crate::renderer::format_tokens(after_tokens)
                    ),
                    NoticeLevel::Info,
                );
            }
            AgentEvent::UserSteered { message } => {
                self.queued_steer = None;
                self.push_notice(format!("↳ steer: {message}"), NoticeLevel::Steer);
            }
            AgentEvent::BtwAnswered {
                question, answer, ..
            } => {
                self.btw_in_flight = false;
                self.transcript
                    .push(TranscriptEntry::BtwCard { question, answer });
            }
            AgentEvent::BudgetReached {
                kind,
                current,
                limit,
            } => {
                let msg = match kind {
                    BudgetKind::StepLimit => format!("▲ step limit reached ({current}/{limit})"),
                    BudgetKind::CostLimit => format!("▲ cost limit reached ({current} / {limit})"),
                };
                self.push_notice(msg, NoticeLevel::Warn);
            }
            AgentEvent::SwarmStarted {
                topology,
                worker_ids,
            } => {
                let workers = worker_ids
                    .into_iter()
                    .map(|id| SwarmWorkerDisplay {
                        label: id.clone(),
                        worker_id: id,
                        status: SwarmWorkerStatus::Running,
                        step: 0,
                        max_steps: 15,
                        tokens: 0,
                        cost_usd: 0.0,
                        elapsed_ms: 0,
                    })
                    .collect();
                self.active_swarm = Some(ActiveSwarmState {
                    topology,
                    active: true,
                    workers,
                });
            }
            AgentEvent::SwarmWorkerUpdated {
                worker_id,
                label,
                status,
                step,
                max_steps,
                tokens,
                cost_usd,
                elapsed_ms,
            } => {
                let state = self.active_swarm.get_or_insert_with(|| ActiveSwarmState {
                    topology: "swarm".to_string(),
                    active: true,
                    workers: Vec::new(),
                });
                if let Some(w) = state.workers.iter_mut().find(|w| w.worker_id == worker_id) {
                    w.label = label;
                    w.status = status;
                    w.step = step;
                    w.max_steps = max_steps;
                    w.tokens = tokens;
                    w.cost_usd = cost_usd;
                    w.elapsed_ms = elapsed_ms;
                } else {
                    state.workers.push(SwarmWorkerDisplay {
                        worker_id,
                        label,
                        status,
                        step,
                        max_steps,
                        tokens,
                        cost_usd,
                        elapsed_ms,
                    });
                }
            }
            AgentEvent::SwarmMerged {
                conflicts,
                passed,
                summary,
            } => {
                if let Some(ref mut s) = self.active_swarm {
                    s.active = false;
                }
                let lvl = if passed {
                    NoticeLevel::Info
                } else {
                    NoticeLevel::Warn
                };
                let suffix = if conflicts.is_empty() {
                    String::new()
                } else {
                    format!(" (conflicts: {})", conflicts.join(", "))
                };
                self.push_notice(
                    format!(
                        "{} swarm: {summary}{suffix}",
                        if passed { "✓" } else { "✗" }
                    ),
                    lvl,
                );
            }
            AgentEvent::ToolGroupsLoaded {
                groups,
                tool_count,
                schema_tokens_added,
            } => {
                self.push_notice(
                    format!(
                        "  · loaded tools: {} (+{tool_count} tools · ~{schema_tokens_added} tok)",
                        groups.join(", ")
                    ),
                    NoticeLevel::Info,
                );
            }
            AgentEvent::RunCompleted {
                status,
                summary,
                active_duration_ms,
            } => {
                // Capture latest assistant reply for `/copy`.
                if let Some(last_asst) = self.transcript.iter().rev().find_map(|e| match e {
                    TranscriptEntry::Assistant { text } if !text.trim().is_empty() => {
                        Some(text.clone())
                    }
                    _ => None,
                }) {
                    self.last_assistant_reply = last_asst;
                } else if !summary.trim().is_empty() {
                    self.last_assistant_reply = summary.clone();
                }

                let turn_tokens =
                    self.turn_usage.total.total_input() + self.turn_usage.total.output;
                let session_tokens = self.prior_session_tokens + turn_tokens;
                let route = if self.trail.is_empty() {
                    "idle".to_string()
                } else {
                    self.trail.join(" ─► ")
                };
                let turn_secs = active_duration_ms
                    .map(|ms| ms as f64 / 1000.0)
                    .unwrap_or_else(|| self.spinner_started.elapsed().as_secs_f64());
                let baseline_label = short_name(&self.baseline_model);
                self.transcript.push(TranscriptEntry::TurnHud {
                    route,
                    verifiers: std::mem::take(&mut self.turn_verifiers),
                    turn_secs,
                    turn_tokens,
                    session_tokens,
                    cache_pct: self.turn_usage.cache_hit_pct(),
                    cost_usd: self.turn_usage.total.cost_usd,
                    baseline_cost_usd: self.turn_usage.baseline_cost_usd,
                    baseline_label,
                });
                if status == RunStatus::LimitReached {
                    self.push_notice("[athena] stopped at step limit", NoticeLevel::Warn);
                } else if status == RunStatus::BudgetExceeded {
                    self.push_notice("[athena] stopped at cost limit", NoticeLevel::Warn);
                } else if status == RunStatus::Failed && !summary.trim().is_empty() {
                    self.push_notice(format!("run failed: {summary}"), NoticeLevel::Error);
                }
                self.finish_turn();
            }
        }
        if self.auto_follow {
            self.scroll_from_bottom = 0;
        }
    }

    pub fn record_turn_usage_into_session(
        &mut self,
        role: ModelRole,
        delta: &athena_types::TokenUsage,
        base: f64,
    ) {
        self.session_usage.record(role, delta, base);
    }
}

pub fn short_name(model: &str) -> String {
    crate::renderer::short_model_name(model)
}
