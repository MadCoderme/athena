use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use athena_types::{AgentEvent, BudgetKind, ModelRole, RunStatus, SessionUsage};
use tokio::sync::{mpsc, oneshot};

use crate::markdown::{StreamingMarkdownRenderer, render_markdown};

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    Json,
    Plain,
    Ansi,
}

impl RenderMode {
    pub fn detect(json: bool) -> Self {
        if json {
            Self::Json
        } else if io::stdout().is_terminal() {
            Self::Ansi
        } else {
            Self::Plain
        }
    }
}

/// Renders `AgentEvent`s cleanly without alt-screen hijack.
pub struct EventRenderer {
    mode: RenderMode,
    verbose: bool,
    show_thinking: bool,
    prior_session_tokens: u64,
    baseline_label: String,
    baseline_model_raw: String,
    active_model_raw: String,
    started_at: Instant,
    trail: Vec<String>,
    last_usage: SessionUsage,
    last_saved_pct: f64,
    in_text: bool,
    in_thinking: bool,
    thinking_at_line_start: bool,
    md_stream: StreamingMarkdownRenderer,
    current_node_label: Option<String>,
    spinner_label: Option<String>,
    spinner_phase: &'static str,
    spinner_started: Instant,
    spinner_frame: usize,
    spinner_visible: bool,
}

impl EventRenderer {
    pub fn new(mode: RenderMode, baseline_model: &str) -> Self {
        Self {
            mode,
            verbose: false,
            show_thinking: false,
            prior_session_tokens: 0,
            baseline_label: short_model_name(baseline_model),
            baseline_model_raw: baseline_model.to_string(),
            active_model_raw: String::new(),
            started_at: Instant::now(),
            trail: Vec::new(),
            last_usage: SessionUsage::default(),
            last_saved_pct: 0.0,
            in_text: false,
            in_thinking: false,
            thinking_at_line_start: true,
            md_stream: StreamingMarkdownRenderer::new(mode == RenderMode::Ansi),
            current_node_label: None,
            spinner_label: None,
            spinner_phase: "waiting...",
            spinner_started: Instant::now(),
            spinner_frame: 0,
            spinner_visible: false,
        }
    }

    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    pub fn with_show_thinking(mut self, show: bool) -> Self {
        self.show_thinking = show;
        self
    }

    pub fn with_prior_session_tokens(mut self, tokens: u64) -> Self {
        self.prior_session_tokens = tokens;
        self
    }

    pub async fn run(self, rx: mpsc::Receiver<AgentEvent>) {
        let (_tx, flush_rx) = mpsc::channel(1);
        self.run_with_flush(rx, flush_rx).await;
    }

