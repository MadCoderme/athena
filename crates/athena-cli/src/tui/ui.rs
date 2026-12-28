use athena_types::BudgetKind;
use chrono::Utc;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::renderer::format_tokens;
use crate::resume::format_picker_row;
use crate::tui::app::{HitlInputMode, NoticeLevel, PendingHitlRequest, TranscriptEntry, TuiApp};
use crate::tui::markdown::render_markdown_lines;
use crate::tui::theme::Theme;

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn draw(frame: &mut Frame, app: &mut TuiApp, theme: &Theme) {
    let area = frame.area();
    if area.width < 20 || area.height < 8 {
        return;
    }

    if theme.has_opaque_canvas() {
        frame.render_widget(Block::default().style(theme.canvas()), area);
    }

    let total_tok = app.session_usage.total.total_input()
        + app.session_usage.total.output
        + if app.is_busy {
            app.turn_usage.total.total_input() + app.turn_usage.total.output
        } else {
            0
        };
    let show_usage_line = total_tok > 0 || app.is_busy;
    let header_h: u16 = if show_usage_line { 3 } else { 2 };

    let chip_bar_h: u16 = if !app.composer.chips.is_empty() { 1 } else { 0 };
    let swarm_bar_h: u16 = u16::from(app.active_swarm.as_ref().is_some_and(|s| s.active));
    let status_bar_h: u16 = u16::from(
        app.is_busy
            || app.btw_in_flight
            || app.queued_steer.is_some()
            || app.status_toast.is_some(),
    );
    let hitl_h: u16 = docked_hitl_height(app, area.height);
    let composer_inner_w = area.width.saturating_sub(4).max(1) as usize;
    let composer_inner_h =
        if app.composer.is_empty() && app.hitl_input_mode == HitlInputMode::Shortcuts {
            1
        } else {
            let (vis_lines, _, _) = wrap_composer_lines(
                &app.composer.lines,
                app.composer.cursor_row,
                app.composer.cursor_col,
                composer_inner_w,
            );
            (vis_lines.len() as u16).clamp(1, 6)
        };
    let composer_h = composer_inner_h + 2; // top & bottom border

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h), // Header
            Constraint::Min(3),           // Transcript
            Constraint::Length(hitl_h + swarm_bar_h + status_bar_h + chip_bar_h), // Docked zone
            Constraint::Length(composer_h), // Always-live composer
            Constraint::Length(1),        // Keybind footer
        ])
        .split(area);

    render_header(frame, chunks[0], app, theme, show_usage_line, total_tok);
    render_transcript(frame, chunks[1], app, theme);
    render_docked_zone(
        frame,
        chunks[2],
        app,
        theme,
        hitl_h,
        swarm_bar_h,
        status_bar_h,
        chip_bar_h,
    );
    render_composer(frame, chunks[3], app, theme);
    render_footer(frame, chunks[4], app, theme);

    // Floating autocomplete popup anchored directly above the composer/docked zone.
    if app.pending_hitl.is_none()
        && app.resume_overlay.is_none()
        && app.ext_overlay.is_none()
        && let Some(ref popup) = app.popup
        && !popup.items.is_empty()
    {
        render_autocomplete_popup(frame, chunks[2], chunks[3], popup, theme);
    }

    // Centered `/resume` overlay picker.
    if let Some(ref picker) = app.resume_overlay {
        render_resume_overlay(frame, area, picker, theme);
    }

    // Centered `/ext` extension browser overlay (hidden while a docked HITL card is active).
    if app.pending_hitl.is_none()
        && let Some(ref ext_state) = app.ext_overlay
    {
        render_ext_overlay(frame, area, ext_state, theme);
    }
}

fn render_header(
    frame: &mut Frame,
    area: Rect,
    app: &TuiApp,
    theme: &Theme,
    show_usage_line: bool,
    total_tok: u64,
) {
    let branch_part = app
        .git_branch
        .as_deref()
        .map(|b| format!(" ({b})"))
        .unwrap_or_default();
    let mut right_badges = Vec::new();
    if app.plan_mode {
        right_badges.push("PLAN:ON");
    }
    if !app.mouse_capture {
        right_badges.push("[mouse: select]");
    }
    let right_text = right_badges.join("  ");
    let right_w = display_width(&right_text);

    let prefix_lead = " ◆ ";
    let brand_word = "athena";
    let fixed_left_w = display_width(prefix_lead) + display_width(brand_word);
    let total_w = area.width as usize;
    let right_reserve = if right_w > 0 { right_w + 1 } else { 0 };
    let mid_budget = total_w.saturating_sub(fixed_left_w + right_reserve + 2);
    let mid_raw = format!(
        "  {}{}  {}",
        app.workspace_name, branch_part, app.coder_label
    );
    let mid_text = if mid_budget >= 4 {
        truncate_display_width(&mid_raw, mid_budget)
    } else {
        String::new()
    };
    let used_w = fixed_left_w + display_width(&mid_text) + right_w;
    let gap_w = if right_w > 0 {
        total_w.saturating_sub(used_w + 1).max(1)
    } else {
        0
    };

    let mut line1_spans = vec![
        Span::styled(prefix_lead, theme.accent_bold()),
        Span::styled(brand_word, theme.strong_bold()),
        Span::styled(mid_text, theme.muted()),
    ];
    if right_w > 0 {
        line1_spans.push(Span::raw(" ".repeat(gap_w)));
        line1_spans.push(Span::styled(
            right_text,
            theme.warning().add_modifier(Modifier::BOLD),
        ));
    }
    let mut header_lines = vec![Line::from(line1_spans)];

    if show_usage_line {
        let cache_pct = if app.is_busy && app.turn_usage.total.total_input() > 0 {
            app.turn_usage.cache_hit_pct()
        } else {
            app.session_usage.cache_hit_pct()
        };
        let cost = app.session_usage.total.cost_usd
            + if app.is_busy {
                app.turn_usage.total.cost_usd
            } else {
                0.0
            };
        let base_cost = app.session_usage.baseline_cost_usd
            + if app.is_busy {
                app.turn_usage.baseline_cost_usd
            } else {
                0.0
            };
        let cost_text = if cost <= 0.0 {
            if base_cost > 0.0 {
                format!(
                    "free (~${base_cost:.2} saved vs {})",
                    crate::renderer::short_model_name(&app.baseline_model)
                )
            } else {
                "free".to_string()
            }
        } else {
            format!("${cost:.3}")
        };
        header_lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(
                format!(
                    "{} tok ({cache_pct:.0}% cached) · ",
                    format_tokens(total_tok)
                ),
                theme.muted(),
            ),
            Span::styled(cost_text, theme.success()),
        ]));
    }

    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(theme.border());
    let para = Paragraph::new(header_lines).block(block);
    frame.render_widget(para, area);
}

fn render_welcome(frame: &mut Frame, area: Rect, app: &TuiApp, theme: &Theme) {
    let ws_val = match app.git_branch.as_deref() {
        Some(b) if !b.is_empty() => format!("{} · {b}", app.workspace_name),
        _ => app.workspace_name.clone(),
    };
    let model_val = format!("{} · {}", app.coder_label, app.tools_summary);
    let shortcuts_val = "@ context · / commands · /resume · Ctrl+O details";

    let mut lines: Vec<Line<'static>> = Vec::new();
    let is_narrow = area.width < 60;
    let block_w = if is_narrow {
        area.width.saturating_sub(4).max(16) as usize
    } else {
        area.width.saturating_sub(6).clamp(48, 68) as usize
    };

    if is_narrow {
        let head = format!("◆  athena  v{}", app.version);
        let head_disp = truncate_display_width(&head, block_w);
        if let Some(rest) = head_disp.strip_prefix("◆  athena") {
            lines.push(Line::from(vec![
                Span::styled("◆  ", theme.accent_bold()),
                Span::styled("athena", theme.strong_bold()),
                Span::styled(rest.to_string(), theme.subtle()),
            ]));
        } else {
            lines.push(Line::from(Span::styled(head_disp, theme.accent_bold())));
        }
        lines.push(Line::from(Span::styled(
            truncate_display_width("   odyssey coding harness", block_w),
            theme.muted(),
        )));
        lines.push(Line::default());
        for (k, v) in [
            ("ws", ws_val.as_str()),
            ("model", model_val.as_str()),
            ("keys", shortcuts_val),
        ] {
            let val_max = block_w.saturating_sub(8);
            lines.push(Line::from(vec![
                Span::styled(format!("{k:<7}"), theme.subtle()),
                Span::styled(truncate_display_width(v, val_max), theme.muted()),
            ]));
        }
    } else {
        let left_label = "◆  athena";
        let right_ver = format!("v{}", app.version);
        let pad = block_w
            .saturating_sub(display_width(left_label) + display_width(&right_ver))
            .max(2);
        lines.push(Line::from(vec![
            Span::styled("◆  ", theme.accent_bold()),
            Span::styled("athena", theme.strong_bold()),
            Span::raw(" ".repeat(pad)),
            Span::styled(right_ver, theme.subtle()),
        ]));
        lines.push(Line::from(Span::styled(
            "   odyssey coding harness",
            theme.muted(),
        )));
        lines.push(Line::default());
        let val_max = block_w.saturating_sub(12);
        for (k, v, st) in [
            ("workspace", ws_val.as_str(), theme.text()),
            ("model", model_val.as_str(), theme.text()),
            ("shortcuts", shortcuts_val, theme.muted()),
        ] {
            lines.push(Line::from(vec![
                Span::styled(format!("{k:<12}"), theme.subtle()),
                Span::styled(truncate_display_width(v, val_max), st),
            ]));
        }
    }

    if let Some(ref alert) = app.missing_api_key_hint {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            truncate_display_width(&format!("▲  {alert}"), block_w),
            theme.warning(),
        )));
    }

    let content_h = lines.len() as u16;
    let top_pad = area.height.saturating_sub(content_h) / 3;
    let x_pad = area.width.saturating_sub(block_w as u16) / 2;
    let rect = Rect::new(
        area.x.saturating_add(x_pad),
        area.y.saturating_add(top_pad),
        (block_w as u16).min(area.width.saturating_sub(x_pad)),
        content_h.min(area.height.saturating_sub(top_pad)),
    );
    frame.render_widget(Paragraph::new(lines), rect);
}

