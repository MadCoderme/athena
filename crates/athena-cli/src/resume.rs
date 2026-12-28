use std::io::{self, Write};

use athena_types::{ContentPart, Message, MessageRole, RunStatus, SessionSummary};
use chrono::{DateTime, Utc};
use crossterm::cursor::MoveUp;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType, disable_raw_mode, enable_raw_mode};

use crate::markdown::render_markdown;
use crate::renderer::format_tokens;

const MAX_VISIBLE_ROWS: usize = 10;

#[derive(Debug, Clone)]
pub struct ResumeItem {
    pub summary: SessionSummary,
    pub active_msgs: usize,
    pub total_msgs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    Continue,
    Select(String),
    Cancel,
}

#[derive(Debug, Clone)]
pub struct ResumePickerState {
    pub items: Vec<ResumeItem>,
    pub filter: String,
    pub selected: usize,
}

impl ResumePickerState {
    pub fn new(items: Vec<ResumeItem>) -> Self {
        Self {
            items,
            filter: String::new(),
            selected: 0,
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.filter.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.items.len()).collect();
        }
        self.items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                it.summary.id.to_ascii_lowercase().contains(&q)
                    || it.summary.task.to_ascii_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn move_up(&mut self) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected == 0 {
            self.selected = len - 1;
        } else {
            self.selected -= 1;
        }
    }

    pub fn move_down(&mut self) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = (self.selected + 1) % len;
        }
    }

    pub fn push_char(&mut self, c: char) {
        self.filter.push(c);
        self.selected = 0;
    }

    pub fn pop_char(&mut self) {
        self.filter.pop();
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn selected_id(&self) -> Option<&str> {
        let indices = self.filtered_indices();
        let idx = *indices.get(self.selected)?;
        Some(self.items[idx].summary.id.as_str())
    }

    pub fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> PickerAction {
        match (code, modifiers) {
            (KeyCode::Esc, _) => PickerAction::Cancel,
            (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => PickerAction::Cancel,
            (KeyCode::Enter, _) => self
                .selected_id()
                .map(|id| PickerAction::Select(id.to_string()))
                .unwrap_or(PickerAction::Cancel),
            (KeyCode::Up, _) => {
                self.move_up();
                PickerAction::Continue
            }
            (KeyCode::Down, _) => {
                self.move_down();
                PickerAction::Continue
            }
            (KeyCode::Char('p' | 'k'), m) if m.contains(KeyModifiers::CONTROL) => {
                self.move_up();
                PickerAction::Continue
            }
            (KeyCode::Char('n' | 'j'), m) if m.contains(KeyModifiers::CONTROL) => {
                self.move_down();
                PickerAction::Continue
            }
            (KeyCode::Char('k'), KeyModifiers::NONE) if self.filter.is_empty() => {
                self.move_up();
                PickerAction::Continue
            }
            (KeyCode::Char('j'), KeyModifiers::NONE) if self.filter.is_empty() => {
                self.move_down();
                PickerAction::Continue
            }
            (KeyCode::Backspace, _) => {
                self.pop_char();
                PickerAction::Continue
            }
            (KeyCode::Char(c), m)
                if !m.contains(KeyModifiers::CONTROL) && !m.contains(KeyModifiers::ALT) =>
            {
                self.push_char(c);
                PickerAction::Continue
            }
            _ => PickerAction::Continue,
        }
    }
}

pub fn format_relative_time(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - ts).num_seconds().max(0);
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

pub fn status_badge(status: Option<RunStatus>) -> &'static str {
    match status {
        Some(RunStatus::Succeeded) => "✓ done",
        Some(RunStatus::LimitReached) => "▲ limit",
        None | Some(RunStatus::Cancelled) => "○ paused",
        Some(RunStatus::Failed | RunStatus::BudgetExceeded | RunStatus::MaxCyclesExceeded) => {
            "✗ failed"
        }
    }
}