    pub async fn run_with_flush(
        mut self,
        mut rx: mpsc::Receiver<AgentEvent>,
        mut flush_rx: mpsc::Receiver<oneshot::Sender<()>>,
    ) {
        let stdout = io::stdout();
        let use_spinner = self.mode == RenderMode::Ansi && io::stderr().is_terminal();
        let mut tick = tokio::time::interval(Duration::from_millis(120));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                maybe_event = rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    if use_spinner {
                        self.clear_spinner_stderr();
                    }
                    let mut handle = stdout.lock();
                    self.render_event(&event, &mut handle);
                    let _ = handle.flush();
                }
                maybe_flush = flush_rx.recv() => {
                    if let Some(ack) = maybe_flush {
                        // Drain all already-queued events before clearing spinner and acking.
                        while let Ok(event) = rx.try_recv() {
                            if use_spinner {
                                self.clear_spinner_stderr();
                            }
                            let mut handle = stdout.lock();
                            self.render_event(&event, &mut handle);
                            let _ = handle.flush();
                        }
                        if use_spinner {
                            self.clear_spinner_stderr();
                        }
                        let mut handle = stdout.lock();
                        let _ = handle.flush();
                        let _ = ack.send(());
                    }
                }
                _ = tick.tick(), if use_spinner && self.spinner_label.is_some() => {
                    self.draw_spinner_stderr();
                }
            }
        }
        if use_spinner {
            self.clear_spinner_stderr();
        }
    }

    fn draw_spinner_stderr(&mut self) {
        let Some(label) = &self.spinner_label else {
            return;
        };
        let frame = SPINNER_FRAMES[self.spinner_frame % SPINNER_FRAMES.len()];
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
        let elapsed = self.spinner_started.elapsed().as_secs_f64();
        let mut stderr = io::stderr().lock();
        let _ = write!(
            stderr,
            "\r\x1b[2K\x1b[36m{frame}\x1b[0m {label} {} {elapsed:.1}s",
            self.spinner_phase
        );
        let _ = stderr.flush();
        self.spinner_visible = true;
    }

    fn clear_spinner_stderr(&mut self) {
        if self.spinner_visible {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
            self.spinner_visible = false;
        }
    }

    pub fn render_event(&mut self, event: &AgentEvent, out: &mut dyn Write) {
        if self.mode == RenderMode::Json {
            if let Ok(line) = serde_json::to_string(event) {
                let _ = writeln!(out, "{line}");
            }
            return;
        }

        let ansi = self.mode == RenderMode::Ansi;
        match event {
            AgentEvent::SessionStarted {
                session_id,
                backend,
                ..
            } => {
                self.started_at = Instant::now();
                if ansi {
                    let _ = writeln!(
                        out,
                        "\x1b[1;36m[athena]\x1b[0m session \x1b[1m{session_id}\x1b[0m ({backend:?})"
                    );
                } else {
                    let _ = writeln!(out, "[athena] session {session_id} ({backend:?})");
                }
            }
            AgentEvent::GraphNodeEntered { role, model, .. } => {
                self.close_stream_line(out);
                let label = format!("{}({})", role.as_str(), short_model_name(model));
                self.trail.push(label.clone());
                if *role == ModelRole::Coder {
                    self.active_model_raw = model.clone();
                }
                self.current_node_label = Some(label.clone());
                self.spinner_label = Some(label.clone());
                self.spinner_phase = "waiting...";
                self.spinner_started = Instant::now();
                if ansi {
                    let _ = writeln!(out, "\n\x1b[36m▸ {label}\x1b[0m");
                } else {
                    let _ = writeln!(out, "\n> {label}");
                }
            }
            AgentEvent::TokenDelta {
                text, is_thinking, ..
            } => {
                if *is_thinking {
                    if !self.show_thinking && !self.verbose {
                        if self.spinner_label.is_none() {
                            self.spinner_label = self.current_node_label.clone();
                            self.spinner_started = Instant::now();
                        }
                        self.spinner_phase = "thinking...";
                        return;
                    }
                    self.spinner_label = None;
                    if !self.in_thinking {
                        self.close_stream_line(out);
                        self.in_thinking = true;
                        self.thinking_at_line_start = true;
                        if ansi {
                            let _ = write!(out, "\x1b[2;3;90m");
                        }
                    }
                    for ch in text.chars() {
                        if self.thinking_at_line_start && ch != '\n' {
                            let _ = write!(out, "  💭 ");
                            self.thinking_at_line_start = false;
                        }
                        let _ = write!(out, "{ch}");
                        if ch == '\n' {
                            self.thinking_at_line_start = true;
                        }
                    }
                } else {
                    self.spinner_label = None;
                    if self.in_thinking {
                        self.close_stream_line(out);
                    }
                    self.in_text = true;
                    self.md_stream.push(text, out);
                }
            }
            AgentEvent::ToolBatchStarted { calls, parallel } => {
                self.spinner_label = None;
                self.close_stream_line(out);
                let mode_tag = if *parallel { " (parallel)" } else { "" };
                let items: Vec<String> = calls
                    .iter()
                    .map(|c| format!("{}({})", c.name, c.args_preview))
                    .collect();
                if ansi {
                    let _ = writeln!(
                        out,
                        "\x1b[2m  • tools{mode_tag}: {}\x1b[0m",
                        items.join(", ")
                    );
                } else {
                    let _ = writeln!(out, "  * tools{mode_tag}: {}", items.join(", "));
                }
            }
            AgentEvent::ToolCompleted {
                name,
                duration_ms,
                truncated_chars,
                ok,
                summary,
                ..
            } => {
                let mark = if *ok { "✓" } else { "✗" };
                let trunc = if *truncated_chars > 0 {
                    format!(" [clipped {truncated_chars}c]")
                } else {
                    String::new()
                };
                let formatted = format_tool_summary_styled(summary, self.verbose, ansi);
                if ansi {
                    let color = if *ok { "\x1b[32m" } else { "\x1b[31m" };
                    if formatted.contains('\n') {
                        let _ = writeln!(
                            out,
                            "  {color}{mark}\x1b[0m {name} \x1b[2m({duration_ms}ms){trunc}\x1b[0m"
                        );
                        for line in formatted.lines() {
                            let _ = writeln!(out, "    {line}");
                        }
                    } else {
                        let _ = writeln!(
                            out,
                            "  {color}{mark}\x1b[0m {name} \x1b[2m({duration_ms}ms){trunc}\x1b[0m {formatted}"
                        );
                    }
                } else if formatted.contains('\n') {
                    let _ = writeln!(out, "  {mark} {name} ({duration_ms}ms){trunc}");
                    for line in formatted.lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                } else {
                    let _ = writeln!(out, "  {mark} {name} ({duration_ms}ms){trunc} {formatted}");
                }
            }
            AgentEvent::DiffProposed {
                path,
                unified_diff,
                added,
                removed,
            } => {
                self.close_stream_line(out);
                if ansi {
                    let _ = writeln!(
                        out,
                        "  \x1b[1mdiff\x1b[0m {path} (\x1b[32m+{added}\x1b[0m / \x1b[31m-{removed}\x1b[0m)"
                    );
                    for line in unified_diff.lines() {
                        if line.starts_with('+') && !line.starts_with("+++") {
                            let _ = writeln!(out, "    \x1b[32m{line}\x1b[0m");
                        } else if line.starts_with('-') && !line.starts_with("---") {
                            let _ = writeln!(out, "    \x1b[31m{line}\x1b[0m");
                        } else if line.starts_with("@@") {
                            let _ = writeln!(out, "    \x1b[36m{line}\x1b[0m");
                        } else {
                            let _ = writeln!(out, "    {line}");
                        }
                    }
                } else {
                    let _ = writeln!(out, "  diff {path} (+{added} / -{removed})");
                    for line in unified_diff.lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                }
            }
            AgentEvent::VerifierFinished {
                command,
                passed,
                minified_output,
                ..
            } => {
                self.close_stream_line(out);
                let mark = if *passed { "✓" } else { "✗" };
                let short_cmd = command.split_whitespace().next().unwrap_or(command);
                self.trail.push(format!("verify({short_cmd} {mark})"));
                let already_note =
                    if *passed && minified_output == athena_core::ALREADY_VERIFIED_MARKER {
                        if ansi {
                            " \x1b[2m(already verified in turn)\x1b[0m"
                        } else {
                            " (already verified in turn)"
                        }
                    } else {
                        ""
                    };
                if ansi {
                    let color = if *passed { "\x1b[32m" } else { "\x1b[31m" };
                    let _ = writeln!(out, "  {color}verify {mark}\x1b[0m {command}{already_note}");
                } else {
                    let _ = writeln!(out, "  verify {mark} {command}{already_note}");
                }
                if !*passed && !minified_output.trim().is_empty() {
                    for line in minified_output.lines().take(20) {
                        let _ = writeln!(out, "    {line}");
                    }
                }
            }
            AgentEvent::EscalationTriggered {
                reason,
                from_role,
                to_role,
            } => {
                self.close_stream_line(out);
                if ansi {
                    let _ = writeln!(
                        out,
                        "\x1b[33m  ▲ escalate: {} → {} ({reason})\x1b[0m",
                        role_label(*from_role),
                        role_label(*to_role)
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "  ^ escalate: {} -> {} ({reason})",
                        role_label(*from_role),
                        role_label(*to_role)
                    );
                }
            }
            AgentEvent::ProviderRetry {
                status,
                delay_ms,
                attempt,
                max_attempts,
                reason,
                ..
            } => {
                self.close_stream_line(out);
                let line = if *status == Some(413) && *delay_ms == 0 {
                    format!("↻ {reason}")
                } else {
                    let secs = *delay_ms as f64 / 1000.0;
                    let status_str = status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "net".to_string());
                    format!(
                        "↻ provider {status_str}, retrying in {secs:.1}s (attempt {attempt}/{max_attempts})"
                    )
                };
                if ansi {
                    let _ = writeln!(out, "\x1b[33m  {line}\x1b[0m");
                } else {
                    let _ = writeln!(out, "  {}", line.replace('↻', "~"));
                }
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
                self.spinner_label = None;
                if self.verbose {
                    self.close_stream_line(out);
                    let ttft_s = *ttft_ms as f64 / 1000.0;
                    let total_s = *total_ms as f64 / 1000.0;
                    let gen_s = (*total_ms as f64 - *ttft_ms as f64).max(1.0) / 1000.0;
                    let tok_per_s = *output_tokens as f64 / gen_s;
                    let line = format!(
                        "[timing] {}({}) ttft={ttft_s:.1}s total={total_s:.1}s tok/s={tok_per_s:.1} in={input_tokens} cached={cached_tokens} out={output_tokens}",
                        role.as_str(),
                        short_model_name(model)
                    );
                    if ansi {
                        let _ = writeln!(out, "\x1b[2m  {line}\x1b[0m");
                    } else {
                        let _ = writeln!(out, "  {line}");
                    }
                }
            }
            AgentEvent::UsageUpdated {
                usage,
                est_saved_pct,
            } => {
                self.last_usage = usage.clone();
                self.last_saved_pct = *est_saved_pct;
            }
            AgentEvent::ContextCompacted {
                before_tokens,
                after_tokens,
                checkpoint_path,
            } => {
                self.close_stream_line(out);
                let msg = format!(
                    "compacted context {} -> {} tokens (anchor: {checkpoint_path})",
                    format_tokens(*before_tokens),
                    format_tokens(*after_tokens)
                );
                if ansi {
                    let _ = writeln!(out, "\x1b[36m  ◆ {msg}\x1b[0m");
                } else {
                    let _ = writeln!(out, "  * {msg}");
                }
            }
            AgentEvent::UserSteered { message } => {
                self.close_stream_line(out);
                if ansi {
                    let _ = writeln!(out, "\x1b[33m  ↳ steering: {message}\x1b[0m");
                } else {
                    let _ = writeln!(out, "  -> steering: {message}");
                }
            }
            AgentEvent::BtwAnswered {
                question, answer, ..
            } => {
                self.close_stream_line(out);
                let rendered = render_markdown(answer, ansi);
                if ansi {
                    let _ = writeln!(out, "\n\x1b[35m┌─ btw: {question}\x1b[0m");
                    for line in rendered.lines() {
                        let _ = writeln!(out, "\x1b[35m│\x1b[0m {line}");
                    }
                    let _ = writeln!(out, "\x1b[35m└─\x1b[0m");
                } else {
                    let _ = writeln!(out, "\n+-- btw: {question}");
                    for line in rendered.lines() {
                        let _ = writeln!(out, "| {line}");
                    }
                    let _ = writeln!(out, "+--");
                }
            }
            AgentEvent::BudgetReached {
                kind,
                current,
                limit,
            } => {
                self.spinner_label = None;
                self.close_stream_line(out);
                let msg = match kind {
                    BudgetKind::StepLimit => format!("▲ step limit reached ({current}/{limit})"),
                    BudgetKind::CostLimit => format!("▲ cost limit reached ({current} / {limit})"),
                };
                if ansi {
                    let _ = writeln!(out, "\x1b[33m  {msg}\x1b[0m");
                } else {
                    let _ = writeln!(out, "  {msg}");
                }
            }
            AgentEvent::SwarmStarted {
                topology,
                worker_ids,
            } => {
                self.spinner_label = None;
                self.close_stream_line(out);
                let msg = format!(
                    "⚡ swarm({topology}) started [{}]: {}",
                    worker_ids.len(),
                    worker_ids.join(", ")
                );
                if ansi {
                    let _ = writeln!(out, "\x1b[36m  {msg}\x1b[0m");
                } else {
                    let _ = writeln!(out, "  {msg}");
                }
            }
            AgentEvent::SwarmWorkerUpdated {
                worker_id,
                label,
                status,
                step,
                max_steps,
                cost_usd,
                elapsed_ms,
                ..
            } => {
                if status != &athena_types::SwarmWorkerStatus::Running || self.verbose {
                    let mark = match status {
                        athena_types::SwarmWorkerStatus::Running => "⠋",
                        athena_types::SwarmWorkerStatus::Succeeded => "✓",
                        athena_types::SwarmWorkerStatus::Failed => "✗",
                        athena_types::SwarmWorkerStatus::Cancelled => "⊘",
                    };
                    let msg = format!(
                        "    {worker_id}({label} {mark} step {step}/{max_steps} {:.1}s ${cost_usd:.3})",
                        *elapsed_ms as f64 / 1000.0
                    );
                    if ansi {
                        let _ = writeln!(out, "\x1b[2m{msg}\x1b[0m");
                    } else {
                        let _ = writeln!(out, "{msg}");
                    }
                }
            }
            AgentEvent::SwarmMerged {
                conflicts,
                passed,
                summary,
            } => {
                let mark = if *passed { "✓" } else { "✗" };
                let conflict_note = if conflicts.is_empty() {
                    String::new()
                } else {
                    format!(" (conflicts: {})", conflicts.join(", "))
                };
                if ansi {
                    let c = if *passed { "\x1b[32m" } else { "\x1b[31m" };
                    let _ = writeln!(out, "  {c}{mark}\x1b[0m swarm: {summary}{conflict_note}");
                } else {
                    let _ = writeln!(out, "  {mark} swarm: {summary}{conflict_note}");
                }
            }
            AgentEvent::ToolGroupsLoaded {
                groups,
                tool_count,
                schema_tokens_added,
            } => {
                let line = format!(
                    "  · loaded tools: {} (+{tool_count} tools · ~{schema_tokens_added} tok)",
                    groups.join(", ")
                );
                if ansi {
                    let _ = writeln!(out, "\x1b[2m{line}\x1b[0m");
                } else {
                    let _ = writeln!(out, "{line}");
                }
            }
            AgentEvent::RunCompleted {
                status,
                summary,
                active_duration_ms,
            } => {
                self.spinner_label = None;
                self.close_stream_line(out);
                let elapsed = active_duration_ms
                    .map(|ms| ms as f64 / 1000.0)
                    .unwrap_or_else(|| self.started_at.elapsed().as_secs_f64());
                let hide_baseline = self.baseline_model_raw.trim().is_empty()
                    || (!self.active_model_raw.is_empty()
                        && short_model_name(&self.baseline_model_raw)
                            == short_model_name(&self.active_model_raw));
                let hud = format_hud_with_session(
                    &self.trail,
                    &self.last_usage,
                    elapsed,
                    self.last_saved_pct,
                    if hide_baseline {
                        ""
                    } else {
                        &self.baseline_label
                    },
                    self.prior_session_tokens,
                    ansi,
                );
                let _ = writeln!(out, "\n{hud}");
                match status {
                    RunStatus::LimitReached => {
                        if ansi {
                            let _ = writeln!(out, "\x1b[33m[athena] stopped at step limit\x1b[0m");
                        } else {
                            let _ = writeln!(out, "[athena] stopped at step limit");
                        }
                    }
                    RunStatus::BudgetExceeded => {
                        if ansi {
                            let _ = writeln!(out, "\x1b[33m[athena] stopped at cost limit\x1b[0m");
                        } else {
                            let _ = writeln!(out, "[athena] stopped at cost limit");
                        }
                    }
                    RunStatus::Succeeded => {}
                    other if !summary.trim().is_empty() => {
                        let _ = writeln!(out, "status: {other:?} — {summary}");
                    }
                    _ => {}
                }
            }
        }
    }

    fn close_stream_line(&mut self, out: &mut dyn Write) {
        if self.in_thinking {
            if self.mode == RenderMode::Ansi {
                let _ = write!(out, "\x1b[0m");
            }
            let _ = writeln!(out);
            self.in_thinking = false;
            self.thinking_at_line_start = true;
        } else if self.in_text {
            self.md_stream.finish(out);
            self.in_text = false;
        }
    }
}

