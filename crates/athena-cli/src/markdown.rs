use std::io::Write;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Renders full Markdown text cleanly for terminal output.
/// When `ansi == false`, emits clean unstyled text with zero `\x1b[` escape codes
/// while still stripping raw Markdown clutter (`###`, backticks, fences, etc.).
pub fn render_markdown(input: &str, ansi: bool) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(input, options);
    let mut state = MdRenderState::new(ansi);
    for event in parser {
        state.handle_event(event);
    }
    state.finish()
}

struct ListFrame {
    next_index: Option<u64>,
}

#[derive(Default)]
struct TableState {
    in_head: bool,
    alignments: Vec<Alignment>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell: String,
    active_cell: bool,
}

struct MdRenderState {
    ansi: bool,
    out: String,
    heading_level: Option<HeadingLevel>,
    in_code_block: bool,
    code_lang: String,
    code_buf: String,
    list_stack: Vec<ListFrame>,
    in_item: bool,
    pending_item_prefix: Option<String>,
    item_has_content: bool,
    blockquote_depth: usize,
    pending_blockquote_prefix: bool,
    strong: bool,
    emphasis: bool,
    strikethrough: bool,
    link_url: Option<String>,
    table: Option<TableState>,
    heading_buf: String,
    need_blank_line: bool,
}

impl MdRenderState {
    fn new(ansi: bool) -> Self {
        Self {
            ansi,
            out: String::new(),
            heading_level: None,
            in_code_block: false,
            code_lang: String::new(),
            code_buf: String::new(),
            list_stack: Vec::new(),
            in_item: false,
            pending_item_prefix: None,
            item_has_content: false,
            blockquote_depth: 0,
            pending_blockquote_prefix: false,
            strong: false,
            emphasis: false,
            strikethrough: false,
            link_url: None,
            table: None,
            heading_buf: String::new(),
            need_blank_line: false,
        }
    }

