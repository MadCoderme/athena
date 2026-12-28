use std::path::{Path, PathBuf};

use athena_tools::ast::extract_outline;
use athena_tools::{DEFAULT_IGNORED_DIRS, is_sensitive_path};
use athena_types::ContextRef;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionKind {
    Special,
    Folder,
    File,
    Symbol,
}

#[derive(Debug, Clone)]
pub struct IndexedItem {
    pub kind: MentionKind,
    pub label: String,
    pub insert_text: String,
    pub detail: String,
    pub context_ref: ContextRef,
    pub est_tokens: u64,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceIndex {
    pub items: Vec<IndexedItem>,
}

impl WorkspaceIndex {
    /// Builds a fast, secret-free workspace index for `@` context mentions.
    /// Never indexes `.env`, private keys, `.git/`, `node_modules/`, `target/`, or `.athena/`.
    pub fn scan(root: &Path) -> Self {
        let mut items = vec![
            IndexedItem {
                kind: MentionKind::Special,
                label: "@diff".to_string(),
                insert_text: "@diff".to_string(),
                detail: "Unstaged git diff".to_string(),
                context_ref: ContextRef::GitDiff { staged: false },
                est_tokens: 400,
            },
            IndexedItem {
                kind: MentionKind::Special,
                label: "@staged".to_string(),
                insert_text: "@staged".to_string(),
                detail: "Staged git diff".to_string(),
                context_ref: ContextRef::GitDiff { staged: true },
                est_tokens: 300,
            },
            IndexedItem {
                kind: MentionKind::Special,
                label: "@errors".to_string(),
                insert_text: "@errors".to_string(),
                detail: "Latest verifier/compiler errors".to_string(),
                context_ref: ContextRef::LastVerifierErrors,
                est_tokens: 300,
            },
            IndexedItem {
                kind: MentionKind::Special,
                label: "@git".to_string(),
                insert_text: "@git".to_string(),
                detail: "Recent git commits".to_string(),
                context_ref: ContextRef::GitLog { count: 10 },
                est_tokens: 250,
            },
        ];

        let mut folders: Vec<(String, PathBuf)> = Vec::new();
        let mut files: Vec<(String, PathBuf, PathBuf, u64)> = Vec::new();
        walk_workspace(root, root, 0, 5, &mut folders, &mut files, 400);
        folders.sort_by(|a, b| a.0.cmp(&b.0));
        files.sort_by(|a, b| a.0.cmp(&b.0));

        for (rel, path) in folders {
            let label = format!("{rel}/");
            items.push(IndexedItem {
                kind: MentionKind::Folder,
                label: label.clone(),
                insert_text: format!("@{label}"),
                detail: "folder".to_string(),
                context_ref: ContextRef::Folder { path },
                est_tokens: 900,
            });
        }

        let mut symbol_count = 0usize;
        const MAX_SYMBOLS: usize = 500;
        for (rel, rel_path, abs_path, byte_len) in files {
            let est_tokens = byte_len.div_ceil(4).max(1);
            items.push(IndexedItem {
                kind: MentionKind::File,
                label: rel.clone(),
                insert_text: format!("@{rel}"),
                detail: format!("~{}t", compact_tok(est_tokens)),
                context_ref: ContextRef::File {
                    path: rel_path.clone(),
                    line_range: None,
                },
                est_tokens,
            });

            if symbol_count < MAX_SYMBOLS
                && byte_len <= 128_000
                && let Ok(src) = std::fs::read_to_string(&abs_path)
            {
                let syms = extract_outline(&abs_path, &src);
                for sym in syms {
                    if symbol_count >= MAX_SYMBOLS {
                        break;
                    }
                    let span_lines = sym.end_line.saturating_sub(sym.start_line) + 1;
                    let sym_tok = (span_lines as u64).saturating_mul(10).max(20);
                    let label = format!("{rel}#{}", sym.name);
                    items.push(IndexedItem {
                        kind: MentionKind::Symbol,
                        label: label.clone(),
                        insert_text: format!("@{label}"),
                        detail: format!("{} L{}-{}", sym.kind, sym.start_line, sym.end_line),
                        context_ref: ContextRef::Symbol {
                            path: rel_path.clone(),
                            name: sym.name,
                        },
                        est_tokens: sym_tok,
                    });
                    symbol_count += 1;
                }
            }
        }

        Self { items }
    }
}

fn walk_workspace(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    folders: &mut Vec<(String, PathBuf)>,
    files: &mut Vec<(String, PathBuf, PathBuf, u64)>,
    max_entries: usize,
) {
    if depth > max_depth || files.len() + folders.len() >= max_entries {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut sorted: Vec<_> = entries.flatten().collect();
    sorted.sort_by_key(|e| e.file_name());
    for entry in sorted {
        if files.len() + folders.len() >= max_entries {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if DEFAULT_IGNORED_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                folders.push((rel_str, rel.to_path_buf()));
            }
            walk_workspace(
                root,
                &path,
                depth + 1,
                max_depth,
                folders,
                files,
                max_entries,
            );
        } else if path.is_file()
            && !is_sensitive_path(&path)
            && let Ok(rel) = path.strip_prefix(root)
        {
            let byte_len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            files.push((rel_str, rel.to_path_buf(), path, byte_len));
        }
    }
}

fn compact_tok(n: u64) -> String {
    if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Deterministic fuzzy matcher: prefix > path/word boundary > substring > subsequence.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let c = candidate.to_ascii_lowercase();
    if c == q {
        return Some(1_000);
    }
    if c.starts_with(&q) {
        return Some(800 - (c.len().saturating_sub(q.len()) as i32).min(200));
    }
    if let Some(pos) = c.find(&q) {
        let is_boundary = pos == 0
            || matches!(
                c.as_bytes()[pos - 1],
                b'/' | b'_' | b'-' | b'.' | b'#' | b' '
            );
        let base = if is_boundary { 600 } else { 400 };
        return Some(base - (pos as i32).min(150));
    }

    // Subsequence match fallback.
    let mut qi = q.chars().peekable();
    let mut score = 150i32;
    let mut prev_match: Option<usize> = None;
    for (ci, ch) in c.chars().enumerate() {
        if qi.peek() == Some(&ch) {
            qi.next();
            if let Some(prev) = prev_match
                && ci == prev + 1
            {
                score += 12;
            }
            if ci == 0
                || matches!(
                    c.as_bytes().get(ci - 1),
                    Some(b'/' | b'_' | b'-' | b'.' | b'#' | b' ')
                )
            {
                score += 8;
            }
            prev_match = Some(ci);
        }
    }
    if qi.peek().is_none() {
        Some(score - (c.len() as i32).min(80))
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
    pub takes_arg: bool,
}

pub const SLASH_COMMAND_SPECS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "/plan",
        usage: "/plan",
        description: "Toggle Plan Mode (review plan before edits)",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/ext",
        usage: "/ext",
        description: "Browse, toggle & install modular extensions",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/sandbox",
        usage: "/sandbox [list|diff <id>|discard <id>|clean]",
        description: "List, inspect, or clean active experiment sandboxes",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/lsp",
        usage: "/lsp [status|restart|stop]",
        description: "Inspect, restart, or stop on-demand language servers",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/memory",
        usage: "/memory [list|add <rule>|delete <id>|clear|promote <id>]",
        description: "Inspect, add, delete, clear, or promote learned lessons",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/remember",
        usage: "/remember <slug> <instructions>",
        description: "Save a reusable procedural skill in .athena/skills/",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/steer",
        usage: "/steer <msg>",
        description: "Queue mid-run guidance for next step",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/steer!",
        usage: "/steer! <msg>",
        description: "Interrupt immediately and redirect agent",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/btw",
        usage: "/btw <question>",
        description: "Ask ephemeral side-question (no context pollution)",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/compact",
        usage: "/compact",
        description: "Compact session into structured checkpoint",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/resume",
        usage: "/resume [id]",
        description: "Switch session (with interactive picker)",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/diff",
        usage: "/diff",
        description: "Inspect uncommitted workspace diff",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/undo",
        usage: "/undo",
        description: "Rollback last changes / worktree",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/model",
        usage: "/model [role]",
        description: "View or switch active models",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/reload",
        usage: "/reload",
        description: "Hot-reload athena.toml",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/cost",
        usage: "/cost",
        description: "Detailed session token, cache & savings breakdown",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/copy",
        usage: "/copy [all|code]",
        description: "Copy last reply, full conversation, or last code block",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/export",
        usage: "/export [path]",
        description: "Save clean Markdown transcript to file",
        takes_arg: true,
    },
    SlashCommandSpec {
        name: "/mouse",
        usage: "/mouse",
        description: "Toggle mouse capture (Alt+M) for native drag-select",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/clear",
        usage: "/clear",
        description: "Start a fresh session",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/setup",
        usage: "/setup",
        description: "Configure API keys & providers",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/help",
        usage: "/help",
        description: "Show keybindings & commands",
        takes_arg: false,
    },
    SlashCommandSpec {
        name: "/exit",
        usage: "/exit",
        description: "Exit Athena",
        takes_arg: false,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupMode {
    SlashCommand,
    SlashArg { command: String },
    Mention { at_char_col: usize },
}

#[derive(Debug, Clone)]
pub struct PopupItem {
    pub icon: &'static str,
    pub primary: String,
    pub secondary: String,
    pub insert: String,
    pub mention: Option<(MentionKind, ContextRef, u64)>,
    pub execute_immediately: bool,
}

#[derive(Debug, Clone)]
pub struct PopupState {
    pub mode: PopupMode,
    pub items: Vec<PopupItem>,
    pub selected: usize,
}

impl PopupState {
    pub fn for_slash_command(query: &str) -> Self {
        let mut ranked: Vec<(i32, &SlashCommandSpec)> = SLASH_COMMAND_SPECS
            .iter()
            .filter_map(|spec| fuzzy_score(query, spec.name).map(|s| (s, spec)))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(b.1.name)));

        let items = ranked
            .into_iter()
            .map(|(_, spec)| PopupItem {
                icon: "/",
                primary: spec.usage.to_string(),
                secondary: spec.description.to_string(),
                insert: if spec.takes_arg {
                    format!("{} ", spec.name)
                } else {
                    spec.name.to_string()
                },
                mention: None,
                execute_immediately: !spec.takes_arg,
            })
            .collect();

        Self {
            mode: PopupMode::SlashCommand,
            items,
            selected: 0,
        }
    }