pub fn format_picker_row(
    item: &ResumeItem,
    selected: bool,
    now: DateTime<Utc>,
    ansi: bool,
    max_width: usize,
) -> String {
    let cursor = if selected {
        if ansi { "\x1b[1;36m❯\x1b[0m" } else { "❯" }
    } else {
        " "
    };
    let badge = status_badge(item.summary.status);
    let msgs = if item.total_msgs > item.active_msgs {
        format!("{}a/{}t", item.active_msgs, item.total_msgs)
    } else {
        format!("{} msgs", item.active_msgs)
    };
    let rel = format_relative_time(item.summary.updated_at, now);
    let cost = format!("${:.3}", item.summary.usage.total.cost_usd);
    let prefix_plain = format!(
        "  {}  {}  {}  {}  {}  ",
        item.summary.id, badge, msgs, rel, cost
    );
    let avail = max_width
        .saturating_sub(prefix_plain.chars().count())
        .max(12);
    let task_clean = item
        .summary
        .task
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let task_disp = if task_clean.chars().count() > avail {
        format!(
            "{}…",
            task_clean
                .chars()
                .take(avail.saturating_sub(1))
                .collect::<String>()
        )
    } else {
        task_clean
    };

    if ansi && selected {
        format!(
            "{cursor} \x1b[1m{}\x1b[0m  {badge}  \x1b[2m{msgs}  {rel}  {cost}\x1b[0m  \x1b[36m{task_disp}\x1b[0m",
            item.summary.id
        )
    } else if ansi {
        format!(
            "{cursor} {}  \x1b[2m{badge}  {msgs}  {rel}  {cost}\x1b[0m  {task_disp}",
            item.summary.id
        )
    } else {
        format!(
            "{cursor} {}  {badge}  {msgs}  {rel}  {cost}  {task_disp}",
            item.summary.id
        )
    }
}

struct RawModeGuard;