    fn style(&self, code: &str, text: &str) -> String {
        if self.ansi {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn ensure_block_gap(&mut self) {
        if self.need_blank_line && !self.out.is_empty() && !self.out.ends_with("\n\n") {
            if !self.out.ends_with('\n') {
                self.out.push('\n');
            }
            if self.blockquote_depth > 0 {
                self.push_blockquote_prefix();
                self.out.push('\n');
            } else {
                self.out.push('\n');
            }
        }
        self.need_blank_line = false;
    }

    fn push_blockquote_prefix(&mut self) {
        for _ in 0..self.blockquote_depth {
            if self.ansi {
                self.out.push_str("  \x1b[2;3m▎ \x1b[0m");
            } else {
                self.out.push_str("  | ");
            }
        }
    }

    fn flush_line_prefixes(&mut self) {
        if self.pending_blockquote_prefix {
            self.push_blockquote_prefix();
            self.pending_blockquote_prefix = false;
        }
        if let Some(prefix) = self.pending_item_prefix.take() {
            self.out.push_str(&prefix);
        }
    }

    fn push_inline_text(&mut self, text: &str) {
        if let Some(ref mut table) = self.table
            && table.active_cell
        {
            table.current_cell.push_str(text);
            return;
        }
        if self.heading_level.is_some() {
            self.heading_buf.push_str(text);
            return;
        }
        if self.in_code_block {
            self.code_buf.push_str(text);
            return;
        }

        let styled = if self.ansi {
            let mut codes = Vec::new();
            if self.strong {
                codes.push("1");
            }
            if self.emphasis || self.blockquote_depth > 0 {
                codes.push("3");
            }
            if self.strikethrough {
                codes.push("9");
            }
            if self.link_url.is_some() {
                codes.push("4");
            }
            if self.blockquote_depth > 0 && !self.strong {
                codes.push("2");
            }
            if codes.is_empty() {
                text.to_string()
            } else {
                format!("\x1b[{}m{text}\x1b[0m", codes.join(";"))
            }
        } else {
            text.to_string()
        };

        for (i, part) in styled.split('\n').enumerate() {
            if i > 0 {
                self.out.push('\n');
                if self.blockquote_depth > 0 {
                    self.pending_blockquote_prefix = true;
                }
            }
            if !part.is_empty() {
                self.flush_line_prefixes();
                self.out.push_str(part);
                if self.in_item {
                    self.item_has_content = true;
                }
            }
        }
    }

    fn handle_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) => self.push_inline_text(&text),
            Event::Code(code) => {
                if let Some(ref mut table) = self.table
                    && table.active_cell
                {
                    table.current_cell.push_str(&code);
                    return;
                }
                if self.heading_level.is_some() {
                    self.heading_buf.push_str(&code);
                    return;
                }
                self.flush_line_prefixes();
                if self.ansi {
                    self.out
                        .push_str(&format!("\x1b[36;48;5;236m {code} \x1b[0m"));
                } else {
                    self.out.push_str(&code);
                }
                if self.in_item {
                    self.item_has_content = true;
                }
            }
            Event::SoftBreak => {
                if let Some(ref mut table) = self.table
                    && table.active_cell
                {
                    table.current_cell.push(' ');
                } else if self.heading_level.is_some() {
                    self.heading_buf.push(' ');
                } else if self.in_code_block {
                    self.code_buf.push('\n');
                } else {
                    self.out.push('\n');
                    if self.blockquote_depth > 0 {
                        self.pending_blockquote_prefix = true;
                    }
                }
            }
            Event::HardBreak => {
                if self.in_code_block {
                    self.code_buf.push('\n');
                } else {
                    self.out.push('\n');
                    if self.blockquote_depth > 0 {
                        self.pending_blockquote_prefix = true;
                    }
                }
            }
            Event::Rule => {
                self.ensure_block_gap();
                let rule = format!("  {}", "─".repeat(44));
                self.out.push_str(&self.style("2", &rule));
                self.out.push('\n');
                self.need_blank_line = true;
            }
            Event::TaskListMarker(checked) => {
                let marker = if checked {
                    self.style("32", "☑ ")
                } else {
                    self.style("2", "☐ ")
                };
                // Replace the bullet prefix so checklists render cleanly without `• ☑`.
                if let Some(prefix) = self.pending_item_prefix.as_mut() {
                    let indent_len = prefix.chars().take_while(|c| *c == ' ').count();
                    *prefix = format!("{}{marker}", " ".repeat(indent_len));
                } else {
                    self.out.push_str(&marker);
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.push_inline_text(&html);
            }
            Event::InlineMath(m) | Event::DisplayMath(m) => {
                self.push_inline_text(&m);
            }
            Event::FootnoteReference(label) => {
                self.push_inline_text(&format!("[{label}]"));
            }
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.ensure_block_gap();
                self.heading_level = Some(level);
                self.heading_buf.clear();
            }
            Tag::Paragraph => {
                if !self.in_item {
                    self.ensure_block_gap();
                } else if self.item_has_content {
                    self.out.push('\n');
                    let indent = "  ".repeat(self.list_stack.len());
                    self.out.push_str(&indent);
                }
                if self.blockquote_depth > 0 && self.pending_item_prefix.is_none() {
                    self.pending_blockquote_prefix = true;
                }
            }
            Tag::BlockQuote(_) => {
                self.ensure_block_gap();
                self.blockquote_depth += 1;
                self.pending_blockquote_prefix = true;
            }
            Tag::CodeBlock(kind) => {
                self.ensure_block_gap();
                self.in_code_block = true;
                self.code_buf.clear();
                self.code_lang = match kind {
                    CodeBlockKind::Fenced(lang) => {
                        lang.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
            }
            Tag::List(start) => {
                if self.list_stack.is_empty() {
                    self.ensure_block_gap();
                } else if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.list_stack.push(ListFrame { next_index: start });
            }
            Tag::Item => {
                self.in_item = true;
                self.item_has_content = false;
                let depth = self.list_stack.len().saturating_sub(1);
                let indent = "  ".repeat(depth);
                let bullet = if let Some(frame) = self.list_stack.last_mut() {
                    if let Some(idx) = frame.next_index {
                        frame.next_index = Some(idx + 1);
                        if self.ansi {
                            format!("{indent}\x1b[36m{idx}.\x1b[0m ")
                        } else {
                            format!("{indent}{idx}. ")
                        }
                    } else {
                        let ch = if depth == 0 { "•" } else { "◦" };
                        if self.ansi {
                            format!("{indent}\x1b[36m{ch}\x1b[0m ")
                        } else {
                            format!("{indent}{ch} ")
                        }
                    }
                } else {
                    format!("{indent}• ")
                };
                self.pending_item_prefix = Some(bullet);
            }
            Tag::Strong => self.strong = true,
            Tag::Emphasis => self.emphasis = true,
            Tag::Strikethrough => self.strikethrough = true,
            Tag::Link { dest_url, .. } => {
                self.link_url = Some(dest_url.to_string());
            }
            Tag::Table(alignments) => {
                self.ensure_block_gap();
                self.table = Some(TableState {
                    alignments,
                    ..Default::default()
                });
            }
            Tag::TableHead => {
                if let Some(ref mut t) = self.table {
                    t.in_head = true;
                    t.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(ref mut t) = self.table {
                    t.in_head = false;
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
                let level = self.heading_level.take().unwrap_or(HeadingLevel::H1);
                let text = std::mem::take(&mut self.heading_buf);
                let trimmed = text.trim();
                match level {
                    HeadingLevel::H1 => {
                        self.out.push_str(&self.style("1;36", trimmed));
                        self.out.push('\n');
                        let ul_len = trimmed.chars().count().clamp(4, 60);
                        let ul = "━".repeat(ul_len);
                        self.out.push_str(&self.style("36", &ul));
                        self.out.push('\n');
                    }
                    HeadingLevel::H2 => {
                        self.out.push_str(&self.style("1;36", trimmed));
                        self.out.push('\n');
                    }
                    HeadingLevel::H3 => {
                        self.out.push_str(&self.style("1", trimmed));
                        self.out.push('\n');
                    }
                    _ => {
                        self.out.push_str(&self.style("1;2", trimmed));
                        self.out.push('\n');
                    }
                }
                self.need_blank_line = true;
            }
            TagEnd::Paragraph => {
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                if !self.in_item {
                    self.need_blank_line = true;
                }
            }
            TagEnd::BlockQuote(_) => {
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                self.pending_blockquote_prefix = false;
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.need_blank_line = true;
            }
            TagEnd::CodeBlock => {
                self.in_code_block = false;
                let lang = std::mem::take(&mut self.code_lang);
                let body = std::mem::take(&mut self.code_buf);
                self.out.push_str(&format_code_block_top(&lang, self.ansi));
                self.out.push('\n');
                let trimmed_body = body.strip_suffix('\n').unwrap_or(&body);
                for line in trimmed_body.split('\n') {
                    let bar = self.style("2", "  │ ");
                    let colored = highlight_code_line(line, &lang, self.ansi);
                    self.out.push_str(&bar);
                    self.out.push_str(&colored);
                    self.out.push('\n');
                }
                self.out.push_str(&format_code_block_bottom(self.ansi));
                self.out.push('\n');
                self.need_blank_line = true;
            }
            TagEnd::List(_) => {
                self.list_stack.pop();
                if self.list_stack.is_empty() {
                    self.need_blank_line = true;
                }
            }
            TagEnd::Item => {
                self.pending_item_prefix = None;
                self.in_item = false;
                self.item_has_content = false;
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
            }
            TagEnd::Strong => self.strong = false,
            TagEnd::Emphasis => self.emphasis = false,
            TagEnd::Strikethrough => self.strikethrough = false,
            TagEnd::Link => {
                if let Some(url) = self.link_url.take()
                    && !url.is_empty()
                {
                    let suffix = format!(" ({url})");
                    self.out.push_str(&self.style("2", &suffix));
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
                    t.in_head = false;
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
                if let Some(table) = self.table.take() {
                    self.out.push_str(&render_table(&table, self.ansi));
                    self.need_blank_line = true;
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> String {
        if self.in_code_block {
            self.end_tag(TagEnd::CodeBlock);
        }
        if let Some(table) = self.table.take() {
            self.out.push_str(&render_table(&table, self.ansi));
        }
        self.out.trim_end_matches('\n').to_string()
    }
}

fn format_code_block_top(lang: &str, ansi: bool) -> String {
    let total = 44usize;
    let raw = if lang.trim().is_empty() {
        format!("  ╭{}╮", "─".repeat(total))
    } else {
        let label = format!("─ {} ", lang.trim());
        let rest = total.saturating_sub(label.chars().count());
        format!("  ╭{label}{}╮", "─".repeat(rest))
    };
    if ansi {
        format!("\x1b[2;36m{raw}\x1b[0m")
    } else {
        raw
    }
}

fn format_code_block_bottom(ansi: bool) -> String {
    let raw = format!("  ╰{}╯", "─".repeat(44));
    if ansi {
        format!("\x1b[2;36m{raw}\x1b[0m")
    } else {
        raw
    }
}

/// Lightweight zero-bloat keyword/comment/string/number syntax tinting.
pub fn highlight_code_line(line: &str, lang: &str, ansi: bool) -> String {
    if !ansi || line.is_empty() {
        return line.to_string();
    }
    let lower_lang = lang.trim().to_ascii_lowercase();
    let hash_comments = matches!(
        lower_lang.as_str(),
        "py" | "python" | "sh" | "bash" | "zsh" | "toml" | "yaml" | "yml"
    );
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") || (hash_comments && trimmed.starts_with('#')) {
        return format!("\x1b[2;90m{line}\x1b[0m");
    }

    let keywords: &[&str] = &[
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

    let mut out = String::with_capacity(line.len() + 16);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        // Inline line comment (`// ...` or `# ...` for hash-comment languages).
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            let rest: String = chars[i..].iter().collect();
            out.push_str(&format!("\x1b[2;90m{rest}\x1b[0m"));
            break;
        }
        if hash_comments && ch == '#' {
            let rest: String = chars[i..].iter().collect();
            out.push_str(&format!("\x1b[2;90m{rest}\x1b[0m"));
            break;
        }
        // Quoted strings.
        if ch == '"' || ch == '\'' {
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
            out.push_str(&format!("\x1b[32m{s}\x1b[0m"));
            continue;
        }
        // Identifiers / keywords.
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if keywords.contains(&word.as_str()) {
                out.push_str(&format!("\x1b[35m{word}\x1b[0m"));
            } else {
                out.push_str(&word);
            }
            continue;
        }
        // Numbers.
        if ch.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            out.push_str(&format!("\x1b[33m{num}\x1b[0m"));
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn render_table(table: &TableState, ansi: bool) -> String {
    let cols = table
        .headers
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return String::new();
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

    let border_line = |left: &str, mid: &str, right: &str| -> String {
        let segs: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        let raw = format!("  {left}{}{right}", segs.join(mid));
        if ansi {
            format!("\x1b[2m{raw}\x1b[0m")
        } else {
            raw
        }
    };

    let format_row = |cells: &[String], is_header: bool| -> String {
        let bar = if ansi { "\x1b[2m│\x1b[0m" } else { "│" };
        let mut parts = Vec::with_capacity(cols);
        for (i, w) in widths.iter().enumerate() {
            let text = cells.get(i).map(String::as_str).unwrap_or("");
            let pad = w.saturating_sub(text.chars().count());
            let align = table.alignments.get(i).copied().unwrap_or(Alignment::None);
            let padded = match align {
                Alignment::Right => format!("{}{text}", " ".repeat(pad)),
                Alignment::Center => {
                    let left = pad / 2;
                    let right = pad - left;
                    format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
                }
                _ => format!("{text}{}", " ".repeat(pad)),
            };
            if is_header && ansi {
                parts.push(format!(" \x1b[1;36m{padded}\x1b[0m "));
            } else {
                parts.push(format!(" {padded} "));
            }
        }
        format!("  {bar}{}{bar}", parts.join(bar))
    };

    let mut out = String::new();
    out.push_str(&border_line("┌", "┬", "┐"));
    out.push('\n');
    if !table.headers.is_empty() {
        out.push_str(&format_row(&table.headers, true));
        out.push('\n');
        out.push_str(&border_line("├", "┼", "┤"));
        out.push('\n');
    }
    for row in &table.rows {
        out.push_str(&format_row(row, false));
        out.push('\n');
    }
    out.push_str(&border_line("└", "┴", "┘"));
    out.push('\n');
    out
}

/// Stateful line-by-line streaming Markdown renderer for real-time token deltas.
/// Emits complete styled lines, fenced code blocks, and aligned tables cleanly
/// without alt-screen hijack or flicker.
pub struct StreamingMarkdownRenderer {
    ansi: bool,
    pending_line: String,
    in_code_fence: bool,
    fence_char: char,
    fence_len: usize,
    fence_lang: String,
    table_buf: Vec<String>,
}

impl StreamingMarkdownRenderer {
    pub fn new(ansi: bool) -> Self {
        Self {
            ansi,
            pending_line: String::new(),
            in_code_fence: false,
            fence_char: '`',
            fence_len: 0,
            fence_lang: String::new(),
            table_buf: Vec::new(),
        }
    }

    pub fn push(&mut self, delta: &str, out: &mut dyn Write) {
        self.pending_line.push_str(delta);
        while let Some(pos) = self.pending_line.find('\n') {
            let line: String = self.pending_line.drain(..=pos).collect();
            let clean = line.strip_suffix('\n').unwrap_or(&line);
            let clean = clean.strip_suffix('\r').unwrap_or(clean);
            self.process_line(clean, out);
        }
    }

    pub fn finish(&mut self, out: &mut dyn Write) {
        if !self.pending_line.is_empty() {
            let tail = std::mem::take(&mut self.pending_line);
            let clean = tail.strip_suffix('\r').unwrap_or(&tail);
            self.process_line(clean, out);
        }
        self.flush_table(out);
        if self.in_code_fence {
            self.in_code_fence = false;
            self.fence_lang.clear();
            let _ = writeln!(out, "{}", format_code_block_bottom(self.ansi));
        }
    }

    fn process_line(&mut self, line: &str, out: &mut dyn Write) {
        if self.in_code_fence {
            if is_closing_fence(line, self.fence_char, self.fence_len) {
                self.in_code_fence = false;
                self.fence_lang.clear();
                let _ = writeln!(out, "{}", format_code_block_bottom(self.ansi));
            } else {
                let bar = if self.ansi {
                    "\x1b[2m  │ \x1b[0m"
                } else {
                    "  │ "
                };
                let colored = highlight_code_line(line, &self.fence_lang, self.ansi);
                let _ = writeln!(out, "{bar}{colored}");
            }
            return;
        }

        if let Some((fc, flen, lang)) = parse_opening_fence(line) {
            self.flush_table(out);
            self.in_code_fence = true;
            self.fence_char = fc;
            self.fence_len = flen;
            self.fence_lang = lang;
            let _ = writeln!(
                out,
                "{}",
                format_code_block_top(&self.fence_lang, self.ansi)
            );
            return;
        }

        let trimmed = line.trim();
        let is_table_line =
            (trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 2)
                || (!self.table_buf.is_empty() && trimmed.contains('|'));
        if is_table_line {
            self.table_buf.push(line.to_string());
            return;
        }

        self.flush_table(out);

        if trimmed.is_empty() {
            let _ = writeln!(out);
            return;
        }

        let rendered = render_markdown(line, self.ansi);
        let _ = writeln!(out, "{rendered}");
    }

    fn flush_table(&mut self, out: &mut dyn Write) {
        if self.table_buf.is_empty() {
            return;
        }
        let block = self.table_buf.join("\n");
        self.table_buf.clear();
        let rendered = render_markdown(&block, self.ansi);
        let _ = writeln!(out, "{rendered}");
    }
}

fn parse_opening_fence(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == first).count();
    if count < 3 {
        return None;
    }
    let lang = trimmed[count..]
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    Some((first, count, lang))
}

fn is_closing_fence(line: &str, fc: char, min_len: usize) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let count = trimmed.chars().take_while(|c| *c == fc).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renders_headings_inline_code_fences_lists_checklists_tables_and_plain_degradation()
    {
        let md = "\
# Overview

Here is **bold**, *italic*, ~~old~~, `inline_code`, and [Docs](https://example.com).

```rs
fn main() {
    let x = 42; // answer
}
```

- First item
- [x] Done task
- [ ] Pending task

> A brief quote.

| Name | Status |
|------|--------|
| core | ok     |
";
        let ansi_out = render_markdown(md, true);
        assert!(!ansi_out.contains("# Overview"), "got:\n{ansi_out}");
        assert!(ansi_out.contains("Overview"), "got:\n{ansi_out}");
        assert!(ansi_out.contains("━"), "missing h1 underline:\n{ansi_out}");
        assert!(ansi_out.contains("\x1b[1mbold\x1b[0m"), "got:\n{ansi_out}");
        assert!(
            ansi_out.contains("\x1b[3mitalic\x1b[0m"),
            "got:\n{ansi_out}"
        );
        assert!(ansi_out.contains("\x1b[9mold\x1b[0m"), "got:\n{ansi_out}");
        assert!(
            ansi_out.contains("\x1b[36;48;5;236m inline_code \x1b[0m"),
            "got:\n{ansi_out}"
        );
        assert!(ansi_out.contains("╭─ rs"), "got:\n{ansi_out}");
        assert!(ansi_out.contains("│ "), "got:\n{ansi_out}");
        assert!(ansi_out.contains("╰─"), "got:\n{ansi_out}");
        assert!(ansi_out.contains('•'), "got:\n{ansi_out}");
        assert!(ansi_out.contains('☑'), "got:\n{ansi_out}");
        assert!(ansi_out.contains('☐'), "got:\n{ansi_out}");
        assert!(ansi_out.contains('▎'), "got:\n{ansi_out}");
        assert!(ansi_out.contains("┌"), "got:\n{ansi_out}");
        assert!(ansi_out.contains("core"), "got:\n{ansi_out}");
        assert!(
            ansi_out.contains("(https://example.com)"),
            "got:\n{ansi_out}"
        );

        let plain_out = render_markdown(md, false);
        assert!(
            !plain_out.contains("\x1b["),
            "plain mode must not emit ANSI escapes:\n{plain_out}"
        );
        assert!(!plain_out.contains("# Overview"), "got:\n{plain_out}");
        assert!(!plain_out.contains("`inline_code`"), "got:\n{plain_out}");
        assert!(plain_out.contains("inline_code"), "got:\n{plain_out}");
        assert!(plain_out.contains("╭─ rs"), "got:\n{plain_out}");
        assert!(plain_out.contains("☑ "), "got:\n{plain_out}");
        assert!(plain_out.contains("core"), "got:\n{plain_out}");
    }

    #[test]
    fn streaming_markdown_handles_chunked_fences_and_tables() {
        let mut r = StreamingMarkdownRenderer::new(true);
        let mut buf = Vec::new();
        r.push("## Status\n", &mut buf);
        r.push("```ts\nconst ", &mut buf);
        r.push("ok = true;\n```\n", &mut buf);
        r.push("| A | B |\n", &mut buf);
        r.push("|---|---|\n", &mut buf);
        r.push("| 1 | 2 |\n", &mut buf);
        r.push("Final line", &mut buf);
        r.finish(&mut buf);

        let text = String::from_utf8(buf).expect("utf8");
        assert!(text.contains("Status"), "got:\n{text}");
        assert!(!text.contains("## Status"), "got:\n{text}");
        assert!(text.contains("╭─ ts"), "got:\n{text}");
        assert!(text.contains("const"), "got:\n{text}");
        assert!(text.contains("╰─"), "got:\n{text}");
        assert!(text.contains("┌"), "got:\n{text}");
        assert!(text.contains("Final line"), "got:\n{text}");
    }
}