    pub fn for_slash_arg(
        command: &str,
        arg_query: &str,
        sessions: &[(String, String, String)],
    ) -> Self {
        let mut items = Vec::new();
        match command {
            "/resume" => {
                let mut ranked: Vec<(i32, &(String, String, String))> = sessions
                    .iter()
                    .filter_map(|s| {
                        let score_id = fuzzy_score(arg_query, &s.0);
                        let score_task = fuzzy_score(arg_query, &s.2);
                        score_id.max(score_task).map(|sc| (sc, s))
                    })
                    .collect();
                ranked.sort_by_key(|a| std::cmp::Reverse(a.0));
                for (_, (id, badge, task)) in ranked {
                    items.push(PopupItem {
                        icon: "↺",
                        primary: id.clone(),
                        secondary: format!("{badge} · {task}"),
                        insert: format!("/resume {id}"),
                        mention: None,
                        execute_immediately: true,
                    });
                }
            }
            "/model" => {
                let roles = [
                    ("coder", "Primary coding & synthesis model"),
                    ("scout", "Fast read-only repo investigator"),
                    ("escalate", "Heavy escalation model on thrashing"),
                    ("btw", "Optional side-question model"),
                    ("verify", "Optional verifier triage model"),
                    ("vision", "Optional image/PDF analysis model"),
                ];
                let mut ranked: Vec<(i32, (&str, &str))> = roles
                    .iter()
                    .copied()
                    .filter_map(|pair| fuzzy_score(arg_query, pair.0).map(|sc| (sc, pair)))
                    .collect();
                ranked.sort_by_key(|a| std::cmp::Reverse(a.0));
                for (_, (role, desc)) in ranked {
                    items.push(PopupItem {
                        icon: "◆",
                        primary: role.to_string(),
                        secondary: desc.to_string(),
                        insert: format!("/model {role} "),
                        mention: None,
                        execute_immediately: false,
                    });
                }
            }
            _ => {}
        }
        Self {
            mode: PopupMode::SlashArg {
                command: command.to_string(),
            },
            items,
            selected: 0,
        }
    }

