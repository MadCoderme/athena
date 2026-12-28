use std::io::{self, BufRead, IsTerminal, Write};

/// Zero-dependency Unicode/ANSI terminal UI kit with automatic plain-text fallback.
/// Never hijacks the alt-screen so output remains scrollable and copy-pasteable.
#[derive(Debug, Clone, Copy)]
pub struct Ui {
    pub ansi: bool,
    pub width: usize,
}

impl Default for Ui {
    fn default() -> Self {
        Self::detect()
    }
}

impl Ui {
    pub fn detect() -> Self {
        let ansi = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self { ansi, width: 72 }
    }

    fn c(&self, code: &str, text: &str) -> String {
        if self.ansi {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn bold(&self, text: &str) -> String {
        self.c("1", text)
    }

    pub fn dim(&self, text: &str) -> String {
        self.c("2", text)
    }

    pub fn cyan(&self, text: &str) -> String {
        self.c("36", text)
    }

    pub fn bold_cyan(&self, text: &str) -> String {
        self.c("1;36", text)
    }

    pub fn green(&self, text: &str) -> String {
        self.c("32", text)
    }

    pub fn yellow(&self, text: &str) -> String {
        self.c("33", text)
    }

    pub fn red(&self, text: &str) -> String {
        self.c("31", text)
    }

    pub fn clear_screen(&self) {
        if self.ansi {
            print!("\x1b[2J\x1b[H");
            let _ = io::stdout().flush();
        }
    }

    pub fn print_banner(&self, version: &str) {
        println!();
        for line in self.format_banner(version) {
            println!("{line}");
        }
    }

    pub fn format_banner(&self, version: &str) -> Vec<String> {
        let marker = self.green("◆");
        let name = self.bold("athena");
        let ver = self.dim(&format!("v{version}"));
        let tagline = self.dim("odyssey coding harness");
        vec![
            format!("  {marker}  {name}  {ver}"),
            format!("     {tagline}"),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    pub fn print_minimal_welcome(
        &self,
        version: &str,
        workspace: &str,
        branch: Option<&str>,
        model: &str,
        tools_summary: &str,
        missing_key: Option<&str>,
    ) {
        println!();
        for line in self.format_minimal_welcome(
            version,
            workspace,
            branch,
            model,
            tools_summary,
            missing_key,
        ) {
            println!("{line}");
        }
    }

    pub fn format_minimal_welcome(
        &self,
        version: &str,
        workspace: &str,
        branch: Option<&str>,
        model: &str,
        tools_summary: &str,
        missing_key: Option<&str>,
    ) -> Vec<String> {
        let ws = match branch {
            Some(b) if !b.is_empty() => format!("{workspace} · {b}"),
            _ => workspace.to_string(),
        };
        let mut lines = self.format_banner(version);
        lines.push(String::new());
        lines.push(format!(
            "  {}  {ws}",
            self.dim(&format!("{:<10}", "workspace"))
        ));
        lines.push(format!(
            "  {}  {model} · {tools_summary}",
            self.dim(&format!("{:<10}", "model"))
        ));
        lines.push(format!(
            "  {}  {}",
            self.dim(&format!("{:<10}", "shortcuts")),
            self.dim("@ context · / commands · /resume · /help")
        ));
        if let Some(msg) = missing_key {
            lines.push(String::new());
            lines.push(format!("  {} {msg}", self.yellow("▲")));
        }
        lines
    }

    pub fn print_step_header(&self, step: usize, total: usize, title: &str, subtitle: &str) {
        let bar_len = 20usize;
        let filled = ((step as f64 / total.max(1) as f64) * bar_len as f64).round() as usize;
        let bar = format!(
            "{}{}",
            self.cyan(&"━".repeat(filled.min(bar_len))),
            self.dim(&"─".repeat(bar_len.saturating_sub(filled)))
        );
        println!();
        println!(
            "{bar}  {}  {}",
            self.bold_cyan(&format!("Step {step}/{total}")),
            self.bold(title)
        );
        if !subtitle.is_empty() {
            println!("  {}", self.dim(subtitle));
        }
        println!();
    }

    pub fn print_card(&self, title: &str, lines: &[String]) {
        for line in self.format_card(title, lines) {
            println!("{line}");
        }
    }

    pub fn format_card(&self, title: &str, lines: &[String]) -> Vec<String> {
        let inner = self.width - 2;
        let header_label = format!(" {title} ");
        let dashes = inner.saturating_sub(header_label.chars().count() + 2);
        let top = format!(
            "╭──{}{}╮",
            self.bold_cyan(&header_label),
            "─".repeat(dashes)
        );
        let bot = format!("╰{}╯", "─".repeat(inner));

        let mut out = Vec::with_capacity(lines.len() + 2);
        out.push(self.cyan(&top));
        if lines.is_empty() {
            out.push(format!(
                "{} {} {}",
                self.cyan("│"),
                pad_inside("", inner),
                self.cyan("│")
            ));
        } else {
            for line in lines {
                let padded = pad_inside(&format!(" {line}"), inner);
                out.push(format!("{} {} {}", self.cyan("│"), padded, self.cyan("│")));
            }
        }
        out.push(self.cyan(&bot));
        out
    }

    pub fn print_kv_panel(&self, title: &str, rows: &[(&str, String)]) {
        for line in self.format_kv_panel(title, rows) {
            println!("{line}");
        }
    }

    pub fn format_kv_panel(&self, title: &str, rows: &[(&str, String)]) -> Vec<String> {
        let key_w = rows
            .iter()
            .map(|(k, _)| k.chars().count())
            .max()
            .unwrap_or(8)
            .max(8);
        // Available printable width inside `│  {content}  │`: width - 2 borders - 2 spaces - 1 leading space - 1 trailing
        let content_max = self.width.saturating_sub(5);
        let val_max = content_max.saturating_sub(key_w + 2).max(12);

        let mut lines = Vec::new();
        for (k, v) in rows {
            for part in v.split('\n') {
                let wrapped = wrap_to_width(part, val_max);
                for (idx, chunk) in wrapped.into_iter().enumerate() {
                    if idx == 0 && part == v.split('\n').next().unwrap_or("") {
                        lines.push(format!("{}  {chunk}", self.dim(&format!("{k:<key_w$}"))));
                    } else {
                        lines.push(format!("{}  {chunk}", " ".repeat(key_w)));
                    }
                }
            }
        }
        self.format_card(title, &lines)
    }

    pub fn print_ok(&self, msg: &str) {
        println!("  {} {msg}", self.green("●"));
    }

    pub fn print_warn(&self, msg: &str) {
        println!("  {} {msg}", self.yellow("▲"));
    }

    pub fn print_err(&self, msg: &str) {
        println!("  {} {msg}", self.red("✗"));
    }

    pub fn print_info(&self, msg: &str) {
        println!("  {} {msg}", self.dim("○"));
    }

    pub fn status_badge(&self, set: bool) -> String {
        if set {
            self.green("● SET")
        } else {
            self.yellow("○ MISSING")
        }
    }

    pub fn prompt_select(
        &self,
        title: &str,
        options: &[(&str, &str)],
        default_idx: usize,
    ) -> Result<usize, String> {
        if options.is_empty() {
            return Err("no options provided".to_string());
        }
        let default_idx = default_idx.min(options.len().saturating_sub(1));

        // Interactive arrow-key selection on Unix ANSI TTYs.
        #[cfg(unix)]
        if self.ansi && io::stdin().is_terminal() {
            return self.prompt_select_interactive(title, options, default_idx);
        }

        // Plain-text fallback for non-TTY / piped input / tests.
        self.render_select_card(title, options, default_idx);
        let prompt_label = format!(
            "Choose [1-{}] (default {}): ",
            options.len(),
            default_idx + 1
        );
        loop {
            let raw = read_line(&format!("  {} ", self.cyan(&prompt_label)))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(default_idx);
            }
            if let Ok(n) = trimmed.parse::<usize>()
                && (1..=options.len()).contains(&n)
            {
                return Ok(n - 1);
            }
            self.print_warn(&format!(
                "Please enter a number between 1 and {}.",
                options.len()
            ));
        }
    }

    fn render_select_card(&self, title: &str, options: &[(&str, &str)], selected: usize) {
        let lines: Vec<String> = options
            .iter()
            .enumerate()
            .map(|(i, (label, desc))| {
                let marker = if i == selected {
                    self.bold_cyan("▸")
                } else {
                    " ".to_string()
                };
                let label_fmt = if i == selected {
                    self.bold_cyan(label)
                } else {
                    (*label).to_string()
                };
                if desc.is_empty() {
                    format!("{marker} {label_fmt}")
                } else {
                    format!("{marker} {label_fmt}  {}", self.dim(desc))
                }
            })
            .collect();
        self.print_card(title, &lines);
    }

    #[cfg(unix)]
    fn prompt_select_interactive(
        &self,
        title: &str,
        options: &[(&str, &str)],
        default_idx: usize,
    ) -> Result<usize, String> {
        let _raw = RawModeGuard::enable();
        let _cursor = HideCursorGuard::enable();
        let mut selected = default_idx;
        let card_height = options.len() + 3; // top border + options + bottom border + hint line

        let render = |sel: usize| {
            self.render_select_card(title, options, sel);
            println!(
                "  {}",
                self.dim("↑/↓ or j/k to move · Enter to select · 1-9 jump · Esc/q to cancel")
            );
            let _ = io::stdout().flush();
        };

        render(selected);
        loop {
            match read_key()? {
                Key::Up => {
                    selected = if selected == 0 {
                        options.len() - 1
                    } else {
                        selected - 1
                    };
                }
                Key::Down => {
                    selected = (selected + 1) % options.len();
                }
                Key::Enter => {
                    return Ok(selected);
                }
                Key::Digit(d) if (1..=options.len()).contains(&d) => {
                    selected = d - 1;
                    print!("\x1b[{card_height}A\x1b[J");
                    render(selected);
                    return Ok(selected);
                }
                Key::Cancel => {
                    return Err("selection cancelled".to_string());
                }
                Key::Digit(_) | Key::Other => continue,
            }
            print!("\x1b[{card_height}A\x1b[J");
            render(selected);
        }
    }

    pub fn prompt_input(&self, label: &str, default: Option<&str>) -> Result<String, String> {
        let suffix = match default {
            Some(d) if !d.is_empty() => format!(" [{}]", self.dim(d)),
            _ => String::new(),
        };
        let raw = read_line(&format!("  {} {}{suffix}: ", self.cyan("?"), label))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(default.unwrap_or("").to_string());
        }
        Ok(trimmed.to_string())
    }

    pub fn prompt_confirm(&self, label: &str, default_yes: bool) -> Result<bool, String> {
        let hint = if default_yes { "Y/n" } else { "y/N" };
        loop {
            let raw = read_line(&format!(
                "  {} {label} [{}]: ",
                self.cyan("?"),
                self.dim(hint)
            ))?;
            match raw.trim().to_lowercase().as_str() {
                "" => return Ok(default_yes),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => self.print_warn("Please enter y or n."),
            }
        }
    }

    pub fn prompt_f64(&self, label: &str, default: f64) -> Result<f64, String> {
        let def_str = format!("{default:.2}");
        loop {
            let raw = self.prompt_input(label, Some(&def_str))?;
            if let Ok(val) = raw.parse::<f64>()
                && val > 0.0
                && val.is_finite()
            {
                return Ok(val);
            }
            self.print_warn("Please enter a positive number (e.g. 1.50).");
        }
    }

    pub fn prompt_usize(&self, label: &str, default: usize) -> Result<usize, String> {
        let def_str = default.to_string();
        loop {
            let raw = self.prompt_input(label, Some(&def_str))?;
            if let Ok(val) = raw.parse::<usize>()
                && val >= 1
            {
                return Ok(val);
            }
            self.print_warn("Please enter an integer >= 1.");
        }
    }

    /// Reads a secret string with terminal echo disabled on Unix TTYs.
    /// Returns `Ok(None)` when the user presses Enter to leave unchanged.
    pub fn prompt_secret(&self, label: &str, already_set: bool) -> Result<Option<String>, String> {
        let hint = if already_set {
            "press Enter to keep existing"
        } else {
            "hidden, Enter to skip"
        };
        print!("  {} {label} ({}): ", self.cyan("🔑"), self.dim(hint));
        io::stdout().flush().map_err(|e| e.to_string())?;

        let val = {
            let _guard = EchoOffGuard::enable_if_tty();
            let mut buf = String::new();
            io::stdin()
                .lock()
                .read_line(&mut buf)
                .map_err(|e| e.to_string())?;
            buf
        };
        println!();

        let trimmed = val.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_string()))
        }
    }
}

