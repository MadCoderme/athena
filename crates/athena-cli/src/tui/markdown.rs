use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::theme::Theme;

/// Renders Markdown into width-wrapped, syntax-tinted `ratatui::text::Line<'static>` values.
pub fn render_markdown_lines(input: &str, theme: &Theme, max_width: usize) -> Vec<Line<'static>> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(input, options);
    let width = max_width.max(24);
    let mut b = MdBuilder::new(theme, width);
    for event in parser {
        b.handle_event(event);
    }
    b.finish()
}

struct ListFrame {
    next_index: Option<u64>,
}

#[derive(Default)]
struct TableBuf {
    alignments: Vec<Alignment>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell: String,
    active_cell: bool,
}

struct MdBuilder<'a> {
    theme: &'a Theme,
    width: usize,
    lines: Vec<Line<'static>>,
    cur_spans: Vec<Span<'static>>,
    cur_col: usize,
    heading: Option<HeadingLevel>,
    heading_buf: String,
    in_code: bool,
    code_lang: String,
    code_buf: String,
    list_stack: Vec<ListFrame>,
    in_item: bool,
    pending_prefix: Option<Vec<Span<'static>>>,
    item_has_content: bool,
    blockquote_depth: usize,
    strong: bool,
    emphasis: bool,
    strike: bool,
    link_url: Option<String>,
    table: Option<TableBuf>,
    need_blank: bool,
}

impl<'a> MdBuilder<'a> {
    fn new(theme: &'a Theme, width: usize) -> Self {
        Self {
            theme,
            width,
            lines: Vec::new(),
            cur_spans: Vec::new(),
            cur_col: 0,
            heading: None,
            heading_buf: String::new(),
            in_code: false,
            code_lang: String::new(),
            code_buf: String::new(),
            list_stack: Vec::new(),
            in_item: false,
            pending_prefix: None,
            item_has_content: false,
            blockquote_depth: 0,
            strong: false,
            emphasis: false,
            strike: false,
            link_url: None,
            table: None,
            need_blank: false,
        }
    }