/// Formats tool output summaries: keeps short multi-line outputs (`<= 3` non-empty
/// lines and `<= 240` chars) intact so e.g. `Lines: 2\nChars: 15` is never truncated.
/// When clipping multi-line output onto 1 line, appends `(+N lines)`.
#[cfg(test)]
pub fn format_tool_summary(summary: &str, verbose: bool) -> String {
    format_tool_summary_styled(summary, verbose, false)
}

fn has_line_range_header(line: &str) -> bool {
    line.contains("(lines ") && line.contains(" of ") && line.ends_with(')')
}

fn strip_redundant_line_count(line: &str) -> String {
    if let Some(idx) = line.rfind(" (+")
        && line[idx..].ends_with(" lines)")
        && has_line_range_header(&line[..idx])
    {
        return line[..idx].to_string();
    }
    line.to_string()
}

pub fn format_tool_summary_styled(summary: &str, verbose: bool, ansi: bool) -> String {
    let lines: Vec<&str> = summary
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    if verbose {
        return lines.join("\n");
    }
    let joined = lines.join("\n");
    let display = if lines.len() <= 3 && joined.chars().count() <= 240 {
        if lines.len() == 1 {
            strip_redundant_line_count(lines[0])
        } else {
            joined
        }
    } else {
        let head = strip_redundant_line_count(lines[0]);
        let extra = lines.len().saturating_sub(1);
        if extra > 0 && !has_line_range_header(&head) && !head.ends_with(')') {
            format!("{head} (+{extra} lines)")
        } else {
            head
        }
    };
    if ansi
        && let Some(idx) = display.rfind(" (+")
        && display[idx..].ends_with(" lines)")
    {
        return format!("{}\x1b[2m{}\x1b[0m", &display[..idx], &display[idx..]);
    }
    display
}

