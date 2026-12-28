use std::path::PathBuf;

use athena_types::ContextRef;

use crate::readline::history_file_path;
use crate::tui::popup::{PopupItem, PopupMode};

const MAX_HISTORY_ENTRIES: usize = 2_000;

#[derive(Debug, Clone)]
pub struct ContextChip {
    pub token: String,
    pub label: String,
    pub context_ref: ContextRef,
    pub est_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerKind {
    SlashCommand {
        query: String,
    },
    SlashArg {
        command: String,
        query: String,
    },
    Mention {
        row: usize,
        at_col: usize,
        query: String,
    },
}

/// Multi-line bottom composer with cursor navigation, word deletion, bracketed paste,
/// persistent history (`~/.config/athena/history.txt`), and removable `@` context chips.
#[derive(Debug, Clone)]
pub struct Composer {
    pub lines: Vec<String>,
    /// 0-based line index.
    pub cursor_row: usize,
    /// 0-based char (scalar value) column index within `lines[cursor_row]`.
    pub cursor_col: usize,
    pub chips: Vec<ContextChip>,
    history: Vec<String>,
    history_idx: Option<usize>,
    history_draft: String,
    history_path: Option<PathBuf>,
}

impl Default for Composer {
    fn default() -> Self {
        Self::new()
    }
}

impl Composer {
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
            chips: Vec::new(),
            history: Vec::new(),
            history_idx: None,
            history_draft: String::new(),
            history_path: None,
        }
    }

    /// Loads persistent history from `~/.config/athena/history.txt`.
    pub fn with_persistent_history(mut self) -> Self {
        let path = history_file_path();
        if let Some(ref p) = path
            && let Ok(raw) = std::fs::read_to_string(p)
        {
            for line in raw.lines() {
                if line.starts_with("#V2") {
                    continue;
                }
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    self.push_history_dedup(trimmed.to_string());
                }
            }
        }
        self.history_path = path;
        self
    }

    pub fn push_history_entries(&mut self, entries: &[String]) {
        for e in entries {
            let trimmed = e.trim();
            if !trimmed.is_empty() {
                self.push_history_dedup(trimmed.to_string());
            }
        }
    }

    fn push_history_dedup(&mut self, entry: String) {
        if self.history.last().is_some_and(|l| l == &entry) {
            return;
        }
        self.history.push(entry);
        if self.history.len() > MAX_HISTORY_ENTRIES {
            let excess = self.history.len() - MAX_HISTORY_ENTRIES;
            self.history.drain(0..excess);
        }
    }

    fn save_history(&self) {
        let Some(ref path) = self.history_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = self.history.join("\n");
        let _ = std::fs::write(path, format!("{body}\n"));
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty() && self.chips.is_empty()
    }

    pub fn clear(&mut self) {
        self.lines = vec![String::new()];
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.chips.clear();
        self.history_idx = None;
        self.history_draft.clear();
    }

    pub fn total_attached_tokens(&self) -> u64 {
        self.chips.iter().map(|c| c.est_tokens).sum()
    }

    #[allow(dead_code)]
    pub fn line_count(&self) -> usize {
        self.lines.len().max(1)
    }

    fn byte_idx(s: &str, char_col: usize) -> usize {
        s.char_indices()
            .nth(char_col)
            .map(|(i, _)| i)
            .unwrap_or(s.len())
    }

    fn line_len_chars(s: &str) -> usize {
        s.chars().count()
    }

    pub fn insert_char(&mut self, c: char) {
        let line = &mut self.lines[self.cursor_row];
        let bidx = Self::byte_idx(line, self.cursor_col);
        line.insert(bidx, c);
        self.cursor_col += 1;
        self.history_idx = None;
    }

    pub fn insert_newline(&mut self) {
        let line = &mut self.lines[self.cursor_row];
        let bidx = Self::byte_idx(line, self.cursor_col);
        let tail = line.split_off(bidx);
        self.cursor_row += 1;
        self.lines.insert(self.cursor_row, tail);
        self.cursor_col = 0;
        self.history_idx = None;
    }

    /// Inserts pasted text cleanly (preserving newlines inside the composer without premature submit).
    pub fn insert_paste(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        for (i, part) in normalized.split('\n').enumerate() {
            if i > 0 {
                self.insert_newline();
            }
            if !part.is_empty() {
                let line = &mut self.lines[self.cursor_row];
                let bidx = Self::byte_idx(line, self.cursor_col);
                line.insert_str(bidx, part);
                self.cursor_col += part.chars().count();
            }
        }
        self.history_idx = None;
    }

    pub fn backspace(&mut self) {
        if self.cursor_col > 0 {
            let line = &mut self.lines[self.cursor_row];
            let end_b = Self::byte_idx(line, self.cursor_col);
            let start_b = Self::byte_idx(line, self.cursor_col - 1);
            line.replace_range(start_b..end_b, "");
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            let tail = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            let prev = &mut self.lines[self.cursor_row];
            self.cursor_col = Self::line_len_chars(prev);
            prev.push_str(&tail);
        }
        self.sync_chips_with_text();
        self.history_idx = None;
    }

    pub fn delete(&mut self) {
        let len = Self::line_len_chars(&self.lines[self.cursor_row]);
        if self.cursor_col < len {
            let line = &mut self.lines[self.cursor_row];
            let start_b = Self::byte_idx(line, self.cursor_col);
            let end_b = Self::byte_idx(line, self.cursor_col + 1);
            line.replace_range(start_b..end_b, "");
        } else if self.cursor_row + 1 < self.lines.len() {
            let next = self.lines.remove(self.cursor_row + 1);
            self.lines[self.cursor_row].push_str(&next);
        }
        self.sync_chips_with_text();
    }

    pub fn delete_word_back(&mut self) {
        if self.cursor_col == 0 {
            self.backspace();
            return;
        }
        let line = &self.lines[self.cursor_row];
        let chars: Vec<char> = line.chars().collect();
        let mut target = self.cursor_col;
        while target > 0 && chars[target - 1].is_whitespace() {
            target -= 1;
        }
        while target > 0 && !chars[target - 1].is_whitespace() {
            target -= 1;
        }
        let start_b = Self::byte_idx(line, target);
        let end_b = Self::byte_idx(line, self.cursor_col);
        self.lines[self.cursor_row].replace_range(start_b..end_b, "");
        self.cursor_col = target;
        self.sync_chips_with_text();
    }

    pub fn delete_to_line_start(&mut self) {
        let end_b = Self::byte_idx(&self.lines[self.cursor_row], self.cursor_col);
        self.lines[self.cursor_row].replace_range(0..end_b, "");
        self.cursor_col = 0;
        self.sync_chips_with_text();
    }

    pub fn delete_to_line_end(&mut self) {
        let start_b = Self::byte_idx(&self.lines[self.cursor_row], self.cursor_col);
        self.lines[self.cursor_row].truncate(start_b);
        self.sync_chips_with_text();
    }

    pub fn move_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = Self::line_len_chars(&self.lines[self.cursor_row]);
        }
    }

    pub fn move_right(&mut self) {
        let len = Self::line_len_chars(&self.lines[self.cursor_row]);
        if self.cursor_col < len {
            self.cursor_col += 1;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = 0;
        }
    }

    pub fn move_up(&mut self) -> bool {
        if self.cursor_row > 0 {
            self.cursor_row -= 1;
            let len = Self::line_len_chars(&self.lines[self.cursor_row]);
            self.cursor_col = self.cursor_col.min(len);
            true
        } else {
            false
        }
    }

    pub fn move_down(&mut self) -> bool {
        if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            let len = Self::line_len_chars(&self.lines[self.cursor_row]);
            self.cursor_col = self.cursor_col.min(len);
            true
        } else {
            false
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_col = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_col = Self::line_len_chars(&self.lines[self.cursor_row]);
    }

    pub fn move_word_left(&mut self) {
        if self.cursor_col == 0 {
            self.move_left();
            return;
        }
        let chars: Vec<char> = self.lines[self.cursor_row].chars().collect();
        let mut col = self.cursor_col;
        while col > 0 && chars[col - 1].is_whitespace() {
            col -= 1;
        }
        while col > 0 && !chars[col - 1].is_whitespace() {
            col -= 1;
        }
        self.cursor_col = col;
    }

    pub fn move_word_right(&mut self) {
        let chars: Vec<char> = self.lines[self.cursor_row].chars().collect();
        let mut col = self.cursor_col;
        while col < chars.len() && !chars[col].is_whitespace() {
            col += 1;
        }
        while col < chars.len() && chars[col].is_whitespace() {
            col += 1;
        }
        self.cursor_col = col;
    }

    pub fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next_idx = match self.history_idx {
            None => {
                self.history_draft = self.text();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        self.set_text(&self.history[next_idx].clone());
    }

    pub fn history_down(&mut self) {
        let Some(cur) = self.history_idx else {
            return;
        };
        if cur + 1 < self.history.len() {
            let next_idx = cur + 1;
            self.history_idx = Some(next_idx);
            self.set_text(&self.history[next_idx].clone());
        } else {
            self.history_idx = None;
            let draft = std::mem::take(&mut self.history_draft);
            self.set_text(&draft);
        }
    }

    pub fn set_text(&mut self, text: &str) {
        let parts: Vec<String> = text.split('\n').map(ToString::to_string).collect();
        self.lines = if parts.is_empty() {
            vec![String::new()]
        } else {
            parts
        };
        self.cursor_row = self.lines.len() - 1;
        self.cursor_col = Self::line_len_chars(&self.lines[self.cursor_row]);
        self.sync_chips_with_text();
    }

    pub fn attach_chip(&mut self, chip: ContextChip) {
        if !self.chips.iter().any(|c| c.token == chip.token) {
            self.chips.push(chip);
        }
    }

    pub fn remove_last_chip(&mut self) -> Option<ContextChip> {
        let chip = self.chips.pop()?;
        // Also strip its inline `@token` text if present.
        for line in &mut self.lines {
            if let Some(pos) = line.find(&chip.token) {
                let end = pos + chip.token.len();
                let trim_end = if line[end..].starts_with(' ') {
                    end + 1
                } else {
                    end
                };
                line.replace_range(pos..trim_end, "");
            }
        }
        let max_col = Self::line_len_chars(&self.lines[self.cursor_row]);
        self.cursor_col = self.cursor_col.min(max_col);
        Some(chip)
    }

    /// Drops any chip whose `@token` was deleted from the composer buffer.
    pub fn sync_chips_with_text(&mut self) {
        let full = self.text();
        self.chips.retain(|c| full.contains(&c.token));
    }

    /// Detects whether cursor is currently inside a `/` command, `/resume|model ` arg, or `@mention`.
    pub fn detect_trigger(&self) -> Option<TriggerKind> {
        let line = &self.lines[self.cursor_row];
        let bidx = Self::byte_idx(line, self.cursor_col);
        let before = &line[..bidx];

        if self.cursor_row == 0 && before.starts_with('/') {
            if let Some((cmd, rest)) = before.split_once(' ') {
                if matches!(cmd, "/resume" | "/model") && !rest.contains(' ') {
                    return Some(TriggerKind::SlashArg {
                        command: cmd.to_string(),
                        query: rest.to_string(),
                    });
                }
            } else {
                return Some(TriggerKind::SlashCommand {
                    query: before.to_string(),
                });
            }
        }

        // Scan backwards from cursor for `@` preceded by start-of-line or whitespace.
        let before_chars: Vec<char> = before.chars().collect();
        for i in (0..before_chars.len()).rev() {
            let ch = before_chars[i];
            if ch.is_whitespace() {
                break;
            }
            if ch == '@' {
                let valid_start = i == 0 || before_chars[i - 1].is_whitespace();
                if valid_start {
                    let query: String = before_chars[i + 1..].iter().collect();
                    return Some(TriggerKind::Mention {
                        row: self.cursor_row,
                        at_col: i,
                        query,
                    });
                }
                break;
            }
        }

        None
    }

    /// Applies the accepted popup item into the composer.
    /// Returns `true` when the item should be submitted/executed immediately.
    pub fn accept_popup_item(&mut self, item: &PopupItem, mode: &PopupMode) -> bool {
        match mode {
            PopupMode::SlashCommand => {
                self.set_text(&item.insert);
                item.execute_immediately
            }
            PopupMode::SlashArg { .. } => {
                self.set_text(&item.insert);
                item.execute_immediately
            }
            PopupMode::Mention { at_char_col } => {
                let line = &mut self.lines[self.cursor_row];
                let start_b = Self::byte_idx(line, *at_char_col);
                let end_b = Self::byte_idx(line, self.cursor_col);
                let replacement = format!("{} ", item.insert);
                line.replace_range(start_b..end_b, &replacement);
                self.cursor_col = *at_char_col + replacement.chars().count();
                if let Some((_kind, context_ref, est_tokens)) = item.mention.clone() {
                    self.attach_chip(ContextChip {
                        token: item.insert.clone(),
                        label: item.primary.clone(),
                        context_ref,
                        est_tokens,
                    });
                }
                false
            }
        }
    }

    /// Extracts `(text, chips)` for submission, saves non-empty non-slash prompts to history,
    /// and resets the composer cleanly.
    pub fn take_submission(&mut self) -> (String, Vec<ContextChip>) {
        self.sync_chips_with_text();
        let text = self.text().trim().to_string();
        let chips = std::mem::take(&mut self.chips);
        if !text.is_empty() {
            self.push_history_dedup(text.clone());
            self.save_history();
        }
        self.lines = vec![String::new()];
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.history_idx = None;
        self.history_draft.clear();
        (text, chips)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::popup::{MentionKind, PopupState};
    use std::path::PathBuf;

    #[test]
    fn composer_editing_word_jumps_paste_and_history() {
        let mut c = Composer::new();
        c.insert_paste("hello world");
        assert_eq!(c.text(), "hello world");
        assert_eq!(c.cursor_col, 11);

        c.move_word_left();
        assert_eq!(c.cursor_col, 6);
        c.delete_word_back();
        assert_eq!(c.text(), "world");

        c.move_end();
        c.insert_paste("\nline two\nline three");
        assert_eq!(c.lines.len(), 3);
        assert_eq!(c.cursor_row, 2);

        c.delete_to_line_start();
        assert_eq!(c.lines[2], "");
        c.insert_char('x');
        c.move_home();
        c.delete_to_line_end();
        assert_eq!(c.lines[2], "");

        let (submitted, _) = c.take_submission();
        assert!(submitted.contains("line two"));
        assert!(c.is_empty());

        c.history_up();
        assert!(c.text().contains("line two"));
        c.history_down();
        assert_eq!(c.text(), "");
    }

    #[test]
    fn composer_detects_triggers_and_manages_context_chips() {
        let mut c = Composer::new();
        c.insert_paste("/re");
        assert_eq!(
            c.detect_trigger(),
            Some(TriggerKind::SlashCommand {
                query: "/re".into()
            })
        );

        c.set_text("/resume ch");
        assert_eq!(
            c.detect_trigger(),
            Some(TriggerKind::SlashArg {
                command: "/resume".into(),
                query: "ch".into()
            })
        );

        c.set_text("Explain @src/ap");
        assert_eq!(
            c.detect_trigger(),
            Some(TriggerKind::Mention {
                row: 0,
                at_col: 8,
                query: "src/ap".into()
            })
        );

        let item = PopupItem {
            icon: "📄",
            primary: "src/app.ts".into(),
            secondary: "~420t".into(),
            insert: "@src/app.ts".into(),
            mention: Some((
                MentionKind::File,
                ContextRef::File {
                    path: PathBuf::from("src/app.ts"),
                    line_range: None,
                },
                420,
            )),
            execute_immediately: false,
        };
        let mode = PopupMode::Mention { at_char_col: 8 };
        let exec_now = c.accept_popup_item(&item, &mode);
        assert!(!exec_now);
        assert_eq!(c.text(), "Explain @src/app.ts ");
        assert_eq!(c.chips.len(), 1);
        assert_eq!(c.total_attached_tokens(), 420);

        // Removing the chip also strips the inline `@src/app.ts` text.
        c.remove_last_chip();
        assert!(c.chips.is_empty());
        assert_eq!(c.text().trim(), "Explain");

        // Slash command auto-exec flag works for zero-arg commands.
        let plan_popup = PopupState::for_slash_command("/plan");
        c.set_text("/pl");
        assert!(c.accept_popup_item(&plan_popup.items[0], &PopupMode::SlashCommand));
        assert_eq!(c.text(), "/plan");
    }
}
