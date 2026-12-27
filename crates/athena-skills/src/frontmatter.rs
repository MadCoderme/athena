use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Lightweight YAML frontmatter extracted strictly from the leading `--- ... ---` block
/// of a markdown skill or rule file (avoids reading full `SKILL.md` bodies at startup).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub globs: Vec<String>,
    pub always_apply: Option<bool>,
}

const MAX_FRONTMATTER_LINES: usize = 80;

/// Reads ONLY the YAML frontmatter header from `path`, stopping immediately at the closing `---`.
/// If the file does not start with `---`, returns `Frontmatter::default()` without reading the body.
pub fn parse_frontmatter_file(path: &Path) -> Frontmatter {
    let Ok(file) = File::open(path) else {
        return Frontmatter::default();
    };
    let mut reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut buf = String::new();

    match reader.read_line(&mut buf) {
        Ok(0) | Err(_) => return Frontmatter::default(),
        Ok(_) => {
            if buf.trim() != "---" {
                return Frontmatter::default();
            }
        }
    }

    for _ in 0..MAX_FRONTMATTER_LINES {
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if buf.trim() == "---" {
                    break;
                }
                lines.push(buf.trim_end_matches(&['\r', '\n'][..]).to_string());
            }
        }
    }

    parse_frontmatter_lines(&lines)
}

/// Parses frontmatter from an in-memory markdown string.
pub fn parse_frontmatter_str(content: &str) -> Frontmatter {
    let mut iter = content.lines();
    let Some(first) = iter.next() else {
        return Frontmatter::default();
    };
    if first.trim() != "---" {
        return Frontmatter::default();
    }
    let mut lines = Vec::new();
    for line in iter.take(MAX_FRONTMATTER_LINES) {
        if line.trim() == "---" {
            break;
        }
        lines.push(line.to_string());
    }
    parse_frontmatter_lines(&lines)
}

/// Strips the leading YAML frontmatter block if present, returning the markdown body.
pub fn strip_frontmatter(content: &str) -> &str {
    let trimmed_start = content.strip_prefix('\u{feff}').unwrap_or(content);
    let Some(rest) = trimmed_start
        .strip_prefix("---\r\n")
        .or_else(|| trimmed_start.strip_prefix("---\n"))
    else {
        return content;
    };
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        if line.trim() == "---" {
            return &rest[offset..];
        }
    }
    content
}

fn parse_frontmatter_lines(lines: &[String]) -> Frontmatter {
    let mut fm = Frontmatter::default();
    let mut in_globs_list = false;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if in_globs_list && let Some(item) = trimmed.strip_prefix('-') {
            let cleaned = unquote(item.trim());
            if !cleaned.is_empty() {
                fm.globs.push(cleaned);
            }
            continue;
        }
        in_globs_list = false;

        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().to_lowercase();
        let val = raw_val.trim();

        match key.as_str() {
            "name" => {
                let s = unquote(val);
                if !s.is_empty() {
                    fm.name = Some(s);
                }
            }
            "description" => {
                let s = unquote(val);
                if !s.is_empty() {
                    fm.description = Some(truncate_chars(&s, 200));
                }
            }
            "alwaysapply" | "always_apply" => {
                fm.always_apply = match val.to_lowercase().as_str() {
                    "true" | "yes" => Some(true),
                    "false" | "no" => Some(false),
                    _ => None,
                };
            }
            "globs" | "applyto" | "apply_to" => {
                if val.is_empty() {
                    in_globs_list = true;
                } else if val.starts_with('[') && val.ends_with(']') {
                    let inner = &val[1..val.len() - 1];
                    for part in inner.split(',') {
                        let cleaned = unquote(part.trim());
                        if !cleaned.is_empty() {
                            fm.globs.push(cleaned);
                        }
                    }
                } else {
                    let unwrapped = unquote(val);
                    for part in unwrapped.split(',') {
                        let cleaned = unquote(part.trim());
                        if !cleaned.is_empty() {
                            fm.globs.push(cleaned);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fm
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].trim().to_string()
    } else {
        t.to_string()
    }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        format!(
            "{}...",
            s.chars()
                .take(max_chars.saturating_sub(3))
                .collect::<String>()
        )
    }
}