fn render_transcript(frame: &mut Frame, area: Rect, app: &mut TuiApp, theme: &Theme) {
    if app.transcript.is_empty() {
        app.last_transcript_height = area.height as usize;
        app.last_content_lines = 0;
        app.scroll_from_bottom = 0;
        render_welcome(frame, area, app, theme);
        return;
    }

    let max_w = area.width.saturating_sub(2) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for entry in &app.transcript {
        render_entry(
            entry,
            theme,
            max_w,
            app.expanded_details,
            app.show_thinking,
            &mut lines,
        );
    }

    let total_lines = lines.len();
    let visible_h = area.height as usize;
    app.last_transcript_height = visible_h;
    app.last_content_lines = total_lines;
    let max_scroll = total_lines.saturating_sub(visible_h);
    if app.auto_follow {
        app.scroll_from_bottom = 0;
    } else {
        app.scroll_from_bottom = app.scroll_from_bottom.min(max_scroll);
    }
    let scroll_y = max_scroll.saturating_sub(app.scroll_from_bottom) as u16;

    let para = Paragraph::new(lines).scroll((scroll_y, 0));
    frame.render_widget(para, area);

    // Subtle `[ ↓ Jump to latest ]` pill when scrolled up.
    if app.scroll_from_bottom > 0 && area.height >= 2 && area.width >= 26 {
        let label = " ↓ Jump to latest · End ";
        let pill_w = label.chars().count() as u16;
        let x = area.x + area.width.saturating_sub(pill_w + 2);
        let y = area.y + area.height.saturating_sub(1);
        let pill_rect = Rect::new(x, y, pill_w, 1);
        let pill = Paragraph::new(Span::styled(label, theme.pill()));
        frame.render_widget(pill, pill_rect);
    }
}

fn wrap_text_to_width(text: &str, max_width: usize) -> Vec<String> {
    let width = max_width.max(8);
    let mut wrapped = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let mut rest = raw_line;
        while !rest.is_empty() {
            let char_count = rest.chars().count();
            if char_count <= width {
                wrapped.push(rest.to_string());
                break;
            }
            let chars: Vec<char> = rest.chars().collect();
            let break_at = chars[..width]
                .iter()
                .rposition(|c| c.is_whitespace())
                .filter(|&pos| pos > 0)
                .unwrap_or(width);
            let head: String = chars[..break_at].iter().collect();
            wrapped.push(head.trim_end().to_string());

            let mut next_idx = break_at;
            while next_idx < chars.len() && chars[next_idx].is_whitespace() {
                next_idx += 1;
            }
            let byte_off = rest
                .char_indices()
                .nth(next_idx)
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            rest = &rest[byte_off..];
        }
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }
    wrapped
}

fn display_width(s: &str) -> usize {
    use unicode_width::UnicodeWidthChar;
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

fn truncate_display_width(s: &str, max_cols: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if max_cols == 0 {
        return String::new();
    }
    if display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let target = max_cols - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > target {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn shorten_display_paths(s: &str) -> String {
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return s.replace(&home, "~");
    }
    s.to_string()
}

fn push_user_tinted_line(
    out: &mut Vec<Line<'static>>,
    max_w: usize,
    theme: &Theme,
    content_spans: Vec<Span<'static>>,
) {
    let used: usize = content_spans
        .iter()
        .map(|s| s.content.chars().count())
        .sum();
    let target_w = max_w.max(20);
    let pad = target_w.saturating_sub(used);
    let mut spans = content_spans;
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), theme.user_surface()));
    }
    out.push(Line::from(spans));
}