/// Enters the fixed alternate screen buffer for full-screen cockpit/wizard views
/// and cleanly restores the user's normal scrollback buffer on drop.
pub struct AltScreenGuard {
    active: bool,
}

impl AltScreenGuard {
    pub fn enter_if_tty(ui: &Ui) -> Self {
        if ui.ansi && io::stdin().is_terminal() {
            print!("\x1b[?1049h\x1b[2J\x1b[H");
            let _ = io::stdout().flush();
            Self { active: true }
        } else {
            Self { active: false }
        }
    }
}

impl Drop for AltScreenGuard {
    fn drop(&mut self) {
        if self.active {
            print!("\x1b[?25h\x1b[?1049l");
            let _ = io::stdout().flush();
        }
    }
}

#[cfg(unix)]
struct HideCursorGuard;

#[cfg(unix)]
impl HideCursorGuard {
    fn enable() -> Self {
        print!("\x1b[?25l");
        let _ = io::stdout().flush();
        Self
    }
}

#[cfg(unix)]
impl Drop for HideCursorGuard {
    fn drop(&mut self) {
        print!("\x1b[?25h");
        let _ = io::stdout().flush();
    }
}

#[cfg(unix)]
struct RawModeGuard {
    saved_state: Option<String>,
}

#[cfg(unix)]
impl RawModeGuard {
    fn enable() -> Self {
        let saved = std::process::Command::new("stty")
            .arg("-g")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let _ = std::process::Command::new("stty")
            .args(["-icanon", "-echo", "min", "1", "time", "0"])
            .status();
        Self { saved_state: saved }
    }
}