impl RawModeGuard {
    fn enable() -> Result<Self, String> {
        enable_raw_mode().map_err(|e| format!("failed to enable raw mode: {e}"))?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

/// Renders an inline arrow-key session picker (no alt-screen hijack).
/// Erases the picker lines cleanly upon selection or cancel.
pub fn pick_session_interactive(
    items: &[ResumeItem],
    ansi: bool,
) -> Result<Option<String>, String> {
    if items.is_empty() {
        return Ok(None);
    }
    let _raw = RawModeGuard::enable()?;
    let mut stdout = io::stdout();
    let mut state = ResumePickerState::new(items.to_vec());
    let now = Utc::now();
    let term_width = crossterm::terminal::size()
        .map(|(w, _)| w as usize)
        .unwrap_or(100)
        .max(60);

    let mut rendered_lines = draw_picker(&mut stdout, &state, now, ansi, term_width)?;

    let result = loop {
        match event::read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                match state.handle_key(key.code, key.modifiers) {
                    PickerAction::Continue => {
                        erase_lines(&mut stdout, rendered_lines);
                        rendered_lines = draw_picker(&mut stdout, &state, now, ansi, term_width)?;
                    }
                    PickerAction::Select(id) => {
                        erase_lines(&mut stdout, rendered_lines);
                        break Ok(Some(id));
                    }
                    PickerAction::Cancel => {
                        erase_lines(&mut stdout, rendered_lines);
                        break Ok(None);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                erase_lines(&mut stdout, rendered_lines);
                break Err(format!("picker input error: {e}"));
            }
        }
    };
    let _ = stdout.flush();
    result
}

fn draw_picker(
    stdout: &mut io::Stdout,
    state: &ResumePickerState,
    now: DateTime<Utc>,
    ansi: bool,
    term_width: usize,
) -> Result<usize, String> {
    let mut lines = Vec::new();
    let header = if state.filter.is_empty() {
        "Resume session (↑/↓ move · type to filter · Enter select · Esc cancel)".to_string()
    } else {
        format!("Resume session · filter: {}", state.filter)
    };
    if ansi {
        lines.push(format!("\x1b[1;36m{header}\x1b[0m"));
    } else {
        lines.push(header);
    }

    let indices = state.filtered_indices();
    if indices.is_empty() {
        let msg = "  (no matching sessions)";
        if ansi {
            lines.push(format!("\x1b[2m{msg}\x1b[0m"));
        } else {
            lines.push(msg.to_string());
        }
    } else {
        let total = indices.len();
        let half = MAX_VISIBLE_ROWS / 2;
        let start = state
            .selected
            .saturating_sub(half)
            .min(total.saturating_sub(MAX_VISIBLE_ROWS));
        let end = (start + MAX_VISIBLE_ROWS).min(total);
        for (vis_pos, &item_idx) in indices[start..end].iter().enumerate() {
            let abs_pos = start + vis_pos;
            let row = format_picker_row(
                &state.items[item_idx],
                abs_pos == state.selected,
                now,
                ansi,
                term_width,
            );
            lines.push(row);
        }
        if total > MAX_VISIBLE_ROWS {
            let foot = format!("  … showing {}-{} of {total}", start + 1, end);
            if ansi {
                lines.push(format!("\x1b[2m{foot}\x1b[0m"));
            } else {
                lines.push(foot);
            }
        }
    }

    let count = lines.len();
    for line in &lines {
        write!(stdout, "\r{line}\r\n").map_err(|e| e.to_string())?;
    }
    stdout.flush().map_err(|e| e.to_string())?;
    Ok(count)
}

fn erase_lines(stdout: &mut io::Stdout, count: usize) {
    if count > 0 {
        let _ = execute!(
            stdout,
            MoveUp(count as u16),
            Clear(ClearType::FromCursorDown)
        );
        let _ = stdout.flush();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeArgs {
    pub session_id: Option<String>,
    /// `None` means `--all`. Default is `Some(6)`.
    pub tail: Option<usize>,
}

/// Parses arguments passed to `/resume`:
/// - `/resume` -> `{ session_id: None, tail: Some(6) }`
/// - `/resume <id>` -> `{ session_id: Some(id), tail: Some(6) }`
/// - `/resume <id> --all` -> `{ session_id: Some(id), tail: None }`
/// - `/resume <id> --tail 10` -> `{ session_id: Some(id), tail: Some(10) }`
pub fn parse_resume_args(rest: &str) -> ResumeArgs {
    let mut session_id = None;
    let mut tail = Some(6usize);
    let mut tokens = rest.split_whitespace();
    while let Some(tok) = tokens.next() {
        match tok {
            "--all" => tail = None,
            "--tail" => {
                if let Some(n_str) = tokens.next()
                    && let Ok(n) = n_str.parse::<usize>()
                {
                    tail = Some(n.max(1));
                }
            }
            other if !other.starts_with("--") && session_id.is_none() => {
                session_id = Some(other.to_string());
            }
            _ => {}
        }
    }
    ResumeArgs { session_id, tail }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayToolSummary {
    pub name: String,
    pub target: Option<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayTurn {
    pub user_text: String,
    pub tools: Vec<ReplayToolSummary>,
    pub assistant_text: String,
}

/// Extracts scannable conversational turns with collapsed tool-call summaries
/// from raw SQLite `(node, Message)` rows.
pub fn extract_replay_turns(messages: &[(String, Message)]) -> Vec<ReplayTurn> {
    let mut turns: Vec<ReplayTurn> = Vec::new();
    let mut current: Option<ReplayTurn> = None;
    let mut pending_tool_idx: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for (node, msg) in messages {
        match msg.role {
            MessageRole::User => {
                let text = msg.text_concat();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if node == "repair" || trimmed.starts_with("[Mid-run user guidance]:") {
                    continue;
                }
                if let Some(t) = current.take() {
                    turns.push(t);
                    pending_tool_idx.clear();
                }
                current = Some(ReplayTurn {
                    user_text: trimmed.to_string(),
                    tools: Vec::new(),
                    assistant_text: String::new(),
                });
            }
            MessageRole::Assistant => {
                let turn = current.get_or_insert_with(|| ReplayTurn {
                    user_text: String::new(),
                    tools: Vec::new(),
                    assistant_text: String::new(),
                });
                let mut text_parts = Vec::new();
                for part in &msg.content {
                    match part {
                        ContentPart::ToolUse { id, name, input } => {
                            let target = input
                                .get("path")
                                .or_else(|| input.get("file_path"))
                                .or_else(|| input.get("pattern"))
                                .or_else(|| input.get("command"))
                                .and_then(serde_json::Value::as_str)
                                .map(|s| {
                                    if s.chars().count() > 36 {
                                        format!("{}…", s.chars().take(35).collect::<String>())
                                    } else {
                                        s.to_string()
                                    }
                                });
                            let idx = turn.tools.len();
                            turn.tools.push(ReplayToolSummary {
                                name: name.clone(),
                                target,
                                ok: true,
                            });
                            pending_tool_idx.insert(id.clone(), idx);
                        }
                        ContentPart::Text { text } if !text.trim().is_empty() => {
                            text_parts.push(text.trim().to_string());
                        }
                        _ => {}
                    }
                }
                if !text_parts.is_empty() {
                    let combined = text_parts.join("\n");
                    if node == "chat_assistant" {
                        if turn.assistant_text.is_empty() {
                            // Strip auto-prepended `Actions:` block if tool calls were already captured.
                            if !turn.tools.is_empty()
                                && let Some((_, rest)) = combined.split_once("\n\n")
                            {
                                turn.assistant_text = rest.trim().to_string();
                            } else {
                                turn.assistant_text = combined;
                            }
                        }
                    } else {
                        turn.assistant_text = combined;
                    }
                }
            }
            MessageRole::Tool => {
                if let Some(ref mut turn) = current {
                    for part in &msg.content {
                        if let ContentPart::ToolResult {
                            tool_use_id,
                            is_error,
                            ..
                        } = part
                            && let Some(&idx) = pending_tool_idx.get(tool_use_id)
                            && let Some(entry) = turn.tools.get_mut(idx)
                        {
                            entry.ok = !*is_error;
                        }
                    }
                }
            }
            MessageRole::System => {}
        }
    }
    if let Some(t) = current {
        turns.push(t);
    }
    turns
}

/// Formats the scannable Resumed History Preview shown after `/resume`.
pub fn format_resumed_history_preview(
    session_id: &str,
    turns: &[ReplayTurn],
    total_active_msgs: usize,
    est_tokens: u64,
    tail: Option<usize>,
    ansi: bool,
) -> String {
    let mut out = String::new();
    let tok_str = format_tokens(est_tokens);
    let shown_slice: &[ReplayTurn] = match tail {
        Some(n) if turns.len() > n => &turns[turns.len() - n..],
        _ => turns,
    };
    let header_detail = match tail {
        Some(_) if shown_slice.len() < turns.len() => format!(
            "showing last {} of {} msgs · ~{tok_str} est. tokens",
            shown_slice.len(),
            total_active_msgs
        ),
        _ => format!(
            "showing {} of {} msgs · ~{tok_str} est. tokens",
            shown_slice.len(),
            total_active_msgs
        ),
    };
    let divider = format!("── Resumed session {session_id} ({header_detail}) ──");
    if ansi {
        out.push_str(&format!("\n\x1b[2;36m{divider}\x1b[0m\n"));
    } else {
        out.push_str(&format!("\n{divider}\n"));
    }

    for turn in shown_slice {
        if !turn.user_text.is_empty() {
            if ansi {
                out.push_str(&format!(
                    "\n  \x1b[1;36m┃ you\x1b[0m\n  \x1b[1;36m┃\x1b[0m \x1b[1m{}\x1b[0m\n\n",
                    turn.user_text
                ));
            } else {
                out.push_str(&format!("\n  ┃ you\n  ┃ {}\n\n", turn.user_text));
            }
        }
        if !turn.tools.is_empty() || !turn.assistant_text.trim().is_empty() {
            if ansi {
                out.push_str("  \x1b[1;34m◆ athena\x1b[0m\n");
            } else {
                out.push_str("  ◆ athena\n");
            }
        }
        if !turn.tools.is_empty() {
            let all_ok = turn.tools.iter().all(|t| t.ok);
            let mark = if all_ok {
                if ansi { "\x1b[32m✓\x1b[0m" } else { "✓" }
            } else if ansi {
                "\x1b[31m✗\x1b[0m"
            } else {
                "✗"
            };
            let labels: Vec<String> = turn
                .tools
                .iter()
                .take(4)
                .map(|t| match &t.target {
                    Some(arg) if matches!(t.name.as_str(), "write_file" | "edit_file") => {
                        format!("{}({arg})", t.name)
                    }
                    _ => t.name.clone(),
                })
                .collect();
            let extra = if turn.tools.len() > 4 {
                format!(", +{}", turn.tools.len() - 4)
            } else {
                String::new()
            };
            let plural = if turn.tools.len() == 1 {
                "tool"
            } else {
                "tools"
            };
            let body = format!(
                "· {} {plural}: {}{extra} ",
                turn.tools.len(),
                labels.join(", ")
            );
            if ansi {
                out.push_str(&format!("    \x1b[2m{body}\x1b[0m{mark}\n"));
            } else {
                out.push_str(&format!("    {body}{mark}\n"));
            }
        }
        if !turn.assistant_text.trim().is_empty() {
            let rendered = render_markdown(&turn.assistant_text, ansi);
            for line in rendered.lines() {
                out.push_str(&format!("    {line}\n"));
            }
        }
    }

    if est_tokens > 16_000 {
        let tip = format!(
            "  ℹ Session context is ~{tok_str} tokens — run /compact to speed up turns and save tokens."
        );
        if ansi {
            out.push_str(&format!("\n\x1b[33m{tip}\x1b[0m\n"));
        } else {
            out.push_str(&format!("\n{tip}\n"));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use athena_types::BackendKind;
    use serde_json::json;

    fn sample_item(id: &str, task: &str) -> ResumeItem {
        ResumeItem {
            summary: SessionSummary {
                id: id.into(),
                workspace: "/tmp".into(),
                backend: BackendKind::Local,
                task: task.into(),
                status: None,
                snapshot_id: None,
                usage: Default::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
            active_msgs: 6,
            total_msgs: 6,
        }
    }

    #[test]
    fn picker_filtering_wrap_around_and_cancel() {
        let mut state = ResumePickerState::new(vec![
            sample_item("chat-100", "Fix auth middleware"),
            sample_item("chat-200", "Add TypeScript tests"),
            sample_item("run-300", "Optimize SQLite query"),
        ]);

        assert_eq!(state.filtered_indices(), vec![0, 1, 2]);
        assert_eq!(state.selected_id(), Some("chat-100"));

        // Wrap-around Up from 0 -> 2.
        state.handle_key(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(state.selected_id(), Some("run-300"));

        // Wrap-around Down from 2 -> 0.
        state.handle_key(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(state.selected_id(), Some("chat-100"));

        // Filter by task substring.
        for ch in "typescript".chars() {
            state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(state.filtered_indices(), vec![1]);
        assert_eq!(state.selected_id(), Some("chat-200"));

        // Backspace clears back and filter by ID.
        state.filter.clear();
        for ch in "300".chars() {
            state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(state.filtered_indices(), vec![2]);
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE),
            PickerAction::Select("run-300".into())
        );

        assert_eq!(
            state.handle_key(KeyCode::Esc, KeyModifiers::NONE),
            PickerAction::Cancel
        );
    }

    #[test]
    fn resumed_history_preview_collapses_tools_and_emits_token_hint() {
        let msgs = vec![
            ("chat_user".into(), Message::user_text("Build app.ts")),
            (
                "code".into(),
                Message {
                    role: MessageRole::Assistant,
                    content: vec![
                        ContentPart::ToolUse {
                            id: "t1".into(),
                            name: "read_file".into(),
                            input: json!({ "path": "package.json" }),
                        },
                        ContentPart::ToolUse {
                            id: "t2".into(),
                            name: "write_file".into(),
                            input: json!({ "path": "src/app.ts" }),
                        },
                    ],
                    cache_control: None,
                },
            ),
            (
                "code".into(),
                Message {
                    role: MessageRole::Tool,
                    content: vec![
                        ContentPart::ToolResult {
                            tool_use_id: "t1".into(),
                            name: "read_file".into(),
                            content: "ok".into(),
                            is_error: false,
                        },
                        ContentPart::ToolResult {
                            tool_use_id: "t2".into(),
                            name: "write_file".into(),
                            content: "ok".into(),
                            is_error: false,
                        },
                    ],
                    cache_control: None,
                },
            ),
            (
                "code".into(),
                Message::assistant_text("Created **src/app.ts**."),
            ),
            ("chat_user".into(), Message::user_text("Add health route")),
            (
                "chat_assistant".into(),
                Message::assistant_text("Added `/health`."),
            ),
        ];

        let turns = extract_replay_turns(&msgs);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].tools.len(), 2);

        let preview =
            format_resumed_history_preview("chat-999", &turns, 43, 18_400, Some(6), false);
        assert!(
            preview.contains("Resumed session chat-999"),
            "got:\n{preview}"
        );
        assert!(
            preview.contains("┃ you\n  ┃ Build app.ts"),
            "got:\n{preview}"
        );
        assert!(preview.contains("◆ athena"), "got:\n{preview}");
        assert!(
            preview.contains("· 2 tools: read_file, write_file(src/app.ts) ✓"),
            "got:\n{preview}"
        );
        assert!(preview.contains("Created src/app.ts."), "got:\n{preview}");
        assert!(
            preview.contains("run /compact to speed up turns and save tokens"),
            "got:\n{preview}"
        );
    }

    #[test]
    fn parse_resume_args_handles_id_all_and_tail() {
        assert_eq!(
            parse_resume_args(""),
            ResumeArgs {
                session_id: None,
                tail: Some(6)
            }
        );
        assert_eq!(
            parse_resume_args("chat-1 --all"),
            ResumeArgs {
                session_id: Some("chat-1".into()),
                tail: None
            }
        );
        assert_eq!(
            parse_resume_args("chat-1 --tail 10"),
            ResumeArgs {
                session_id: Some("chat-1".into()),
                tail: Some(10)
            }
        );
    }
}