#[cfg(test)]
pub fn format_hud(
    trail: &[String],
    usage: &SessionUsage,
    elapsed_secs: f64,
    est_saved_pct: f64,
    baseline_label: &str,
    ansi: bool,
) -> String {
    format_hud_with_session(
        trail,
        usage,
        elapsed_secs,
        est_saved_pct,
        baseline_label,
        0,
        ansi,
    )
}

pub fn format_hud_with_session(
    trail: &[String],
    usage: &SessionUsage,
    elapsed_secs: f64,
    est_saved_pct: f64,
    baseline_label: &str,
    prior_session_tokens: u64,
    ansi: bool,
) -> String {
    let route = if trail.is_empty() {
        "idle".to_string()
    } else {
        trail.join(" ─► ")
    };
    let turn_tokens = usage.total.total_input() + usage.total.output;
    let tokens_str = format_tokens(turn_tokens);
    let cache_pct = usage.cache_hit_pct();
    let cost = usage.total.cost_usd;
    let saved = est_saved_pct.round() as i64;
    let has_baseline = !baseline_label.trim().is_empty() && usage.baseline_cost_usd > 0.0;

    let cost_segment = if cost <= 0.0 {
        if has_baseline {
            if ansi {
                format!(
                    "cost: \x1b[32mfree\x1b[0m | est. \x1b[32m~${:.3} saved vs {baseline_label}\x1b[0m",
                    usage.baseline_cost_usd
                )
            } else {
                format!(
                    "cost: free | est. ~${:.3} saved vs {baseline_label}",
                    usage.baseline_cost_usd
                )
            }
        } else {
            "cost: free".to_string()
        }
    } else if has_baseline {
        if ansi {
            format!(
                "cost: \x1b[1m${cost:.3}\x1b[0m | saved: \x1b[32m~{saved}% vs {baseline_label}\x1b[0m"
            )
        } else {
            format!("cost: ${cost:.3} | saved: ~{saved}% vs {baseline_label}")
        }
    } else if ansi {
        format!("cost: \x1b[1m${cost:.3}\x1b[0m")
    } else {
        format!("cost: ${cost:.3}")
    };

    let metrics_line = if prior_session_tokens > 0 {
        let session_str = format_tokens(prior_session_tokens + turn_tokens);
        format!(
            "turn: {elapsed_secs:.1}s · {tokens_str} tok ({cache_pct:.0}% cached) | session: {session_str} tok | {cost_segment}"
        )
    } else {
        format!(
            "tokens: {tokens_str} ({cache_pct:.0}% cached) | time: {elapsed_secs:.1}s | {cost_segment}"
        )
    };

    if ansi {
        format!("\x1b[1;36m[athena]\x1b[0m {route}\n         {metrics_line}")
    } else {
        format!("[athena] {route}\n         {metrics_line}")
    }
}