fn render_entry(
    entry: &TranscriptEntry,
    theme: &Theme,
    max_w: usize,
    expanded: bool,
    show_thinking: bool,
    out: &mut Vec<Line<'static>>,
) {
    match entry {
        TranscriptEntry::User { text, chips } => {
            // Unmistakable section anchor: blank line above, tinted surface, bold cyan left bar.
            out.push(Line::default());
            push_user_tinted_line(
                out,
                max_w,
                theme,
                vec![
                    Span::styled("  ┃ ", theme.user_bar()),
                    Span::styled("you", theme.user_label()),
                ],
            );
            let content_w = max_w.saturating_sub(5).max(12);
            for l in wrap_text_to_width(text, content_w) {
                push_user_tinted_line(
                    out,
                    max_w,
                    theme,
                    vec![
                        Span::styled("  ┃ ", theme.user_bar()),
                        Span::styled(l, theme.user_surface().add_modifier(Modifier::BOLD)),
                    ],
                );
            }
            if !chips.is_empty() {
                let chip_line: String = chips
                    .iter()
                    .map(|(label, _)| {
                        if label.starts_with('@') {
                            label.clone()
                        } else {
                            format!("@{label}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("  ");
                for l in wrap_text_to_width(&chip_line, content_w) {
                    push_user_tinted_line(
                        out,
                        max_w,
                        theme,
                        vec![
                            Span::styled("  ┃ ", theme.user_bar()),
                            Span::styled(l, theme.user_muted()),
                        ],
                    );
                }
            }
            out.push(Line::default());
        }
        TranscriptEntry::NodeBanner { label } => {
            out.push(Line::from(vec![
                Span::styled("  ◆ ", theme.accent_bold()),
                Span::styled(label.clone(), theme.strong_bold()),
            ]));
        }
        TranscriptEntry::Thinking { text } => {
            if show_thinking || expanded {
                for l in text.lines() {
                    out.push(Line::from(vec![
                        Span::styled("    💭 ", theme.muted()),
                        Span::styled(l.to_string(), theme.muted().add_modifier(Modifier::ITALIC)),
                    ]));
                }
            }
        }
        TranscriptEntry::Assistant { text } => {
            let rendered = render_markdown_lines(text, theme, max_w.saturating_sub(4));
            for line in rendered {
                let mut spans = vec![Span::raw("    ")];
                spans.extend(line.spans);
                out.push(Line::from(spans));
            }
        }
        TranscriptEntry::ToolBatch { parallel, tools } => {
            // Whisper-quiet, unboxed, collapsed by default.
            let all_same_name = tools.len() > 1
                && tools.iter().all(|t| t.name == tools[0].name)
                && tools.iter().all(|t| t.ok.unwrap_or(true));
            if *parallel && all_same_name && !expanded {
                let name = &tools[0].name;
                let total_ms: u64 = tools.iter().filter_map(|t| t.duration_ms).sum();
                let args_joined: Vec<String> = tools
                    .iter()
                    .map(|t| t.args_preview.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let preview = if args_joined.is_empty() {
                    String::new()
                } else {
                    format!(" {}", args_joined.join(", "))
                };
                out.push(Line::from(vec![
                    Span::styled("    · ", theme.muted()),
                    Span::styled(format!("{name}{preview}"), theme.muted()),
                    Span::styled(
                        format!(" ({} parallel · {total_ms}ms)", tools.len()),
                        theme.muted(),
                    ),
                ]));
                return;
            }

            for t in tools {
                let dur = t
                    .duration_ms
                    .map(|d| {
                        if d >= 1_000 {
                            format!(" ({:.1}s)", d as f64 / 1000.0)
                        } else {
                            format!(" ({d}ms)")
                        }
                    })
                    .unwrap_or_default();
                let raw_args = shorten_display_paths(t.args_preview.trim());
                let avail_cols = max_w.max(24);
                match t.ok {
                    Some(true) => {
                        let suffix = format!("  ✓{dur}");
                        let prefix_fixed = format!("    · {}", t.name);
                        let fixed_w = display_width(&prefix_fixed) + display_width(&suffix);
                        let args_budget = avail_cols.saturating_sub(fixed_w + 1);
                        let args = if raw_args.is_empty() || args_budget < 4 {
                            String::new()
                        } else {
                            format!(" {}", truncate_display_width(&raw_args, args_budget))
                        };
                        out.push(Line::from(vec![
                            Span::styled("    · ", theme.muted()),
                            Span::styled(format!("{}{args}", t.name), theme.muted()),
                            Span::styled(suffix, theme.muted()),
                        ]));
                    }
                    Some(false) => {
                        // Reserve fixed width for right-hand hint so trailing parens never clip!
                        let right_hint = if avail_cols >= 96 {
                            "  (Ctrl+O for details)"
                        } else {
                            "  (Ctrl+O)"
                        };
                        let right_w = display_width(right_hint);
                        let base_prefix = format!("    · {}", t.name);
                        let err_mark = "  ✗ ";
                        let rem_for_args_and_err = avail_cols.saturating_sub(
                            display_width(&base_prefix) + display_width(err_mark) + right_w,
                        );
                        let max_args_w = (rem_for_args_and_err / 3).min(28);
                        let args = if raw_args.is_empty() || max_args_w < 6 {
                            String::new()
                        } else {
                            format!(" {}", truncate_display_width(&raw_args, max_args_w))
                        };
                        let err_budget = rem_for_args_and_err
                            .saturating_sub(display_width(&args))
                            .max(4);
                        let first = t.summary.lines().next().unwrap_or("failed").trim();
                        let short_err =
                            truncate_display_width(&shorten_display_paths(first), err_budget);
                        out.push(Line::from(vec![
                            Span::styled("    · ", theme.muted()),
                            Span::styled(format!("{}{args}", t.name), theme.muted()),
                            Span::styled(
                                format!("{err_mark}{short_err}{right_hint}"),
                                theme.error(),
                            ),
                        ]));
                    }
                    None => {
                        let suffix = "  …";
                        let prefix_fixed = format!("    · {}", t.name);
                        let args_budget = avail_cols.saturating_sub(
                            display_width(&prefix_fixed) + display_width(suffix) + 1,
                        );
                        let args = if raw_args.is_empty() || args_budget < 4 {
                            String::new()
                        } else {
                            format!(" {}", truncate_display_width(&raw_args, args_budget))
                        };
                        out.push(Line::from(vec![
                            Span::styled("    · ", theme.muted()),
                            Span::styled(format!("{}{args}", t.name), theme.muted()),
                            Span::styled(suffix, theme.warning()),
                        ]));
                    }
                }
                if expanded {
                    if !t.summary.trim().is_empty() {
                        for sline in t.summary.lines().take(12) {
                            out.push(Line::from(vec![
                                Span::styled("      │ ", theme.border()),
                                Span::styled(sline.to_string(), theme.muted()),
                            ]));
                        }
                    }
                    if t.truncated_chars > 0 {
                        out.push(Line::from(Span::styled(
                            format!("      │ [clipped {} chars]", t.truncated_chars),
                            theme.warning(),
                        )));
                    }
                }
            }
        }
        TranscriptEntry::Diff {
            path,
            unified_diff,
            added,
            removed,
        } => {
            // Minimal unboxed diff: inline slim gutter for small edits (<= 12 changed lines),
            // single collapsed line for large diffs/files unless Ctrl+O is expanded.
            let total_changed = added + removed;
            let verb = if *removed == 0 && total_changed > 12 {
                "write_file"
            } else {
                "edit_file"
            };
            if total_changed > 12 && !expanded {
                let stats = if *removed == 0 {
                    format!("+{added} lines")
                } else {
                    format!("+{added} -{removed} lines")
                };
                out.push(Line::from(vec![
                    Span::styled("    · ", theme.muted()),
                    Span::styled(format!("{verb} {path}  "), theme.muted()),
                    Span::styled(stats, theme.success()),
                    Span::styled("  (Ctrl+O to expand)", theme.muted()),
                ]));
                return;
            }

            let mut header_spans = vec![
                Span::styled("    · ", theme.muted()),
                Span::styled(format!("{verb} {path}  "), theme.muted()),
                Span::styled(format!("+{added}"), theme.success()),
            ];
            if *removed > 0 || *added == 0 {
                header_spans.push(Span::raw(" "));
                header_spans.push(Span::styled(format!("-{removed}"), theme.error()));
            }
            out.push(Line::from(header_spans));

            let limit = if expanded { 80 } else { 16 };
            let mut shown = 0usize;
            for dl in unified_diff.lines() {
                if !expanded
                    && (dl.starts_with("---") || dl.starts_with("+++") || dl.starts_with("@@"))
                {
                    continue;
                }
                if shown >= limit {
                    out.push(Line::from(Span::styled(
                        "      │ … (Ctrl+O to expand full diff)",
                        theme.muted(),
                    )));
                    break;
                }
                let style = if dl.starts_with('+') && !dl.starts_with("+++") {
                    theme.success()
                } else if dl.starts_with('-') && !dl.starts_with("---") {
                    theme.error()
                } else {
                    theme.muted()
                };
                out.push(Line::from(vec![
                    Span::styled("      │ ", theme.border()),
                    Span::styled(dl.to_string(), style),
                ]));
                shown += 1;
            }
        }
        TranscriptEntry::Verifier {
            command,
            passed,
            already_verified,
            minified_output,
        } => {
            // Passing verifiers are rolled into the single quiet end-of-turn footer.
            if *passed && !expanded {
                return;
            }
            let (mark, st) = if *passed {
                ("✓", theme.success())
            } else {
                ("✗", theme.error())
            };
            let note = if *already_verified {
                " (already verified)"
            } else {
                ""
            };
            out.push(Line::from(vec![
                Span::styled(format!("    {mark} verify  "), st),
                Span::styled(command.clone(), theme.muted()),
                Span::styled(note, theme.muted()),
            ]));
            if !*passed && !minified_output.trim().is_empty() {
                for l in minified_output.lines().take(10) {
                    out.push(Line::from(Span::styled(
                        format!("      │ {l}"),
                        theme.error(),
                    )));
                }
            }
        }
        TranscriptEntry::Timing { line } => {
            if expanded {
                out.push(Line::from(Span::styled(
                    format!("    {line}"),
                    theme.muted(),
                )));
            }
        }
        TranscriptEntry::BtwCard { question, answer } => {
            // Slim left-bar ephemeral note, zero outer box.
            out.push(Line::default());
            out.push(Line::from(vec![
                Span::styled("  ┃ ", theme.accent_bold()),
                Span::styled("btw  ", theme.accent_bold()),
                Span::styled(question.clone(), theme.text()),
            ]));
            for ml in render_markdown_lines(answer, theme, max_w.saturating_sub(4)) {
                let mut spans = vec![Span::styled("  │ ", theme.border_focus())];
                spans.extend(ml.spans);
                out.push(Line::from(spans));
            }
            out.push(Line::from(vec![
                Span::styled("  │ ", theme.border_focus()),
                Span::styled(
                    "(ephemeral · not in context)",
                    theme.muted().add_modifier(Modifier::ITALIC),
                ),
            ]));
        }
        TranscriptEntry::Notice { text, level } => {
            let st = match level {
                NoticeLevel::Info => theme.muted(),
                NoticeLevel::Warn | NoticeLevel::Steer => theme.warning(),
                NoticeLevel::Error => theme.error(),
            };
            out.push(Line::from(Span::styled(format!("  {text}"), st)));
        }
        TranscriptEntry::TurnHud {
            route: _,
            verifiers,
            turn_secs,
            turn_tokens,
            session_tokens: _,
            cache_pct,
            cost_usd,
            baseline_cost_usd,
            baseline_label,
        } => {
            let cost_str = if *cost_usd <= 0.0 {
                if *baseline_cost_usd > 0.0 {
                    format!("free (~${baseline_cost_usd:.2} saved vs {baseline_label})")
                } else {
                    "free".to_string()
                }
            } else {
                format!("${cost_usd:.3}")
            };
            let mut spans = vec![Span::raw("    ")];
            if !verifiers.is_empty() {
                let all_ok = verifiers.iter().all(|(_, ok)| *ok);
                let (mark, st) = if all_ok {
                    ("✓", theme.success())
                } else {
                    ("✗", theme.error())
                };
                let names: Vec<String> = verifiers.iter().map(|(n, _)| n.clone()).collect();
                spans.push(Span::styled(format!("{mark} verify  "), st));
                spans.push(Span::styled(names.join(" · "), theme.muted()));
                spans.push(Span::styled("   ·   ", theme.muted()));
            }
            spans.push(Span::styled(
                format!(
                    "{} tok ({cache_pct:.0}% cached) · {turn_secs:.1}s · ",
                    format_tokens(*turn_tokens)
                ),
                theme.muted(),
            ));
            spans.push(Span::styled(cost_str, theme.muted()));
            out.push(Line::default());
            out.push(Line::from(spans));
        }
    }
}

fn docked_hitl_height(app: &TuiApp, term_h: u16) -> u16 {
    let Some(ref pending) = app.pending_hitl else {
        return 0;
    };
    let max_h = (term_h / 2).max(5);
    let desired = match pending {
        PendingHitlRequest::Permission { req, .. } => {
            if req.detail.is_some() {
                6
            } else {
                5
            }
        }
        PendingHitlRequest::SkillInstall { card, .. } => (6 + card.findings.len().min(3)) as u16,
        PendingHitlRequest::ExtensionInstall { card, .. } => {
            (7 + card.findings.len().min(3)) as u16
        }
        PendingHitlRequest::AskUser { req, .. } => {
            (4 + req.options.len() + usize::from(req.allow_freeform)).min(10) as u16
        }
        PendingHitlRequest::ReviewPlan { plan_md, .. } => {
            (4 + plan_md.lines().count().min(8)) as u16
        }
        PendingHitlRequest::ContinueBudget { .. } => 4,
    };
    desired.min(max_h)
}

#[allow(clippy::too_many_arguments)]
fn render_docked_zone(
    frame: &mut Frame,
    area: Rect,
    app: &TuiApp,
    theme: &Theme,
    hitl_h: u16,
    swarm_h: u16,
    status_h: u16,
    chip_h: u16,
) {
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(hitl_h),
            Constraint::Length(swarm_h),
            Constraint::Length(status_h),
            Constraint::Length(chip_h),
        ])
        .split(area);

    if let Some(ref pending) = app.pending_hitl
        && hitl_h > 0
    {
        render_hitl_card(frame, parts[0], pending, app, theme);
    }

    if swarm_h > 0
        && let Some(ref swarm) = app.active_swarm
    {
        let spin = SPINNER[app.spinner_frame % SPINNER.len()];
        let mut spans = vec![Span::styled(
            format!(" ⚡ swarm [{}]  ", swarm.workers.len()),
            theme.warning().add_modifier(Modifier::BOLD),
        )];
        for (i, w) in swarm.workers.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" · ", theme.muted()));
            }
            let detail = match w.status {
                athena_types::SwarmWorkerStatus::Running => {
                    format!(
                        "{}({} {spin} step {}/{})",
                        w.worker_id, w.label, w.step, w.max_steps
                    )
                }
                athena_types::SwarmWorkerStatus::Succeeded => {
                    format!(
                        "{}({} ✓ {:.1}s)",
                        w.worker_id,
                        w.label,
                        w.elapsed_ms as f64 / 1000.0
                    )
                }
                athena_types::SwarmWorkerStatus::Failed => {
                    format!(
                        "{}({} ✗ {:.1}s)",
                        w.worker_id,
                        w.label,
                        w.elapsed_ms as f64 / 1000.0
                    )
                }
                athena_types::SwarmWorkerStatus::Cancelled => {
                    format!("{}({} ⊘)", w.worker_id, w.label)
                }
            };
            let st = match w.status {
                athena_types::SwarmWorkerStatus::Succeeded => theme.success(),
                athena_types::SwarmWorkerStatus::Failed => theme.error(),
                athena_types::SwarmWorkerStatus::Cancelled => theme.muted(),
                athena_types::SwarmWorkerStatus::Running => theme.text(),
            };
            spans.push(Span::styled(detail, st));
        }
        spans.push(Span::styled(
            format!("  |${:.3}", swarm.total_cost_usd()),
            theme.accent_bold(),
        ));
        frame.render_widget(Paragraph::new(Line::from(spans)), parts[1]);
    }

    if status_h > 0 {
        let line = if let Some(ref steer) = app.queued_steer {
            Line::from(vec![
                Span::styled(" ↳ queued for next step: ", theme.warning()),
                Span::styled(format!("\"{steer}\""), theme.text()),
                Span::styled("  (Esc clear · /steer! interrupt now)", theme.muted()),
            ])
        } else if app.is_busy || app.btw_in_flight {
            let icon = SPINNER[app.spinner_frame % SPINNER.len()];
            let elapsed = app.spinner_started.elapsed().as_secs_f64();
            let lbl = if app.is_busy {
                format!("{} {} {elapsed:.1}s", app.spinner_label, app.spinner_phase)
            } else {
                format!("btw running… {elapsed:.1}s")
            };
            Line::from(vec![
                Span::styled(format!(" {icon} "), theme.accent_bold()),
                Span::styled(lbl, theme.muted()),
            ])
        } else if let Some((ref msg, lvl)) = app.status_toast {
            let st = match lvl {
                NoticeLevel::Error => theme.error(),
                NoticeLevel::Warn | NoticeLevel::Steer => theme.warning(),
                NoticeLevel::Info => theme.success(),
            };
            Line::from(Span::styled(format!(" {msg}"), st))
        } else {
            Line::default()
        };
        frame.render_widget(Paragraph::new(line), parts[2]);
    }

    if chip_h > 0 && !app.composer.chips.is_empty() {
        let mut spans = vec![Span::styled(
            format!(
                " attached (~{}t): ",
                format_tokens(app.composer.total_attached_tokens())
            ),
            theme.muted(),
        )];
        for chip in &app.composer.chips {
            spans.push(Span::styled(
                format!(" {} ~{}t ", chip.label, format_tokens(chip.est_tokens)),
                theme.pill(),
            ));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled("(Alt+Bksp remove)", theme.muted()));
        frame.render_widget(Paragraph::new(Line::from(spans)), parts[3]);
    }
}