#[cfg(unix)]
impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if let Some(state) = &self.saved_state {
            let _ = std::process::Command::new("stty").arg(state).status();
        } else {
            let _ = std::process::Command::new("stty")
                .args(["icanon", "echo"])
                .status();
        }
    }
}

#[cfg(unix)]
enum Key {
    Up,
    Down,
    Enter,
    Digit(usize),
    Cancel,
    Other,
}

#[cfg(unix)]
fn read_key() -> Result<Key, String> {
    use std::io::Read;
    let mut stdin = io::stdin().lock();
    let mut buf = [0u8; 1];
    if stdin.read(&mut buf).map_err(|e| e.to_string())? == 0 {
        return Ok(Key::Cancel);
    }
    match buf[0] {
        b'\r' | b'\n' => Ok(Key::Enter),
        b'\x03' | b'q' | b'Q' => Ok(Key::Cancel),
        b'k' | b'K' => Ok(Key::Up),
        b'j' | b'J' => Ok(Key::Down),
        b'1'..=b'9' => Ok(Key::Digit((buf[0] - b'0') as usize)),
        b'\x1b' => {
            let mut seq = [0u8; 2];
            if stdin.read(&mut seq).unwrap_or(0) == 2 && seq[0] == b'[' {
                match seq[1] {
                    b'A' => Ok(Key::Up),
                    b'B' => Ok(Key::Down),
                    _ => Ok(Key::Other),
                }
            } else {
                Ok(Key::Cancel)
            }
        }
        _ => Ok(Key::Other),
    }
}