pub fn format_tokens(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

pub fn short_model_name(model: &str) -> String {
    let bare = model.rsplit('/').next().unwrap_or(model);
    if bare.contains("opus") {
        "opus".to_string()
    } else if bare.contains("sonnet") {
        "sonnet".to_string()
    } else if bare.contains("haiku") {
        "haiku".to_string()
    } else if bare.contains("qwen") && bare.contains("3b") {
        "qwen-3b".to_string()
    } else if bare.len() > 18 {
        bare[..18].to_string()
    } else {
        bare.to_string()
    }
}

fn role_label(role: ModelRole) -> &'static str {
    role.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use athena_types::{BackendKind, GraphNode, TokenUsage};

    #[test]
    fn hud_matches_compact_format() {
        let mut usage = SessionUsage::default();
        usage.record(
            ModelRole::Coder,
            &TokenUsage {
                input: 2_000,
                output: 200,
                cache_read: 12_000,
                cache_write: 0,
                cost_usd: 0.036,
            },
            0.116,
        );
        let trail = vec![
            "scout(qwen-3b)".to_string(),
            "coder(sonnet)".to_string(),
            "verify(cargo ✓)".to_string(),
        ];
        let hud = format_hud(&trail, &usage, 8.7, 69.0, "opus", false);
        assert!(hud.contains("[athena] scout(qwen-3b) ─► coder(sonnet) ─► verify(cargo ✓)"));
        assert!(hud.contains("tokens: 14.2k (86% cached)"));
        assert!(hud.contains("time: 8.7s"));
        assert!(hud.contains("cost: $0.036"));
        assert!(hud.contains("saved: ~69% vs opus"));
    }

    #[test]
    fn renderer_outputs_ndjson_plain_and_ansi() {
        let ev = AgentEvent::GraphNodeEntered {
            node: GraphNode::Scout,
            role: ModelRole::Scout,
            model: "qwen2.5-coder:3b".into(),
        };

        let mut json_buf = Vec::new();
        EventRenderer::new(RenderMode::Json, "opus").render_event(&ev, &mut json_buf);
        let json_str = String::from_utf8(json_buf).expect("utf8");
        let parsed: serde_json::Value = serde_json::from_str(json_str.trim()).expect("json");
        assert_eq!(parsed["type"], "graph_node_entered");

        let mut plain_buf = Vec::new();
        EventRenderer::new(RenderMode::Plain, "opus").render_event(&ev, &mut plain_buf);
        let plain_str = String::from_utf8(plain_buf).expect("utf8");
        assert!(!plain_str.contains("\x1b["));
        assert!(plain_str.contains("scout(qwen-3b)"));

        let mut ansi_buf = Vec::new();
        EventRenderer::new(RenderMode::Ansi, "opus").render_event(&ev, &mut ansi_buf);
        let ansi_str = String::from_utf8(ansi_buf).expect("utf8");
        assert!(ansi_str.contains("\x1b[36m"));

        let mut diff_buf = Vec::new();
        EventRenderer::new(RenderMode::Ansi, "opus").render_event(
            &AgentEvent::SessionStarted {
                session_id: "s1".into(),
                workspace: "/tmp".into(),
                backend: BackendKind::Local,
            },
            &mut diff_buf,
        );
        assert!(String::from_utf8(diff_buf).expect("utf8").contains("s1"));
    }

    #[test]
    fn multiline_short_tool_summary_displays_all_lines() {
        let ev = AgentEvent::ToolCompleted {
            call_id: "c1".into(),
            name: "bash".into(),
            duration_ms: 12,
            truncated_chars: 0,
            ok: true,
            summary: "Lines: 2\nChars: 15".into(),
        };
        let mut buf = Vec::new();
        EventRenderer::new(RenderMode::Plain, "opus").render_event(&ev, &mut buf);
        let text = String::from_utf8(buf).expect("utf8");
        assert!(text.contains("Lines: 2"), "got: {text}");
        assert!(text.contains("Chars: 15"), "got: {text}");
    }

    #[test]
    fn hud_handles_free_model_and_hides_same_model_baseline() {
        let mut usage = SessionUsage::default();
        usage.record(
            ModelRole::Coder,
            &TokenUsage {
                input: 1_000,
                output: 500,
                cache_read: 4_000,
                cache_write: 0,
                cost_usd: 0.0,
            },
            0.041,
        );
        let free_hud = format_hud(&[], &usage, 2.0, 100.0, "sonnet", false);
        assert!(free_hud.contains("cost: free | est. ~$0.041 saved vs sonnet"));

        let same_hud = format_hud(&[], &usage, 2.0, 0.0, "", false);
        assert!(same_hud.contains("cost: free"));
        assert!(!same_hud.contains("saved"));
    }

    #[test]
    fn retry_and_verbose_timing_events_render_cleanly() {
        let mut buf = Vec::new();
        let mut r = EventRenderer::new(RenderMode::Plain, "sonnet").with_verbose(true);
        r.render_event(
            &AgentEvent::ProviderRetry {
                role: ModelRole::Coder,
                model: "qwen3.8-27b".into(),
                status: Some(429),
                delay_ms: 3000,
                attempt: 2,
                max_attempts: 3,
                reason: "rate limited".into(),
            },
            &mut buf,
        );
        r.render_event(
            &AgentEvent::StepTiming {
                role: ModelRole::Coder,
                model: "qwen3.8-27b".into(),
                ttft_ms: 1200,
                total_ms: 6800,
                input_tokens: 3420,
                output_tokens: 230,
                cached_tokens: 2810,
            },
            &mut buf,
        );
        let text = String::from_utf8(buf).expect("utf8");
        assert!(text.contains("provider 429, retrying in 3.0s (attempt 2/3)"));
        assert!(text.contains("[timing] coder(qwen3.8-27b) ttft=1.2s total=6.8s"));
        assert!(text.contains("in=3420 cached=2810 out=230"));
    }

    #[test]
    fn thinking_deltas_suppressed_by_default_and_shown_when_enabled() {
        let mut hidden_buf = Vec::new();
        let mut hidden_r = EventRenderer::new(RenderMode::Ansi, "sonnet");
        hidden_r.render_event(
            &AgentEvent::GraphNodeEntered {
                node: GraphNode::Code,
                role: ModelRole::Coder,
                model: "qwen3.8-27b".into(),
            },
            &mut hidden_buf,
        );
        hidden_r.render_event(
            &AgentEvent::TokenDelta {
                role: ModelRole::Coder,
                text: "secret chain of thought".into(),
                is_thinking: true,
            },
            &mut hidden_buf,
        );
        assert_eq!(hidden_r.spinner_phase, "thinking...");
        assert!(hidden_r.spinner_label.is_some());
        hidden_r.render_event(
            &AgentEvent::TokenDelta {
                role: ModelRole::Coder,
                text: "Final answer.".into(),
                is_thinking: false,
            },
            &mut hidden_buf,
        );
        assert!(hidden_r.spinner_label.is_none());
        hidden_r.render_event(
            &AgentEvent::RunCompleted {
                status: RunStatus::Succeeded,
                summary: "done".into(),
                active_duration_ms: Some(100),
            },
            &mut hidden_buf,
        );
        let hidden_out = String::from_utf8(hidden_buf).expect("utf8");
        assert!(!hidden_out.contains("secret chain of thought"));
        assert!(hidden_out.contains("Final answer."));

        let mut shown_buf = Vec::new();
        let mut shown_r = EventRenderer::new(RenderMode::Ansi, "sonnet").with_show_thinking(true);
        shown_r.render_event(
            &AgentEvent::TokenDelta {
                role: ModelRole::Coder,
                text: "line one\nline two".into(),
                is_thinking: true,
            },
            &mut shown_buf,
        );
        shown_r.render_event(
            &AgentEvent::TokenDelta {
                role: ModelRole::Coder,
                text: "Final answer.".into(),
                is_thinking: false,
            },
            &mut shown_buf,
        );
        shown_r.render_event(
            &AgentEvent::RunCompleted {
                status: RunStatus::Succeeded,
                summary: "done".into(),
                active_duration_ms: Some(100),
            },
            &mut shown_buf,
        );
        let shown_out = String::from_utf8(shown_buf).expect("utf8");
        assert!(shown_out.contains("\x1b[2;3;90m"));
        assert!(shown_out.contains("💭 line one"));
        assert!(shown_out.contains("💭 line two"));
        assert!(shown_out.contains("Final answer."));
    }

    #[test]
    fn hud_shows_turn_and_session_totals_when_prior_tokens_exist() {
        let mut r =
            EventRenderer::new(RenderMode::Plain, "sonnet").with_prior_session_tokens(231_200);
        let mut usage = SessionUsage::default();
        usage.record(
            ModelRole::Coder,
            &TokenUsage {
                input: 19_000,
                output: 1_200,
                cache_read: 14_000,
                cache_write: 0,
                cost_usd: 0.0,
            },
            0.83,
        );
        let mut buf = Vec::new();
        r.render_event(
            &AgentEvent::UsageUpdated {
                usage,
                est_saved_pct: 100.0,
            },
            &mut buf,
        );
        r.render_event(
            &AgentEvent::RunCompleted {
                status: RunStatus::Succeeded,
                summary: "done".into(),
                active_duration_ms: Some(18_400),
            },
            &mut buf,
        );
        let text = String::from_utf8(buf).expect("utf8");
        assert!(text.contains("turn: 18.4s"), "got: {text}");
        assert!(text.contains("34.2k tok (42% cached)"), "got: {text}");
        assert!(text.contains("session: 265.4k tok"), "got: {text}");
    }

    #[test]
    fn hud_prints_limit_warning_on_limit_reached() {
        let mut r = EventRenderer::new(RenderMode::Plain, "sonnet");
        let mut buf = Vec::new();
        r.render_event(
            &AgentEvent::BudgetReached {
                kind: BudgetKind::StepLimit,
                current: "30".into(),
                limit: "30".into(),
            },
            &mut buf,
        );
        r.render_event(
            &AgentEvent::RunCompleted {
                status: RunStatus::LimitReached,
                summary: "Completed half; remaining half.".into(),
                active_duration_ms: Some(4_200),
            },
            &mut buf,
        );
        let text = String::from_utf8(buf).expect("utf8");
        assert!(text.contains("step limit reached (30/30)"), "got: {text}");
        assert!(
            text.contains("[athena] stopped at step limit"),
            "got: {text}"
        );
    }

    #[test]
    fn multiline_clipped_tool_summary_appends_extra_line_count() {
        let raw = "adminRoutes.ts\nauthRoutes.ts\nlinkRoutes.ts\nredirectRoutes.ts";
        let plain = format_tool_summary(raw, false);
        assert_eq!(plain, "adminRoutes.ts (+3 lines)");

        let ansi = format_tool_summary_styled(raw, false, true);
        assert!(ansi.contains("adminRoutes.ts"), "got: {ansi}");
        assert!(ansi.contains("\x1b[2m (+3 lines)\x1b[0m"), "got: {ansi}");
    }

    #[test]
    fn read_file_summary_omits_redundant_extra_line_count() {
        let already = "src/store/types.ts (lines 1..=40 of 40) (+40 lines)";
        assert_eq!(
            format_tool_summary(already, false),
            "src/store/types.ts (lines 1..=40 of 40)"
        );

        let multiline =
            "src/store/types.ts (lines 1..=40 of 40)\n   1 | a\n   2 | b\n   3 | c\n   4 | d";
        assert_eq!(
            format_tool_summary(multiline, false),
            "src/store/types.ts (lines 1..=40 of 40)"
        );
    }
}