fn render_hitl_card(
    frame: &mut Frame,
    area: Rect,
    pending: &PendingHitlRequest,
    app: &TuiApp,
    theme: &Theme,
) {
    let (title, border_style, body): (&str, Style, Vec<Line<'static>>) = match pending {
        PendingHitlRequest::Permission { req, .. } => {
            let is_t2 = matches!(req.tier, athena_types::RiskTier::Tier2);
            let badge = if is_t2 { " TIER 2 " } else { " TIER 1 " };
            let st = if is_t2 {
                theme.error()
            } else {
                theme.warning()
            };
            let mut lines = vec![Line::from(vec![
                Span::styled(badge, st.add_modifier(Modifier::BOLD | Modifier::REVERSED)),
                Span::raw(" "),
                Span::styled(req.tool_name.clone(), theme.accent_bold()),
                Span::raw("  "),
                Span::styled(req.action_summary.clone(), theme.text()),
            ])];
            if let Some(ref d) = req.detail {
                lines.push(Line::from(Span::styled(d.clone(), theme.muted())));
            }
            let shortcuts = match app.hitl_input_mode {
                HitlInputMode::ExplainReason => {
                    "Type denial reason in composer below and press Enter (Esc cancels)".to_string()
                }
                _ if req.session_pattern.is_some() => {
                    "[y] Allow once   [a] Allow session   [n] Deny   [e] Explain".to_string()
                }
                _ => "[y] Allow once   [n] Deny   [e] Explain".to_string(),
            };
            lines.push(Line::from(Span::styled(shortcuts, theme.warning())));
            (" Permission Required ", st, lines)
        }
        PendingHitlRequest::SkillInstall { card, .. } => {
            let mut lines = vec![Line::from(vec![
                Span::styled(format!("{} ", card.name), theme.accent_bold()),
                Span::styled(
                    format!(
                        "({} @ {})",
                        card.source_repo,
                        &card.commit_sha[..card.commit_sha.len().min(8)]
                    ),
                    theme.muted(),
                ),
            ])];
            for f in card.findings.iter().take(3) {
                lines.push(Line::from(Span::styled(
                    format!("! [{}] {}", f.rule, f.detail),
                    theme.error(),
                )));
            }
            lines.push(Line::from(Span::styled(
                "[y] Install pinned skill   [n] Deny   [e] Explain",
                theme.warning(),
            )));
            (" Skill Trust Card ", theme.error(), lines)
        }
        PendingHitlRequest::ExtensionInstall { card, .. } => {
            let sha = card
                .commit_sha
                .as_deref()
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("local");
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(
                        format!("{} v{} ", card.name, card.version),
                        theme.accent_bold(),
                    ),
                    Span::styled(
                        format!("({} · {} @ {sha})", card.format.as_str(), card.source),
                        theme.muted(),
                    ),
                ]),
                Line::from(Span::styled(
                    format!(
                        "risk: {} | ~{}t | {}",
                        card.risk_level.as_str().to_uppercase(),
                        card.est_context_tokens,
                        if card.components_summary.is_empty() {
                            "none".to_string()
                        } else {
                            card.components_summary.join(", ")
                        }
                    ),
                    theme.muted(),
                )),
            ];
            if !card.permissions.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!(
                        "perms: fs={:?} net={:?} env={:?}",
                        card.permissions.filesystem, card.permissions.network, card.permissions.env
                    ),
                    theme.warning(),
                )));
            }
            for f in card.findings.iter().take(3) {
                lines.push(Line::from(Span::styled(
                    format!("! [{}] {}", f.rule, f.detail),
                    theme.error(),
                )));
            }
            lines.push(Line::from(Span::styled(
                "[y] Install extension   [n] Deny   [e] Explain",
                theme.warning(),
            )));
            (" Extension Trust Card ", theme.error(), lines)
        }
        PendingHitlRequest::AskUser { req, .. } => {
            let mut lines = vec![Line::from(Span::styled(
                req.question.clone(),
                theme.text().add_modifier(Modifier::BOLD),
            ))];
            for (i, opt) in req.options.iter().enumerate() {
                let mark = if i == app.hitl_selected_option {
                    "❯"
                } else {
                    " "
                };
                let st = if i == app.hitl_selected_option {
                    theme.accent_bold()
                } else {
                    theme.text()
                };
                lines.push(Line::from(Span::styled(
                    format!("{mark} [{}] {opt}", i + 1),
                    st,
                )));
            }
            if req.allow_freeform {
                lines.push(Line::from(Span::styled(
                    if app.hitl_input_mode == HitlInputMode::FreeformAnswer {
                        "Type custom answer in composer below and press Enter"
                    } else {
                        "↑/↓ select · Enter confirm · [0] Type custom answer"
                    },
                    theme.muted(),
                )));
            }
            (" Question from Athena ", theme.brand_bold(), lines)
        }
        PendingHitlRequest::ReviewPlan {
            plan_md, plan_path, ..
        } => {
            let mut lines = Vec::new();
            let rendered =
                render_markdown_lines(plan_md, theme, area.width.saturating_sub(4) as usize);
            let max_preview = area.height.saturating_sub(3) as usize;
            for ml in rendered
                .into_iter()
                .skip(app.hitl_plan_scroll)
                .take(max_preview)
            {
                lines.push(ml);
            }
            let prompt = if app.hitl_input_mode == HitlInputMode::ReviseFeedback {
                "Type revision feedback in composer below and press Enter".to_string()
            } else {
                format!("[a] Approve   [e] Edit $EDITOR   [r] Revise   [c] Cancel   ({plan_path})")
            };
            lines.push(Line::from(Span::styled(prompt, theme.warning())));
            (" Plan Review ", theme.accent_bold(), lines)
        }
        PendingHitlRequest::ContinueBudget {
            kind,
            current,
            limit,
            ..
        } => {
            let msg = match kind {
                BudgetKind::StepLimit => {
                    format!("Step limit reached ({current}/{limit}). Continue for +15 more steps?")
                }
                BudgetKind::CostLimit => {
                    format!("Cost limit reached ({current}/{limit}). Continue with +50% budget?")
                }
            };
            let lines = vec![
                Line::from(Span::styled(msg, theme.text())),
                Line::from(Span::styled(
                    "[y] Continue   [n] Stop & summarize",
                    theme.warning(),
                )),
            ];
            (" Budget Limit Reached ", theme.warning(), lines)
        }
    };

    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(border_style)
        .style(theme.surface_bg())
        .title(Span::styled(
            title,
            border_style.add_modifier(Modifier::BOLD),
        ));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(body).block(block).wrap(Wrap { trim: false }),
        area,
    );
}

