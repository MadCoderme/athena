use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rustyline::completion::{Completer, Pair};
use rustyline::config::Builder as ConfigBuilder;
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use rustyline::{Context, Editor, Helper};

pub const SLASH_COMMANDS: &[&str] = &[
    "/steer",
    "/steer!",
    "/btw",
    "/plan",
    "/ext",
    "/sandbox",
    "/lsp",
    "/memory",
    "/remember",
    "/compact",
    "/diff",
    "/undo",
    "/cost",
    "/copy",
    "/export",
    "/mouse",
    "/model",
    "/reload",
    "/resume",
    "/clear",
    "/setup",
    "/help",
    "/exit",
];

const MAX_HISTORY_ENTRIES: usize = 2_000;

/// Pure testable completion helper used by [`AthenaCompleter`] and unit tests.
/// - Completes slash commands at the start of input.
/// - Completes known session IDs after `"/resume "`.
pub fn complete_input(line: &str, session_ids: &[String]) -> (usize, Vec<String>) {
    if let Some(rest) = line.strip_prefix("/resume ") {
        let start = "/resume ".len();
        let prefix = rest.trim_start();
        let offset = start + (rest.len() - prefix.len());
        let matches: Vec<String> = session_ids
            .iter()
            .filter(|id| id.starts_with(prefix))
            .cloned()
            .collect();
        return (offset, matches);
    }

    if line.starts_with('/') && !line.contains(' ') {
        let matches: Vec<String> = SLASH_COMMANDS
            .iter()
            .filter(|cmd| cmd.starts_with(line))
            .map(|s| (*s).to_string())
            .collect();
        return (0, matches);
    }

    (line.len(), Vec::new())
}

#[derive(Clone)]
pub struct AthenaCompleter {
    session_ids: Arc<Mutex<Vec<String>>>,
}

impl AthenaCompleter {
    pub fn new(session_ids: Arc<Mutex<Vec<String>>>) -> Self {
        Self { session_ids }
    }
}

impl Completer for AthenaCompleter {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let prefix = &line[..pos];
        let ids = self
            .session_ids
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let (start, matches) = complete_input(prefix, &ids);
        let pairs = matches
            .into_iter()
            .map(|m| Pair {
                display: m.clone(),
                replacement: m,
            })
            .collect();
        Ok((start, pairs))
    }
}

impl Hinter for AthenaCompleter {
    type Hint = String;
}

impl Highlighter for AthenaCompleter {}

impl Validator for AthenaCompleter {}

impl Helper for AthenaCompleter {}

pub enum PromptOutcome {
    Line(String),
    Interrupted,
    Eof,
}

/// Resolves `~/.config/athena/history.txt` (respecting `XDG_CONFIG_HOME`).
pub fn history_file_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("athena").join("history.txt"));
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("athena")
                .join("history.txt")
        })
}

/// Persistent `rustyline` editor wrapper initialized strictly inside `athena chat`.
pub struct ChatEditor {
    editor: Arc<Mutex<Editor<AthenaCompleter, DefaultHistory>>>,
    session_ids: Arc<Mutex<Vec<String>>>,
    history_path: Option<PathBuf>,
}

impl ChatEditor {
    pub fn new() -> Result<Self, String> {
        let cfg = ConfigBuilder::new()
            .max_history_size(MAX_HISTORY_ENTRIES)
            .map_err(|e| e.to_string())?
            .history_ignore_dups(true)
            .map_err(|e| e.to_string())?
            .auto_add_history(true)
            .build();
        let session_ids = Arc::new(Mutex::new(Vec::new()));
        let mut editor = Editor::<AthenaCompleter, DefaultHistory>::with_config(cfg)
            .map_err(|e| e.to_string())?;
        editor.set_helper(Some(AthenaCompleter::new(Arc::clone(&session_ids))));

        let history_path = history_file_path();
        if let Some(ref path) = history_path {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = editor.load_history(path);
        }

        Ok(Self {
            editor: Arc::new(Mutex::new(editor)),
            session_ids,
            history_path,
        })
    }

    pub fn set_session_ids(&self, ids: Vec<String>) {
        if let Ok(mut guard) = self.session_ids.lock() {
            *guard = ids;
        }
    }

    /// Loads prior user prompts into `rustyline`'s in-memory history so pressing `Up`
    /// after `/resume` immediately recalls prompts from that session.
    pub fn push_history_entries(&self, entries: &[String]) {
        if let Ok(mut guard) = self.editor.lock() {
            for entry in entries {
                let trimmed = entry.trim();
                if !trimmed.is_empty() {
                    let _ = guard.add_history_entry(trimmed);
                }
            }
        }
    }

    /// Reads one line inside `spawn_blocking` so the Tokio runtime is never stalled.
    /// `rustyline` releases raw terminal mode as soon as `readline` returns, keeping
    /// active turns and HITL prompts 100% conflict-free.
    pub async fn readline(&self, prompt: &str) -> Result<PromptOutcome, String> {
        let editor_arc = Arc::clone(&self.editor);
        let prompt_str = prompt.to_string();
        let hist_path = self.history_path.clone();

        tokio::task::spawn_blocking(move || {
            let mut guard = editor_arc
                .lock()
                .map_err(|_| "readline editor lock poisoned".to_string())?;
            match guard.readline(&prompt_str) {
                Ok(line) => {
                    if let Some(ref p) = hist_path {
                        let _ = guard.save_history(p);
                    }
                    Ok(PromptOutcome::Line(line))
                }
                Err(ReadlineError::Interrupted) => Ok(PromptOutcome::Interrupted),
                Err(ReadlineError::Eof) => Ok(PromptOutcome::Eof),
                Err(e) => Err(e.to_string()),
            }
        })
        .await
        .map_err(|e| format!("readline task failed: {e}"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completer_matches_slash_commands_and_resume_session_ids() {
        let sessions = vec![
            "s-123".to_string(),
            "s-456".to_string(),
            "chat-999".to_string(),
        ];

        let (start_re, matches_re) = complete_input("/re", &sessions);
        assert_eq!(start_re, 0);
        assert_eq!(matches_re, vec!["/remember", "/reload", "/resume"]);

        let (start_st, matches_st) = complete_input("/st", &sessions);
        assert_eq!(start_st, 0);
        assert_eq!(matches_st, vec!["/steer", "/steer!"]);

        let (start_bt, matches_bt) = complete_input("/bt", &sessions);
        assert_eq!(start_bt, 0);
        assert_eq!(matches_bt, vec!["/btw"]);

        let (start_res, matches_res) = complete_input("/resume s-", &sessions);
        assert_eq!(start_res, 8);
        assert_eq!(matches_res, vec!["s-123", "s-456"]);

        let (_, matches_none) = complete_input("hello world", &sessions);
        assert!(matches_none.is_empty());
    }
}