    pub fn for_mention(at_char_col: usize, query: &str, index: &WorkspaceIndex) -> Self {
        let wants_symbol = query.contains('#');
        let mut ranked: Vec<(i32, &IndexedItem)> = index
            .items
            .iter()
            .filter_map(|item| {
                let base_score = if query.trim().is_empty() {
                    match item.kind {
                        MentionKind::Special => 300,
                        MentionKind::Folder => 200,
                        MentionKind::File => 100,
                        MentionKind::Symbol => 10,
                    }
                } else {
                    fuzzy_score(query, &item.label)?
                };
                let boost = if wants_symbol && item.kind == MentionKind::Symbol {
                    250
                } else if !wants_symbol && item.kind == MentionKind::Special {
                    40
                } else {
                    0
                };
                Some((base_score + boost, item))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));
        ranked.truncate(40);

        let items = ranked
            .into_iter()
            .map(|(_, it)| {
                let icon = match it.kind {
                    MentionKind::Special => "✦",
                    MentionKind::Folder => "📁",
                    MentionKind::File => "📄",
                    MentionKind::Symbol => "ƒ",
                };
                PopupItem {
                    icon,
                    primary: it.label.clone(),
                    secondary: it.detail.clone(),
                    insert: it.insert_text.clone(),
                    mention: Some((it.kind, it.context_ref.clone(), it.est_tokens)),
                    execute_immediately: false,
                }
            })
            .collect();

        Self {
            mode: PopupMode::Mention { at_char_col },
            items,
            selected: 0,
        }
    }