fn wrap_composer_lines(
    lines: &[String],
    cursor_row: usize,
    cursor_col: usize,
    width: usize,
) -> (Vec<String>, usize, usize) {
    let w = width.max(1);
    let mut vis_lines = Vec::new();
    let mut vis_cursor_row = 0usize;
    let mut vis_cursor_col = 0usize;

    for (row_idx, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            if row_idx == cursor_row {
                vis_cursor_row = vis_lines.len();
                vis_cursor_col = 0;
            }
            vis_lines.push(String::new());
            continue;
        }

        let start_vis_row = vis_lines.len();
        let mut offset = 0usize;
        while offset < chars.len() {
            let end = (offset + w).min(chars.len());
            let chunk: String = chars[offset..end].iter().collect();
            vis_lines.push(chunk);
            offset = end;
        }

        if row_idx == cursor_row {
            let clamped_col = cursor_col.min(chars.len());
            if clamped_col == chars.len() && chars.len() % w == 0 && chars.len() >= w {
                vis_lines.push(String::new());
                vis_cursor_row = vis_lines.len() - 1;
                vis_cursor_col = 0;
            } else {
                vis_cursor_row = start_vis_row + (clamped_col / w);
                vis_cursor_col = clamped_col % w;
            }
        }
    }

    if vis_lines.is_empty() {
        vis_lines.push(String::new());
    }
    (vis_lines, vis_cursor_row, vis_cursor_col)
}

fn render_composer(frame: &mut Frame, area: Rect, app: &TuiApp, theme: &Theme) {
    let border_style =
        if app.pending_hitl.is_some() && app.hitl_input_mode != HitlInputMode::Shortcuts {
            theme.warning()
        } else if app.is_busy {
            theme.brand_bold()
        } else {
            theme.border_focus()
        };
    let title = match app.hitl_input_mode {
        HitlInputMode::ExplainReason => " reason (Enter to send) ",
        HitlInputMode::ReviseFeedback => " plan feedback (Enter to send) ",
        HitlInputMode::FreeformAnswer => " custom answer (Enter to send) ",
        HitlInputMode::Shortcuts if app.is_busy => " athena · live (type to steer, /btw to ask) ",
        HitlInputMode::Shortcuts => " athena ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .title(Span::styled(title, border_style));

    let mut inner = block.inner(area);
    let pad_left = 1u16.min(inner.width);
    let pad_right = 1u16.min(inner.width.saturating_sub(pad_left));
    inner.x = inner.x.saturating_add(pad_left);
    inner.width = inner.width.saturating_sub(pad_left + pad_right);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let max_vis = inner.height as usize;
    let is_placeholder = app.composer.is_empty() && app.hitl_input_mode == HitlInputMode::Shortcuts;
    let (lines, vis_cursor_row, vis_cursor_col) = if is_placeholder {
        let placeholder = if app.is_busy {
            "Type guidance to steer mid-run, /steer! to interrupt, or /btw <question>…"
        } else {
            "Type a message, @ to mention files/folders/symbols, or / for commands…"
        };
        (
            vec![Line::from(Span::styled(placeholder, theme.subtle()))],
            0usize,
            0usize,
        )
    } else {
        let (vis_lines, vrow, vcol) = wrap_composer_lines(
            &app.composer.lines,
            app.composer.cursor_row,
            app.composer.cursor_col,
            inner.width as usize,
        );
        let total_lines = vis_lines.len();
        let scroll_top = vrow
            .saturating_sub(max_vis.saturating_sub(1))
            .min(total_lines.saturating_sub(max_vis));
        let rendered: Vec<Line<'static>> = vis_lines
            .into_iter()
            .skip(scroll_top)
            .take(max_vis)
            .map(|l| Line::from(Span::styled(l, theme.text())))
            .collect();
        (rendered, vrow.saturating_sub(scroll_top), vcol)
    };
    frame.render_widget(Paragraph::new(lines), inner);

    // Position terminal cursor strictly inside the composer inner rect.
    if app.resume_overlay.is_none()
        && (app.pending_hitl.is_none() || app.hitl_input_mode != HitlInputMode::Shortcuts)
    {
        let cy = inner
            .y
            .saturating_add(vis_cursor_row as u16)
            .min(inner.bottom().saturating_sub(1));
        let cx = inner
            .x
            .saturating_add(vis_cursor_col as u16)
            .min(inner.right().saturating_sub(1));
        frame.set_cursor_position((cx, cy));
    }
}

fn render_footer(frame: &mut Frame, area: Rect, app: &TuiApp, theme: &Theme) {
    let mouse_hint = if app.mouse_capture {
        "Shift+Drag select · Alt+M mouse"
    } else {
        "Drag to select · Alt+M scroll"
    };
    let text = if app.expanded_details {
        format!(" Enter send · @ context · / cmd · Ctrl+O hide · {mouse_hint} · Ctrl+C cancel")
    } else {
        format!(" Enter send · @ context · / cmd · Ctrl+O details · {mouse_hint} · Ctrl+C")
    };
    frame.render_widget(Paragraph::new(Span::styled(text, theme.subtle())), area);
}

fn render_autocomplete_popup(
    frame: &mut Frame,
    docked_area: Rect,
    composer_area: Rect,
    popup: &crate::tui::popup::PopupState,
    theme: &Theme,
) {
    let (start, slice) = popup.visible_window(8);
    let h = (slice.len() as u16) + 2;
    let anchor_bottom = if docked_area.height > 0 {
        docked_area.y
    } else {
        composer_area.y
    };
    let y = anchor_bottom.saturating_sub(h);
    let w = composer_area.width.clamp(40, 92);
    let rect = Rect::new(composer_area.x, y, w, h);

    let title = match &popup.mode {
        crate::tui::popup::PopupMode::SlashCommand => " Commands ",
        crate::tui::popup::PopupMode::SlashArg { command } => {
            if command == "/resume" {
                " Resume Session "
            } else {
                " Model Role "
            }
        }
        crate::tui::popup::PopupMode::Mention { .. } => {
            if popup.items.len() > 8 {
                " Context Mentions (↑/↓ scroll · Tab/Enter attach) "
            } else {
                " Context Mentions "
            }
        }
    };

    let mut lines = Vec::with_capacity(slice.len());
    for (vis_i, item) in slice.iter().enumerate() {
        let is_sel = start + vis_i == popup.selected;
        let bg_style = if is_sel {
            theme.selected_bg()
        } else {
            Style::default().bg(theme.overlay_bg)
        };
        let p_style = if is_sel {
            theme.accent_bold().bg(theme.bg_selected)
        } else {
            theme.accent_soft().bg(theme.overlay_bg)
        };
        let s_style = theme.muted().bg(if is_sel {
            theme.bg_selected
        } else {
            theme.overlay_bg
        });
        let cursor = if is_sel { "❯ " } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(cursor, p_style),
            Span::styled(format!("{} ", item.icon), bg_style),
            Span::styled(format!("{:<26}", item.primary), p_style),
            Span::styled(format!(" {}", item.secondary), s_style),
        ]));
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(Style::default().bg(theme.overlay_bg))
        .title(Span::styled(title, theme.accent_bold()));
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