    fn current_style(&self) -> Style {
        let mut s = if self.blockquote_depth > 0 {
            self.theme.muted().add_modifier(Modifier::ITALIC)
        } else {
            self.theme.text()
        };
        if self.strong {
            s = s.add_modifier(Modifier::BOLD);
        }
        if self.emphasis {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if self.strike {
            s = s.add_modifier(Modifier::CROSSED_OUT);
        }
        if self.link_url.is_some() {
            s = s.fg(self.theme.accent).add_modifier(Modifier::UNDERLINED);
        }
        s
    }

    fn push_blank_if_needed(&mut self) {
        if self.need_blank
            && !self.lines.is_empty()
            && let Some(last) = self.lines.last()
            && !last.spans.is_empty()
        {
            self.lines.push(Line::default());
        }
        self.need_blank = false;
    }

    fn flush_line(&mut self) {
        if !self.cur_spans.is_empty() {
            self.lines
                .push(Line::from(std::mem::take(&mut self.cur_spans)));
            self.cur_col = 0;
        }
    }

    fn ensure_prefix(&mut self) {
        if self.cur_spans.is_empty() {
            for _ in 0..self.blockquote_depth {
                self.cur_spans
                    .push(Span::styled("  ▎ ", self.theme.muted()));
                self.cur_col += 4;
            }
            if let Some(prefix) = self.pending_prefix.take() {
                for sp in prefix {
                    self.cur_col += sp.content.chars().count();
                    self.cur_spans.push(sp);
                }
            }
        }
    }

    fn push_wrapped_span(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        for (idx, chunk) in text.split('\n').enumerate() {
            if idx > 0 {
                self.flush_line();
            }
            if chunk.is_empty() {
                continue;
            }
            // Simple word-preserving wrap for long paragraphs.
            let mut rest = chunk;
            while !rest.is_empty() {
                self.ensure_prefix();
                let avail = self.width.saturating_sub(self.cur_col).max(8);
                let rest_len = rest.chars().count();
                if rest_len <= avail {
                    self.cur_spans.push(Span::styled(rest.to_string(), style));
                    self.cur_col += rest_len;
                    break;
                }
                let chars: Vec<char> = rest.chars().collect();
                let mut break_at = avail;
                if let Some(sp) = chars[..avail].iter().rposition(|c| c.is_whitespace())
                    && sp > 0
                {
                    break_at = sp;
                }
                let head: String = chars[..break_at].iter().collect();
                self.cur_spans.push(Span::styled(head, style));
                self.flush_line();
                let next_start = if chars.get(break_at).is_some_and(|c| c.is_whitespace()) {
                    break_at + 1
                } else {
                    break_at
                };
                let byte_off = rest
                    .char_indices()
                    .nth(next_start)
                    .map(|(i, _)| i)
                    .unwrap_or(rest.len());
                rest = &rest[byte_off..];
            }
        }
        if self.in_item {
            self.item_has_content = true;
        }
    }

    fn handle_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) => {
                if let Some(ref mut t) = self.table
                    && t.active_cell
                {
                    t.current_cell.push_str(&text);
                } else if self.heading.is_some() {
                    self.heading_buf.push_str(&text);
                } else if self.in_code {
                    self.code_buf.push_str(&text);
                } else {
                    let style = self.current_style();
                    self.push_wrapped_span(&text, style);
                }
            }
            Event::Code(code) => {
                if let Some(ref mut t) = self.table
                    && t.active_cell
                {
                    t.current_cell.push_str(&code);
                } else if self.heading.is_some() {
                    self.heading_buf.push_str(&code);
                } else {
                    let pill = format!(" {code} ");
                    self.push_wrapped_span(&pill, self.theme.pill());
                }
            }
            Event::SoftBreak => {
                if let Some(ref mut t) = self.table
                    && t.active_cell
                {
                    t.current_cell.push(' ');
                } else if self.heading.is_some() {
                    self.heading_buf.push(' ');
                } else if self.in_code {
                    self.code_buf.push('\n');
                } else {
                    self.flush_line();
                }
            }
            Event::HardBreak => {
                if self.in_code {
                    self.code_buf.push('\n');
                } else {
                    self.flush_line();
                }
            }
            Event::Rule => {
                self.flush_line();
                self.push_blank_if_needed();
                let len = self.width.saturating_sub(4).clamp(12, 60);
                self.lines.push(Line::from(Span::styled(
                    format!("  {}", "─".repeat(len)),
                    self.theme.border(),
                )));
                self.need_blank = true;
            }
            Event::TaskListMarker(checked) => {
                let indent = "  ".repeat(self.list_stack.len().saturating_sub(1));
                let marker = if checked {
                    Span::styled("☑ ", self.theme.success())
                } else {
                    Span::styled("☐ ", self.theme.muted())
                };
                self.pending_prefix = Some(vec![Span::raw(indent), marker]);
            }
            Event::Html(s)
            | Event::InlineHtml(s)
            | Event::InlineMath(s)
            | Event::DisplayMath(s) => {
                let style = self.current_style();
                self.push_wrapped_span(&s, style);
            }
            Event::FootnoteReference(l) => {
                self.push_wrapped_span(&format!("[{l}]"), self.theme.muted());
            }
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush_line();
                self.push_blank_if_needed();
                self.heading = Some(level);
                self.heading_buf.clear();
            }
            Tag::Paragraph => {
                if !self.in_item {
                    self.flush_line();
                    self.push_blank_if_needed();
                } else if self.item_has_content {
                    self.flush_line();
                    let indent = "  ".repeat(self.list_stack.len());
                    self.cur_spans.push(Span::raw(indent));
                    self.cur_col += self.list_stack.len() * 2;
                }
            }
            Tag::BlockQuote(_) => {
                self.flush_line();
                self.push_blank_if_needed();
                self.blockquote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush_line();
                self.push_blank_if_needed();
                self.in_code = true;
                self.code_buf.clear();
                self.code_lang = match kind {
                    CodeBlockKind::Fenced(lang) => {
                        lang.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
            }
            Tag::List(start) => {
                self.flush_line();
                if self.list_stack.is_empty() {
                    self.push_blank_if_needed();
                }
                self.list_stack.push(ListFrame { next_index: start });
            }
            Tag::Item => {
                self.flush_line();
                self.in_item = true;
                self.item_has_content = false;
                let depth = self.list_stack.len().saturating_sub(1);
                let indent = "  ".repeat(depth);
                let marker = if let Some(frame) = self.list_stack.last_mut() {
                    if let Some(i) = frame.next_index {
                        frame.next_index = Some(i + 1);
                        format!("{i}. ")
                    } else if depth == 0 {
                        "• ".to_string()
                    } else {
                        "◦ ".to_string()
                    }
                } else {
                    "• ".to_string()
                };
                self.pending_prefix = Some(vec![
                    Span::raw(indent),
                    Span::styled(marker, self.theme.accent_bold()),
                ]);
            }
            Tag::Strong => self.strong = true,
            Tag::Emphasis => self.emphasis = true,
            Tag::Strikethrough => self.strike = true,
            Tag::Link { dest_url, .. } => self.link_url = Some(dest_url.to_string()),
            Tag::Table(alignments) => {
                self.flush_line();
                self.push_blank_if_needed();
                self.table = Some(TableBuf {
                    alignments,
                    ..Default::default()
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(ref mut t) = self.table {
                    t.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(ref mut t) = self.table {
                    t.active_cell = true;
                    t.current_cell.clear();
                }
            }
            _ => {}
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(_) => {
                let level = self.heading.take().unwrap_or(HeadingLevel::H1);
                let title = std::mem::take(&mut self.heading_buf);
                let trimmed = title.trim().to_string();
                match level {
                    HeadingLevel::H1 => {
                        self.lines.push(Line::from(Span::styled(
                            trimmed.clone(),
                            self.theme.brand_bold(),
                        )));
                        let ul_len = trimmed.chars().count().clamp(4, self.width.min(60));
                        self.lines.push(Line::from(Span::styled(
                            "━".repeat(ul_len),
                            Style::default().fg(self.theme.brand),
                        )));
                    }
                    HeadingLevel::H2 => {
                        self.lines
                            .push(Line::from(Span::styled(trimmed, self.theme.accent_bold())));
                    }
                    _ => {
                        self.lines.push(Line::from(Span::styled(
                            trimmed,
                            self.theme.text().add_modifier(Modifier::BOLD),
                        )));
                    }
                }
                self.need_blank = true;
            }
            TagEnd::Paragraph => {
                self.flush_line();
                if !self.in_item {
                    self.need_blank = true;
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush_line();
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                self.need_blank = true;
            }
            TagEnd::CodeBlock => {
                self.in_code = false;
                let lang = std::mem::take(&mut self.code_lang);
                let body = std::mem::take(&mut self.code_buf);
                let box_w = self.width.saturating_sub(4).clamp(20, 76);
                let top = if lang.is_empty() {
                    format!("  ╭{}╮", "─".repeat(box_w))
                } else {
                    let lbl = format!("─ {lang} ");
                    let fill = box_w.saturating_sub(lbl.chars().count());
                    format!("  ╭{lbl}{}╮", "─".repeat(fill))
                };
                self.lines
                    .push(Line::from(Span::styled(top, self.theme.border())));
                let trimmed_body = body.strip_suffix('\n').unwrap_or(&body);
                for code_line in trimmed_body.split('\n') {
                    let mut spans = vec![Span::styled("  │ ", self.theme.border())];
                    spans.extend(highlight_spans(code_line, &lang, self.theme));
                    self.lines.push(Line::from(spans));
                }
                let bot = format!("  ╰{}╯", "─".repeat(box_w));
                self.lines
                    .push(Line::from(Span::styled(bot, self.theme.border())));
                self.need_blank = true;
            }
            TagEnd::List(_) => {
                self.flush_line();
                self.list_stack.pop();
                if self.list_stack.is_empty() {
                    self.need_blank = true;
                }
            }
            TagEnd::Item => {
                self.flush_line();
                self.pending_prefix = None;
                self.in_item = false;
                self.item_has_content = false;
            }
            TagEnd::Strong => self.strong = false,
            TagEnd::Emphasis => self.emphasis = false,
            TagEnd::Strikethrough => self.strike = false,
            TagEnd::Link => {
                if let Some(url) = self.link_url.take()
                    && !url.is_empty()
                {
                    self.push_wrapped_span(&format!(" ({url})"), self.theme.muted());
                }
            }
            TagEnd::TableCell => {
                if let Some(ref mut t) = self.table {
                    let cell = std::mem::take(&mut t.current_cell);
                    t.current_row.push(cell.trim().to_string());
                    t.active_cell = false;
                }
            }
            TagEnd::TableHead => {
                if let Some(ref mut t) = self.table {
                    t.headers = std::mem::take(&mut t.current_row);
                }
            }
            TagEnd::TableRow => {
                if let Some(ref mut t) = self.table {
                    let row = std::mem::take(&mut t.current_row);
                    if !row.is_empty() {
                        t.rows.push(row);
                    }
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.lines.extend(render_table_lines(&t, self.theme));
                    self.need_blank = true;
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        if self.in_code {
            self.end_tag(TagEnd::CodeBlock);
        }
        if let Some(t) = self.table.take() {
            self.lines.extend(render_table_lines(&t, self.theme));
        }
        self.flush_line();
        self.lines
    }
}

fn highlight_spans(line: &str, lang: &str, theme: &Theme) -> Vec<Span<'static>> {
    if line.is_empty() {
        return Vec::new();
    }
    let lower_lang = lang.to_ascii_lowercase();
    let hash_comments = matches!(
        lower_lang.as_str(),
        "py" | "python" | "sh" | "bash" | "zsh" | "toml" | "yaml" | "yml"
    );
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") || (hash_comments && trimmed.starts_with('#')) {
        return vec![Span::styled(
            line.to_string(),
            Style::default()
                .fg(theme.comment)
                .add_modifier(Modifier::ITALIC),
        )];
    }

    const KEYWORDS: &[&str] = &[
        "fn",
        "let",
        "mut",
        "pub",
        "struct",
        "enum",
        "impl",
        "trait",
        "match",
        "if",
        "else",
        "for",
        "while",
        "loop",
        "return",
        "async",
        "await",
        "use",
        "mod",
        "const",
        "type",
        "where",
        "function",
        "export",
        "import",
        "from",
        "class",
        "interface",
        "def",
        "None",
        "Some",
        "Ok",
        "Err",
        "true",
        "false",
        "null",
        "undefined",
    ];

    let chars: Vec<char> = line.chars().collect();
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut i = 0usize;
    let flush_plain = |buf: &mut String, out: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            out.push(Span::styled(std::mem::take(buf), theme.text()));
        }
    };

    while i < chars.len() {
        let ch = chars[i];
        if (ch == '/' && chars.get(i + 1) == Some(&'/')) || (hash_comments && ch == '#') {
            flush_plain(&mut plain, &mut spans);
            let rest: String = chars[i..].iter().collect();
            spans.push(Span::styled(
                rest,
                Style::default()
                    .fg(theme.comment)
                    .add_modifier(Modifier::ITALIC),
            ));
            break;
        }
        if ch == '"' || ch == '\'' {
            flush_plain(&mut plain, &mut spans);
            let quote = ch;
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(Span::styled(s, Style::default().fg(theme.str_lit)));
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if KEYWORDS.contains(&word.as_str()) {
                flush_plain(&mut plain, &mut spans);
                spans.push(Span::styled(word, Style::default().fg(theme.kw)));
            } else {
                plain.push_str(&word);
            }
            continue;
        }
        if ch.is_ascii_digit() {
            flush_plain(&mut plain, &mut spans);
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            spans.push(Span::styled(num, Style::default().fg(theme.num_lit)));
            continue;
        }
        plain.push(ch);
        i += 1;
    }
    flush_plain(&mut plain, &mut spans);
    spans
}

fn render_table_lines(table: &TableBuf, theme: &Theme) -> Vec<Line<'static>> {
    let cols = table
        .headers
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return Vec::new();
    }
    let mut widths = vec![1usize; cols];
    for (i, h) in table.headers.iter().enumerate() {
        widths[i] = widths[i].max(h.chars().count());
    }
    for row in &table.rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    let border = |l: &str, m: &str, r: &str| -> Line<'static> {
        let segs: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        Line::from(Span::styled(
            format!("  {l}{}{r}", segs.join(m)),
            theme.border(),
        ))
    };

    let row_line = |cells: &[String], header: bool| -> Line<'static> {
        let mut spans = vec![Span::raw("  "), Span::styled("│", theme.border())];
        for (i, w) in widths.iter().enumerate() {
            let txt = cells.get(i).map(String::as_str).unwrap_or("");
            let pad = w.saturating_sub(txt.chars().count());
            let padded = match table.alignments.get(i).copied().unwrap_or(Alignment::None) {
                Alignment::Right => format!("{}{txt}", " ".repeat(pad)),
                Alignment::Center => {
                    let left = pad / 2;
                    let right = pad - left;
                    format!("{}{txt}{}", " ".repeat(left), " ".repeat(right))
                }
                _ => format!("{txt}{}", " ".repeat(pad)),
            };
            let cell_style = if header {
                theme.accent_bold()
            } else {
                theme.text()
            };
            spans.push(Span::styled(format!(" {padded} "), cell_style));
            spans.push(Span::styled("│", theme.border()));
        }
        Line::from(spans)
    };

    let mut out = Vec::new();
    out.push(border("┌", "┬", "┐"));
    if !table.headers.is_empty() {
        out.push(row_line(&table.headers, true));
        out.push(border("├", "┼", "┤"));
    }
    for row in &table.rows {
        out.push(row_line(row, false));
    }
    out.push(border("└", "┴", "┘"));
    out
}