    pub fn move_up(&mut self) {
        if self.items.is_empty() {
            self.selected = 0;
        } else if self.selected == 0 {
            self.selected = self.items.len() - 1;
        } else {
            self.selected -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.items.is_empty() {
            self.selected = 0;
        } else {
            self.selected = (self.selected + 1) % self.items.len();
        }
    }

    pub fn selected_item(&self) -> Option<&PopupItem> {
        self.items.get(self.selected)
    }

    /// Returns `(start_offset, slice)` of up to `max_rows` items centered around `selected`.
    pub fn visible_window(&self, max_rows: usize) -> (usize, &[PopupItem]) {
        if self.items.is_empty() || max_rows == 0 {
            return (0, &[]);
        }
        let total = self.items.len();
        let half = max_rows / 2;
        let start = self
            .selected
            .saturating_sub(half)
            .min(total.saturating_sub(max_rows));
        let end = (start + max_rows).min(total);
        (start, &self.items[start..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn fuzzy_score_ranks_prefix_boundary_substring_subsequence() {
        let p = fuzzy_score("app", "app.ts").expect("prefix");
        let b = fuzzy_score("app", "src/app.ts").expect("boundary");
        let s = fuzzy_score("app", "myapproute.ts").expect("substring");
        let q = fuzzy_score("apts", "src/app.ts").expect("subsequence");
        assert!(p > b, "{p} > {b}");
        assert!(b > s, "{b} > {s}");
        assert!(s > q, "{s} > {q}");
        assert!(fuzzy_score("zzz", "src/app.ts").is_none());
    }

    #[test]
    fn slash_command_and_arg_completion_work() {
        let popup = PopupState::for_slash_command("/st");
        let names: Vec<&str> = popup.items.iter().map(|i| i.primary.as_str()).collect();
        assert!(names.contains(&"/steer <msg>"), "got: {names:?}");
        assert!(names.contains(&"/steer! <msg>"), "got: {names:?}");

        let sessions = vec![
            ("chat-1".into(), "○ paused".into(), "Fix auth".into()),
            ("chat-2".into(), "✓ done".into(), "Add tests".into()),
        ];
        let res_popup = PopupState::for_slash_arg("/resume", "test", &sessions);
        assert_eq!(res_popup.items.len(), 1);
        assert_eq!(res_popup.items[0].primary, "chat-2");

        let model_popup = PopupState::for_slash_arg("/model", "sc", &[]);
        assert_eq!(model_popup.items[0].primary, "scout");
    }

    #[test]
    fn workspace_index_excludes_secrets_and_vendor_and_indexes_symbols() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        fs::create_dir_all(dir.path().join("node_modules/pkg")).expect("mkdir nm");
        fs::write(dir.path().join(".env"), "SECRET=123\n").expect("write .env");
        fs::write(dir.path().join("node_modules/pkg/index.js"), "x").expect("write nm");
        fs::write(
            dir.path().join("src/store.ts"),
            "export function recordClick(id: string) { return id; }\n",
        )
        .expect("write store.ts");

        let index = WorkspaceIndex::scan(dir.path());
        assert!(!index.items.iter().any(|i| i.label.contains(".env")));
        assert!(!index.items.iter().any(|i| i.label.contains("node_modules")));

        let all = PopupState::for_mention(0, "", &index);
        assert!(all.items.iter().any(|i| i.primary == "@diff"));
        assert!(all.items.iter().any(|i| i.primary == "@errors"));
        assert!(all.items.iter().any(|i| i.primary == "src/"));
        assert!(all.items.iter().any(|i| i.primary == "src/store.ts"));

        let sym = PopupState::for_mention(0, "#record", &index);
        assert!(!sym.items.is_empty());
        assert!(
            sym.items[0].primary.contains("recordClick"),
            "got: {:?}",
            sym.items
        );
    }
}