fn render_resume_overlay(
    frame: &mut Frame,
    area: Rect,
    picker: &crate::resume::ResumePickerState,
    theme: &Theme,
) {
    let w = area.width.saturating_sub(8).clamp(40, 108);
    let h = area.height.saturating_sub(6).clamp(8, 16);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);

    let title = if picker.filter.is_empty() {
        " Resume Session (↑/↓ · type to filter · Enter select · Esc cancel) ".to_string()
    } else {
        format!(" Resume Session · filter: {} ", picker.filter)
    };
    let now = Utc::now();
    let indices = picker.filtered_indices();
    let max_rows = h.saturating_sub(2) as usize;
    let mut lines = Vec::new();
    if indices.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matching sessions)",
            theme.muted(),
        )));
    } else {
        let half = max_rows / 2;
        let start = picker
            .selected
            .saturating_sub(half)
            .min(indices.len().saturating_sub(max_rows));
        let end = (start + max_rows).min(indices.len());
        for (vis_i, &idx) in indices[start..end].iter().enumerate() {
            let is_sel = start + vis_i == picker.selected;
            let row = format_picker_row(
                &picker.items[idx],
                is_sel,
                now,
                false,
                w.saturating_sub(4) as usize,
            );
            let st = if is_sel {
                theme.accent_bold().bg(theme.bg_selected)
            } else {
                theme.text()
            };
            lines.push(Line::from(Span::styled(row, st)));
        }
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(Style::default().bg(theme.overlay_bg))
        .title(Span::styled(title, theme.strong_bold()));
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

fn render_ext_overlay(
    frame: &mut Frame,
    area: Rect,
    state: &crate::tui::ext_overlay::ExtBrowserState,
    theme: &Theme,
) {
    let w = area.width.saturating_sub(6).clamp(44, 112);
    let h = area.height.saturating_sub(6).clamp(10, 20);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);

    let title = if state.filter.is_empty() {
        " Extensions (↑/↓ · Enter toggle/install · type to filter · Esc close) ".to_string()
    } else {
        format!(" Extensions · filter: {} ", state.filter)
    };
    let indices = state.filtered_indices();
    let max_list_rows = h.saturating_sub(6) as usize;
    let mut lines = Vec::new();
    if indices.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matching extensions)",
            theme.muted(),
        )));
    } else {
        let half = max_list_rows / 2;
        let start = state
            .selected
            .saturating_sub(half)
            .min(indices.len().saturating_sub(max_list_rows));
        let end = (start + max_list_rows).min(indices.len());
        for (vis_i, &idx) in indices[start..end].iter().enumerate() {
            let item = &state.items[idx];
            let is_sel = start + vis_i == state.selected;
            let cursor = if is_sel { "❯" } else { " " };
            let badge = match &item.kind {
                crate::tui::ext_overlay::ExtBrowserEntryKind::Installed {
                    enabled, linked, ..
                } => {
                    let on = if *enabled { "on" } else { "off" };
                    if *linked {
                        format!("[{on}·link]")
                    } else {
                        format!("[{on}]")
                    }
                }
                crate::tui::ext_overlay::ExtBrowserEntryKind::Catalog { .. } => {
                    "[catalog]".to_string()
                }
            };
            let row = format!(
                "{cursor} {:<22} {:<10} ~{:<4}t {}",
                item.id, badge, item.est_context_tokens, item.description
            );
            let st = if is_sel {
                theme.accent_bold().bg(theme.bg_selected)
            } else {
                theme.text()
            };
            lines.push(Line::from(Span::styled(row, st)));
        }
    }

    lines.push(Line::from(Span::styled(
        "─".repeat(w.saturating_sub(2) as usize),
        theme.border(),
    )));
    if let Some(sel) = state.selected_item() {
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", sel.name), theme.accent_soft_bold()),
            Span::styled(
                format!(
                    "· {} · ~{} est. tokens",
                    if sel.components.is_empty() {
                        "none".to_string()
                    } else {
                        sel.components.join(", ")
                    },
                    sel.est_context_tokens
                ),
                theme.muted(),
            ),
        ]));
        if let Some(ref card) = sel.trust_card {
            let sha = card
                .commit_sha
                .as_deref()
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("local");
            lines.push(Line::from(Span::styled(
                format!(
                    " risk: {} | sha: {sha} | findings: {} | fs={:?} net={:?} env={:?}",
                    card.risk_level.as_str().to_uppercase(),
                    card.findings.len(),
                    card.permissions.filesystem,
                    card.permissions.network,
                    card.permissions.env
                ),
                if card.risk_level == athena_types::SkillRiskLevel::High {
                    theme.error()
                } else {
                    theme.muted()
                },
            )));
        } else {
            lines.push(Line::from(Span::styled(
                format!(" source: {} (Enter fetches & scans Trust Card)", sel.source),
                theme.muted(),
            )));
        }
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(Style::default().bg(theme.overlay_bg))
        .title(Span::styled(title, theme.brand_bold()));
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::composer::Composer;
    use crate::tui::popup::{IndexedItem, MentionKind, WorkspaceIndex};
    use athena_types::{ContextRef, PermissionRequest, RiskTier};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;
    use tokio::sync::oneshot;

    fn render_to_string(app: &mut TuiApp, width: u16, height: u16) -> String {
        render_to_string_with_theme(app, width, height, &Theme::odyssey())
    }

    fn render_to_string_with_theme(
        app: &mut TuiApp,
        width: u16,
        height: u16,
        theme: &Theme,
    ) -> String {
        let backend = TestBackend::new(width, height);
        let mut term = Terminal::new(backend).expect("term");
        term.draw(|f| draw(f, app, theme)).expect("draw");
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn make_app() -> TuiApp {
        TuiApp::new(
            "0.1.0".into(),
            "example".into(),
            Some("main".into()),
            "chat-1".into(),
            "qwen3.8-27b".into(),
            "sonnet".into(),
            false,
            false,
            Composer::new(),
        )
    }

    #[test]
    fn composer_stays_live_while_busy_with_spinner_and_queued_steer() {
        let mut app = make_app();
        app.start_turn("Add webhook retries", &[]);
        app.queued_steer = Some("also add X-Webhook-Event".into());
        app.composer.insert_paste("follow up note");

        let screen = render_to_string(&mut app, 100, 30);
        assert!(screen.contains("follow up note"), "got:\n{screen}");
        assert!(screen.contains("queued for next step"), "got:\n{screen}");
        assert!(screen.contains("X-Webhook-Event"), "got:\n{screen}");
        assert!(screen.contains("Add webhook retries"), "got:\n{screen}");
    }

    #[test]
    fn slash_and_mention_popups_render_above_composer() {
        let mut app = make_app();
        app.workspace_index = WorkspaceIndex {
            items: vec![
                IndexedItem {
                    kind: MentionKind::Special,
                    label: "@diff".into(),
                    insert_text: "@diff".into(),
                    detail: "Unstaged git diff".into(),
                    context_ref: ContextRef::GitDiff { staged: false },
                    est_tokens: 400,
                },
                IndexedItem {
                    kind: MentionKind::File,
                    label: "src/app.ts".into(),
                    insert_text: "@src/app.ts".into(),
                    detail: "~420t".into(),
                    context_ref: ContextRef::File {
                        path: PathBuf::from("src/app.ts"),
                        line_range: None,
                    },
                    est_tokens: 420,
                },
            ],
        };

        app.composer.set_text("/st");
        app.refresh_popup();
        let slash_screen = render_to_string(&mut app, 100, 28);
        assert!(slash_screen.contains("Commands"), "got:\n{slash_screen}");
        assert!(slash_screen.contains("/steer"), "got:\n{slash_screen}");

        app.composer.set_text("Check @src/ap");
        app.refresh_popup();
        let mention_screen = render_to_string(&mut app, 100, 28);
        assert!(
            mention_screen.contains("Context Mentions"),
            "got:\n{mention_screen}"
        );
        assert!(
            mention_screen.contains("src/app.ts"),
            "got:\n{mention_screen}"
        );
    }

    #[test]
    fn docked_hitl_card_and_markdown_diffs_render_at_narrow_and_wide_sizes() {
        let mut app = make_app();
        app.transcript.push(TranscriptEntry::Assistant {
            text: "# Summary\n\n```ts\nconst ok = true;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n"
                .into(),
        });
        app.transcript.push(TranscriptEntry::Diff {
            path: "src/app.ts".into(),
            unified_diff: "@@ -1 +1 @@\n-const a = 1;\n+const a = 2;\n".into(),
            added: 1,
            removed: 1,
        });
        let (tx, _rx) = oneshot::channel();
        app.pending_hitl = Some(PendingHitlRequest::Permission {
            req: PermissionRequest {
                tool_name: "bash".into(),
                tier: RiskTier::Tier2,
                action_summary: "rm -rf dist".into(),
                session_pattern: None,
                detail: Some("Deletes build folder".into()),
            },
            reply: tx,
        });

        let narrow = render_to_string(&mut app, 80, 24);
        assert!(narrow.contains("Permission Required"), "got:\n{narrow}");
        assert!(narrow.contains("TIER 2"), "got:\n{narrow}");

        let wide = render_to_string(&mut app, 160, 50);
        assert!(wide.contains("Summary"), "got:\n{wide}");
        assert!(wide.contains("ts"), "got:\n{wide}");
        assert!(wide.contains("│ const ok = true;"), "got:\n{wide}");
        assert!(wide.contains("· edit_file src/app.ts"), "got:\n{wide}");
        assert!(
            !wide.contains("╭─ ts"),
            "code block should be unboxed:\n{wide}"
        );
        assert!(!wide.contains("╭─ diff"), "diff should be unboxed:\n{wide}");
        assert!(wide.contains("Permission Required"), "got:\n{wide}");
    }

    #[test]
    fn minimal_transcript_hierarchy_and_ctrl_o_expand_render_cleanly() {
        use crate::tui::app::ToolItemState;

        let mut app = make_app();
        app.transcript.push(TranscriptEntry::User {
            text: "Add webhook notifications".into(),
            chips: vec![("@src/app.ts".into(), 420), ("@src/routes/".into(), 800)],
        });
        app.transcript.push(TranscriptEntry::NodeBanner {
            label: "athena".into(),
        });
        app.transcript.push(TranscriptEntry::Assistant {
            text: "I'll add HMAC signing and tests.".into(),
        });
        app.transcript.push(TranscriptEntry::ToolBatch {
            parallel: true,
            tools: vec![
                ToolItemState {
                    call_id: "c1".into(),
                    name: "read_file".into(),
                    args_preview: "src/types.ts".into(),
                    duration_ms: Some(1),
                    truncated_chars: 0,
                    ok: Some(true),
                    summary: "read 40 lines".into(),
                },
                ToolItemState {
                    call_id: "c2".into(),
                    name: "read_file".into(),
                    args_preview: "src/store.ts".into(),
                    duration_ms: Some(1),
                    truncated_chars: 0,
                    ok: Some(true),
                    summary: "read 80 lines".into(),
                },
            ],
        });
        // Small inline diff (<= 12 changed lines)
        app.transcript.push(TranscriptEntry::Diff {
            path: "src/types.ts".into(),
            unified_diff: "@@ -1 +1,2 @@\n+export interface Hook {}\n".into(),
            added: 2,
            removed: 0,
        });
        // Large diff (> 12 changed lines) -> collapsed by default
        app.transcript.push(TranscriptEntry::Diff {
            path: "tests/webhook.test.ts".into(),
            unified_diff: (0..20)
                .map(|i| format!("+line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
            added: 20,
            removed: 0,
        });
        app.transcript.push(TranscriptEntry::BtwCard {
            question: "why HMAC?".into(),
            answer: "Exact raw body verification.".into(),
        });
        app.transcript.push(TranscriptEntry::TurnHud {
            route: "coder ─► verify".into(),
            verifiers: vec![("tsc".into(), true), ("vitest".into(), true)],
            turn_secs: 11.4,
            turn_tokens: 14_200,
            session_tokens: 14_200,
            cache_pct: 79.0,
            cost_usd: 0.0,
            baseline_cost_usd: 0.0,
            baseline_label: "sonnet".into(),
        });

        let collapsed_80 = render_to_string(&mut app, 80, 24);
        assert!(collapsed_80.contains("┃ you"), "got:\n{collapsed_80}");
        let collapsed_140 = render_to_string(&mut app, 140, 40);
        assert!(collapsed_140.contains("┃ you"), "got:\n{collapsed_140}");
        assert!(
            collapsed_140.contains("Add webhook notifications"),
            "got:\n{collapsed_140}"
        );
        assert!(
            collapsed_140.contains("@src/app.ts  @src/routes/"),
            "got:\n{collapsed_140}"
        );
        assert!(collapsed_140.contains("◆ athena"), "got:\n{collapsed_140}");
        assert!(
            collapsed_140.contains("· read_file src/types.ts, src/store.ts (2 parallel · 2ms)"),
            "got:\n{collapsed_140}"
        );
        assert!(
            collapsed_140.contains("· edit_file src/types.ts  +2"),
            "got:\n{collapsed_140}"
        );
        assert!(
            collapsed_140.contains("│ +export interface Hook {}"),
            "got:\n{collapsed_140}"
        );
        assert!(
            collapsed_140
                .contains("· write_file tests/webhook.test.ts  +20 lines  (Ctrl+O to expand)"),
            "got:\n{collapsed_140}"
        );
        assert!(
            !collapsed_140.contains("┌─ ⚙"),
            "tool boxes must be removed:\n{collapsed_140}"
        );
        assert!(collapsed_140.contains("┃ btw"), "got:\n{collapsed_140}");
        assert!(
            collapsed_140.contains("ephemeral · not in context"),
            "got:\n{collapsed_140}"
        );
        assert!(
            collapsed_140.contains("✓ verify  tsc · vitest"),
            "got:\n{collapsed_140}"
        );

        // Ctrl+O expanded mode reveals full details & large diff lines.
        app.expanded_details = true;
        let expanded_140 = render_to_string(&mut app, 140, 45);
        assert!(
            expanded_140.contains("+line 0"),
            "expanded mode should show large diff:\n{expanded_140}"
        );
        assert!(
            expanded_140.contains("read 40 lines"),
            "expanded mode should show tool summary:\n{expanded_140}"
        );
    }

    #[test]
    fn long_user_message_and_chips_wrap_cleanly_at_narrow_width() {
        let mut app = make_app();
        let long_prompt = "Build a complete webhook delivery service with HMAC-SHA256 signing, exponential backoff retries, dead-letter queue persistence, and integration tests covering superlongunbrokenidentifierpath/src/services/webhooks/delivery_engine_v2.ts end to end.";
        app.transcript.push(TranscriptEntry::User {
            text: long_prompt.into(),
            chips: vec![
                ("@src/services/webhookService.ts".into(), 500),
                ("@src/routes/webhookRoutes.ts".into(), 420),
                ("@tests/integration/webhook.test.ts".into(), 900),
            ],
        });

        let screen = render_to_string(&mut app, 80, 24);
        let user_lines: Vec<&str> = screen.lines().filter(|l| l.starts_with("  ┃ ")).collect();
        // Header + wrapped prompt (multiple lines) + wrapped chips (multiple lines)
        assert!(
            user_lines.len() >= 6,
            "expected wrapped multi-line user block, got {} lines:\n{screen}",
            user_lines.len()
        );
        // Ensure content wasn't clipped off the right edge.
        let joined: String = user_lines
            .iter()
            .map(|l| l.trim_start_matches("  ┃ ").trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("HMAC-SHA256"), "got:\n{joined}");
        assert!(joined.contains("end to end."), "got:\n{joined}");
        assert!(
            joined.contains("@tests/integration/webhook.test.ts"),
            "got:\n{joined}"
        );
    }

    #[test]
    fn composer_long_paste_wraps_and_never_panics_at_exact_crash_size() {
        let mut app = make_app();
        let long_cmd = "x".repeat(400) + " --flag=end_marker";
        app.composer.insert_paste(&long_cmd);

        // Exact crash dimensions from live panic report: 154x19
        let screen_crash = render_to_string(&mut app, 154, 19);
        assert!(
            screen_crash.contains("end_marker"),
            "wrapped tail should remain visible:\n{screen_crash}"
        );
        // Narrow terminal
        let screen_narrow = render_to_string(&mut app, 40, 12);
        assert!(
            screen_narrow.contains("end_marker"),
            "narrow wrapped tail should remain visible:\n{screen_narrow}"
        );

        // Exact multiple of inner width (cursor wrap boundary)
        let exact_w = 150usize;
        let (vis, vrow, vcol) = wrap_composer_lines(&["a".repeat(exact_w)], 0, exact_w, exact_w);
        assert_eq!(vis.len(), 2);
        assert_eq!((vrow, vcol), (1, 0));

        // Multi-line paste exceeding 6 visible wrapped rows
        let mut app_multi = make_app();
        let multi = (0..10)
            .map(|i| format!("line-{i}: {}", "y".repeat(60)))
            .collect::<Vec<_>>()
            .join("\n");
        app_multi.composer.insert_paste(&multi);
        let screen_multi = render_to_string(&mut app_multi, 80, 20);
        assert!(
            screen_multi.contains("line-9:"),
            "latest pasted line should be scrolled into view:\n{screen_multi}"
        );
    }

    #[test]
    fn ext_overlay_and_extension_trust_card_render_cleanly() {
        use crate::tui::ext_overlay::{ExtBrowserEntryKind, ExtBrowserItem, ExtBrowserState};
        use athena_types::{
            ExtensionPermissions, ExtensionSourceFormat, ExtensionTrustCard, SkillRiskLevel,
        };

        let mut app = make_app();
        app.ext_overlay = Some(ExtBrowserState {
            items: vec![ExtBrowserItem {
                id: "stripe-toolkit".into(),
                name: "Stripe Toolkit".into(),
                description: "Webhook verification & CLI helpers".into(),
                source: "github:example/stripe-toolkit".into(),
                kind: ExtBrowserEntryKind::Installed {
                    enabled: true,
                    linked: false,
                },
                trust_card: Some(ExtensionTrustCard {
                    id: "stripe-toolkit".into(),
                    name: "Stripe Toolkit".into(),
                    version: "0.2.0".into(),
                    description: "Webhook helpers".into(),
                    source: "github:example/stripe-toolkit".into(),
                    format: ExtensionSourceFormat::AthenaExt,
                    commit_sha: Some("deadbeef1234".into()),
                    trusted: true,
                    permissions: ExtensionPermissions {
                        filesystem: vec!["read:workspace".into()],
                        network: vec!["api.stripe.com".into()],
                        env: vec!["STRIPE_WEBHOOK_SECRET".into()],
                    },
                    components_summary: vec!["1 skill(s)".into(), "1 tool(s)".into()],
                    est_context_tokens: 110,
                    risk_level: SkillRiskLevel::Medium,
                    findings: Vec::new(),
                }),
                est_context_tokens: 110,
                components: vec!["1 skill(s)".into(), "1 tool(s)".into()],
            }],
            filter: String::new(),
            selected: 0,
        });
        let overlay_screen = render_to_string(&mut app, 110, 30);
        assert!(
            overlay_screen.contains("Extensions"),
            "got:\n{overlay_screen}"
        );
        assert!(
            overlay_screen.contains("stripe-toolkit"),
            "got:\n{overlay_screen}"
        );
        assert!(
            overlay_screen.contains("~110 est. tokens"),
            "got:\n{overlay_screen}"
        );

        let (tx, _rx) = oneshot::channel();
        app.pending_hitl = Some(PendingHitlRequest::ExtensionInstall {
            card: ExtensionTrustCard {
                id: "demo-ext".into(),
                name: "Demo Ext".into(),
                version: "1.0.0".into(),
                description: "Demo".into(),
                source: "./demo".into(),
                format: ExtensionSourceFormat::AthenaExt,
                commit_sha: None,
                trusted: false,
                permissions: ExtensionPermissions::default(),
                components_summary: vec!["1 tool(s)".into()],
                est_context_tokens: 60,
                risk_level: SkillRiskLevel::Low,
                findings: Vec::new(),
            },
            reply: tx,
        });

        let card_screen = render_to_string(&mut app, 110, 30);
        assert!(
            card_screen.contains("Extension Trust Card"),
            "got:\n{card_screen}"
        );
        assert!(card_screen.contains("Demo Ext"), "got:\n{card_screen}");
    }

    #[test]
    fn swarm_activity_bar_renders_above_composer() {
        use crate::tui::app::{ActiveSwarmState, SwarmWorkerDisplay};
        use athena_types::SwarmWorkerStatus;

        let mut app = make_app();
        app.active_swarm = Some(ActiveSwarmState {
            topology: "map".into(),
            active: true,
            workers: vec![
                SwarmWorkerDisplay {
                    worker_id: "w1".into(),
                    label: "routes".into(),
                    status: SwarmWorkerStatus::Succeeded,
                    step: 5,
                    max_steps: 15,
                    tokens: 2000,
                    cost_usd: 0.015,
                    elapsed_ms: 6200,
                },
                SwarmWorkerDisplay {
                    worker_id: "w2".into(),
                    label: "queue".into(),
                    status: SwarmWorkerStatus::Running,
                    step: 4,
                    max_steps: 15,
                    tokens: 1800,
                    cost_usd: 0.012,
                    elapsed_ms: 4100,
                },
                SwarmWorkerDisplay {
                    worker_id: "w3".into(),
                    label: "tests".into(),
                    status: SwarmWorkerStatus::Succeeded,
                    step: 4,
                    max_steps: 15,
                    tokens: 1600,
                    cost_usd: 0.015,
                    elapsed_ms: 5800,
                },
            ],
        });

        let screen = render_to_string(&mut app, 110, 26);
        assert!(screen.contains("⚡"), "got:\n{screen}");
        assert!(screen.contains("swarm [3]"), "got:\n{screen}");
        assert!(screen.contains("w1(routes ✓ 6.2s)"), "got:\n{screen}");
        assert!(screen.contains("step 4/15"), "got:\n{screen}");
        assert!(screen.contains("w3(tests ✓ 5.8s)"), "got:\n{screen}");
        assert!(screen.contains("|$0.042"), "got:\n{screen}");
    }

    #[test]
    fn tool_failure_line_preserves_ctrl_o_suffix_and_mouse_badge_renders() {
        use crate::tui::app::ToolItemState;

        let mut app = make_app();
        app.mouse_capture = false;
        app.transcript.push(TranscriptEntry::ToolBatch {
            parallel: false,
            tools: vec![ToolItemState {
                call_id: "err1".into(),
                name: "search".into(),
                args_preview: "/home/madcoderme/Projects/athena/very/long/nested/directory/path"
                    .into(),
                duration_ms: Some(12),
                truncated_chars: 0,
                ok: Some(false),
                summary:
                    "tool execution failed: path escape blocked: /home/madcoderme/Projects/athena/outside"
                        .into(),
            }],
        });

        let screen = render_to_string(&mut app, 80, 24);
        assert!(
            screen.contains("[mouse: select]"),
            "expected [mouse: select] badge when mouse_capture is off:\n{screen}"
        );
        let err_line = screen
            .lines()
            .find(|l| l.contains("search") && l.contains('✗'))
            .unwrap_or_else(|| panic!("expected failed search line:\n{screen}"));
        assert!(
            err_line.trim_end().ends_with("(Ctrl+O)"),
            "expected right-hand (Ctrl+O) suffix intact at 80 cols, got: {err_line:?}"
        );
        assert!(
            err_line.contains('…'),
            "expected middle error truncation ellipsis, got: {err_line:?}"
        );
    }

    #[test]
    fn welcome_screen_is_minimal_unboxed_responsive_and_disappears_after_first_message() {
        let mut app = make_app();
        app.missing_api_key_hint = Some("Missing OPENROUTER_API_KEY — run /setup".into());

        for (w, h) in [(80, 24), (140, 40), (52, 20)] {
            let screen = render_to_string(&mut app, w, h);
            let lines: Vec<&str> = screen.lines().collect();
            // Transcript zone sits between header (lines 0..2) and composer (last 4 lines).
            let welcome_zone = lines[2..lines.len().saturating_sub(4)].join("\n");
            assert!(
                welcome_zone.contains("◆") && welcome_zone.contains("athena"),
                "missing welcome title at {w}x{h}:\n{welcome_zone}"
            );
            assert!(
                welcome_zone.contains("odyssey coding harness"),
                "missing tagline at {w}x{h}:\n{welcome_zone}"
            );
            assert!(
                welcome_zone.contains("OPENROUTER_API_KEY"),
                "missing conditional key alert at {w}x{h}:\n{welcome_zone}"
            );
            assert!(
                !welcome_zone.contains('╭') && !welcome_zone.contains('╰'),
                "welcome block must have zero box-drawing borders at {w}x{h}:\n{welcome_zone}"
            );
            // Fresh empty session top bar must omit unused token line ("0 tok").
            assert!(
                !lines[1].contains("0 tok"),
                "top bar should omit usage line when empty at {w}x{h}:\n{}",
                lines[..3].join("\n")
            );
        }

        // Welcome disappears automatically once transcript contains a message,
        // and header shows token line once session usage > 0.
        app.transcript.push(TranscriptEntry::User {
            text: "hello".into(),
            chips: Vec::new(),
        });
        app.session_usage.total.input = 4200;
        let active = render_to_string(&mut app, 100, 24);
        assert!(
            !active.contains("odyssey coding harness"),
            "welcome should disappear once transcript is non-empty:\n{active}"
        );
        assert!(
            active.contains("4.2k tok"),
            "top bar should show usage line once tokens > 0:\n{active}"
        );
    }

    #[test]
    fn odyssey_light_paints_warm_cream_canvas_background() {
        let mut app = make_app();
        let theme = Theme::odyssey_light();
        let backend = TestBackend::new(80, 24);
        let mut term = Terminal::new(backend).expect("term");
        term.draw(|f| draw(f, &mut app, &theme)).expect("draw");
        let cell = &term.backend().buffer()[(40, 12)];
        assert_eq!(cell.bg, ratatui::style::Color::Rgb(246, 242, 233));
        // Also verify `render_to_string_with_theme` works cleanly with odyssey-light.
        let s = render_to_string_with_theme(&mut app, 80, 24, &theme);
        assert!(s.contains("odyssey coding harness"));
    }
}