struct EchoOffGuard {
    active: bool,
}

impl EchoOffGuard {
    fn enable_if_tty() -> Self {
        #[cfg(unix)]
        if io::stdin().is_terminal() {
            let ok = std::process::Command::new("stty")
                .arg("-echo")
                .status()
                .is_ok_and(|s| s.success());
            return Self { active: ok };
        }
        Self { active: false }
    }
}

impl Drop for EchoOffGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.active {
            let _ = std::process::Command::new("stty").arg("echo").status();
        }
    }
}

fn read_line(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    let n = io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("input closed".to_string());
    }
    Ok(line)
}

/// Computes printable width stripping ANSI escape sequences.
pub fn visible_len(s: &str) -> usize {
    let mut len = 0usize;
    let mut in_esc = false;
    for ch in s.chars() {
        if in_esc {
            if ch.is_ascii_alphabetic() {
                in_esc = false;
            }
            continue;
        }
        if ch == '\x1b' {
            in_esc = true;
            continue;
        }
        len += 1;
    }
    len
}

fn wrap_to_width(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 || text.is_empty() {
        return vec![String::new()];
    }
    if visible_len(text) <= max_width {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let wlen = visible_len(word);
        if cur.is_empty() {
            if wlen <= max_width {
                cur.push_str(word);
            } else {
                let clipped: String = word.chars().take(max_width.saturating_sub(1)).collect();
                lines.push(format!("{clipped}…"));
            }
        } else if visible_len(&cur) + 1 + wlen <= max_width {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(std::mem::take(&mut cur));
            if wlen <= max_width {
                cur.push_str(word);
            } else {
                let clipped: String = word.chars().take(max_width.saturating_sub(1)).collect();
                lines.push(format!("{clipped}…"));
            }
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn pad_inside(s: &str, inner_width: usize) -> String {
    let target = inner_width.saturating_sub(2);
    let vis = visible_len(s);
    if vis > target {
        let clipped: String = s.chars().take(target.saturating_sub(1)).collect();
        format!("{clipped}…")
    } else if vis == target {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(target - vis))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_len_strips_ansi_sequences() {
        let styled = "\x1b[1;36mATHENA\x1b[0m v0.1.0";
        assert_eq!(visible_len(styled), 13);
        assert_eq!(visible_len("plain"), 5);
    }

    #[test]
    fn banner_and_kv_panel_align_every_line_to_exact_width() {
        let ui = Ui {
            ansi: false,
            width: 72,
        };
        let banner = ui.format_banner("0.1.0");
        assert!(!banner.is_empty());
        for line in &banner {
            assert!(
                !line.contains('╭') && !line.contains('╰'),
                "minimal banner must be unboxed: {line}"
            );
        }
        let welcome = ui.format_minimal_welcome(
            "0.1.0",
            "example",
            Some("master"),
            "openrouter/free",
            "lazy (10 core)",
            Some("Missing OPENROUTER_API_KEY — run /setup"),
        );
        assert!(welcome.iter().any(|l| l.contains("odyssey coding harness")));
        assert!(welcome.iter().any(|l| l.contains("OPENROUTER_API_KEY")));
        let panel = ui.format_kv_panel(
            "Interactive Session",
            &[
                ("Session", "chat-1798206214578".to_string()),
                (
                    "Workspace",
                    "/home/user/very/long/path/to/some/project/directory/example".to_string(),
                ),
                (
                    "Commands",
                    "/steer <msg>  /steer! <msg>  /btw <q>  /plan  /compact  /reload  /diff  /undo  /cost  /model  /resume  /clear  /help  /exit"
                        .to_string(),
                ),
            ],
        );
        for line in &panel {
            assert_eq!(
                visible_len(line),
                72,
                "bad panel line width ({}): {line}",
                visible_len(line)
            );
        }
        assert!(
            panel.len() >= 6,
            "long Commands row should wrap onto >=2 lines"
        );
    }
}
