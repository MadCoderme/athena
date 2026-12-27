use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use athena_types::{InstalledSkillMeta, SkillMeta, SkillScope, SkillSourceFormat};
use ignore::WalkBuilder;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::frontmatter::{parse_frontmatter_file, strip_frontmatter, truncate_chars};

const MAX_ALWAYS_RULE_CHARS: usize = 6_000;
const MAX_TOTAL_ALWAYS_CHARS: usize = 16_000;

/// Scans local project rules and installed skill directories with zero network calls.
/// Deduplicates symlinks and identical content hashes, preferring `AGENTS.md` and
/// `.athena/skills/` when duplicates exist.
pub fn discover_local(
    workspace_root: &Path,
    user_global_roots: &[PathBuf],
    auto_discover_project_rules: bool,
) -> Vec<SkillMeta> {
    let mut skills = Vec::new();
    let mut seen_paths = BTreeSet::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_hashes = BTreeSet::new();

    if auto_discover_project_rules {
        discover_project_rules(
            workspace_root,
            &mut skills,
            &mut seen_paths,
            &mut seen_ids,
            &mut seen_hashes,
        );
    }

    // Project-local skill roots (priority order: .athena/skills first).
    let project_skill_roots = [
        workspace_root.join(".athena").join("skills"),
        workspace_root.join(".agents").join("skills"),
        workspace_root.join(".claude").join("skills"),
        workspace_root.join(".codex").join("skills"),
        workspace_root.join(".cursor").join("skills"),
    ];
    for root in project_skill_roots {
        discover_skill_dir(
            &root,
            &mut skills,
            &mut seen_paths,
            &mut seen_ids,
            &mut seen_hashes,
        );
    }

    for root in user_global_roots {
        discover_skill_dir(
            root,
            &mut skills,
            &mut seen_paths,
            &mut seen_ids,
            &mut seen_hashes,
        );
    }

    skills
}

/// Returns default user-global skill directories (`~/.config/athena/skills`, `~/.agents/skills`).
pub fn default_user_skill_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        roots.push(PathBuf::from(xdg).join("athena").join("skills"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        roots.push(
            PathBuf::from(&home)
                .join(".config")
                .join("athena")
                .join("skills"),
        );
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        roots.push(PathBuf::from(home).join(".agents").join("skills"));
    }
    roots
}

fn discover_project_rules(
    workspace_root: &Path,
    out: &mut Vec<SkillMeta>,
    seen_paths: &mut BTreeSet<PathBuf>,
    seen_ids: &mut BTreeSet<String>,
    seen_hashes: &mut BTreeSet<String>,
) {
    // 1. Root always-on rule files (AGENTS.md preferred first).
    let root_candidates: &[(&str, &str, SkillSourceFormat)] = &[
        ("AGENTS.md", "agents-md", SkillSourceFormat::AgentsMd),
        ("CLAUDE.md", "claude-md", SkillSourceFormat::ClaudeMd),
        ("GEMINI.md", "gemini-md", SkillSourceFormat::GeminiMd),
        (".cursorrules", "cursorrules", SkillSourceFormat::CursorMdc),
        (
            ".github/copilot-instructions.md",
            "copilot-instructions",
            SkillSourceFormat::CopilotInstructions,
        ),
    ];
    for (rel, id, fmt) in root_candidates {
        let p = workspace_root.join(rel);
        if p.is_file() {
            push_rule_if_unique(
                &p,
                (*id).to_string(),
                (*id).to_string(),
                SkillScope::Always,
                *fmt,
                workspace_root.to_path_buf(),
                out,
                seen_paths,
                seen_ids,
                seen_hashes,
            );
        }
    }

    // 2. Nested AGENTS.md files (lazy NearestDir scoping).
    let walker = WalkBuilder::new(workspace_root)
        .hidden(true)
        .max_depth(Some(5))
        .build();
    for entry in walker.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.file_name().and_then(|n| n.to_str()) == Some("AGENTS.md") {
            let parent = path.parent().unwrap_or(workspace_root);
            if parent == workspace_root {
                continue;
            }
            let rel_dir = parent
                .strip_prefix(workspace_root)
                .unwrap_or(parent)
                .to_path_buf();
            let id = format!("agents-{}", slugify(&rel_dir.to_string_lossy()));
            push_rule_if_unique(
                path,
                id,
                format!("AGENTS.md ({})", rel_dir.display()),
                SkillScope::NearestDir(rel_dir),
                SkillSourceFormat::AgentsMd,
                parent.to_path_buf(),
                out,
                seen_paths,
                seen_ids,
                seen_hashes,
            );
        }
    }

    // 3. `.claude/rules/*.md` (always or glob scoped).
    scan_rule_dir(
        &workspace_root.join(".claude").join("rules"),
        &["md"],
        SkillSourceFormat::ClaudeMd,
        "claude-rule",
        out,
        seen_paths,
        seen_ids,
        seen_hashes,
    );

    // 4. `.cursor/rules/*.mdc` (glob or always scoped).
    scan_rule_dir(
        &workspace_root.join(".cursor").join("rules"),
        &["mdc", "md"],
        SkillSourceFormat::CursorMdc,
        "cursor-rule",
        out,
        seen_paths,
        seen_ids,
        seen_hashes,
    );

    // 5. `.github/instructions/*.instructions.md` (glob or always scoped).
    let gh_dir = workspace_root.join(".github").join("instructions");
    if gh_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&gh_dir)
    {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".instructions.md"))
            })
            .collect();
        files.sort();
        for p in files {
            let stem = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("instruction")
                .trim_end_matches(".instructions.md");
            let fm = parse_frontmatter_file(&p);
            let scope = if !fm.globs.is_empty() {
                SkillScope::Glob(fm.globs)
            } else {
                SkillScope::Always
            };
            push_rule_if_unique(
                &p,
                format!("gh-{}", slugify(stem)),
                fm.name.unwrap_or_else(|| stem.to_string()),
                scope,
                SkillSourceFormat::CopilotInstructions,
                gh_dir.clone(),
                out,
                seen_paths,
                seen_ids,
                seen_hashes,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_rule_dir(
    dir: &Path,
    exts: &[&str],
    format: SkillSourceFormat,
    prefix: &str,
    out: &mut Vec<SkillMeta>,
    seen_paths: &mut BTreeSet<PathBuf>,
    seen_ids: &mut BTreeSet<String>,
    seen_hashes: &mut BTreeSet<String>,
) {
    if !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| exts.contains(&e))
        })
        .collect();
    files.sort();
    for p in files {
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("rule")
            .to_string();
        let fm = parse_frontmatter_file(&p);
        let scope = if fm.always_apply == Some(true) || fm.globs.is_empty() {
            SkillScope::Always
        } else {
            SkillScope::Glob(fm.globs)
        };
        let mut meta_desc = fm.description.unwrap_or_else(|| format!("{stem} rule"));
        if meta_desc.len() > 200 {
            meta_desc = truncate_chars(&meta_desc, 200);
        }
        let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
        if !seen_paths.insert(canon) {
            continue;
        }
        if let Some(hash) = file_sha256(&p)
            && !seen_hashes.insert(hash)
        {
            continue;
        }
        let id = format!("{prefix}-{}", slugify(&stem));
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        out.push(SkillMeta {
            id,
            name: fm.name.unwrap_or(stem),
            description: meta_desc,
            tags: fm.tags,
            scope,
            format,
            root_dir: dir.to_path_buf(),
            body_path: p,
            has_scripts: false,
            has_references: false,
            source_repo: None,
            commit_sha: None,
        });
    }
}

fn discover_skill_dir(
    skills_root: &Path,
    out: &mut Vec<SkillMeta>,
    seen_paths: &mut BTreeSet<PathBuf>,
    seen_ids: &mut BTreeSet<String>,
    seen_hashes: &mut BTreeSet<String>,
) {
    if !skills_root.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(skills_root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    for dir in dirs {
        let skill_md = dir.join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let canon = skill_md.canonicalize().unwrap_or_else(|_| skill_md.clone());
        if !seen_paths.insert(canon) {
            continue;
        }
        // Only parse leading YAML frontmatter metadata at startup — never read body text!
        let fm = parse_frontmatter_file(&skill_md);
        let dir_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill")
            .to_string();
        let name = fm.name.unwrap_or_else(|| dir_name.clone());
        let id = slugify(&name);
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        if let Some(hash) = file_sha256(&skill_md)
            && !seen_hashes.insert(hash)
        {
            continue;
        }
        let description = fm
            .description
            .unwrap_or_else(|| format!("On-demand skill `{name}`."));

        let (source_repo, commit_sha) = read_installed_meta(&dir)
            .map(|m| (Some(m.source_repo), Some(m.commit_sha)))
            .unwrap_or((None, None));

        out.push(SkillMeta {
            id,
            name,
            description: truncate_chars(&description, 200),
            tags: fm.tags,
            scope: SkillScope::OnDemand,
            format: SkillSourceFormat::AgentSkillMd,
            has_scripts: dir.join("scripts").is_dir(),
            has_references: dir.join("references").is_dir(),
            root_dir: dir,
            body_path: skill_md,
            source_repo,
            commit_sha,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_rule_if_unique(
    path: &Path,
    id: String,
    name: String,
    scope: SkillScope,
    format: SkillSourceFormat,
    root_dir: PathBuf,
    out: &mut Vec<SkillMeta>,
    seen_paths: &mut BTreeSet<PathBuf>,
    seen_ids: &mut BTreeSet<String>,
    seen_hashes: &mut BTreeSet<String>,
) {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !seen_paths.insert(canon) {
        return;
    }
    if let Some(hash) = file_sha256(path)
        && !seen_hashes.insert(hash)
    {
        return;
    }
    if !seen_ids.insert(id.clone()) {
        return;
    }
    out.push(SkillMeta {
        id,
        name: name.clone(),
        description: format!("Project rule ({})", format.as_str()),
        tags: Vec::new(),
        scope,
        format,
        root_dir,
        body_path: path.to_path_buf(),
        has_scripts: false,
        has_references: false,
        source_repo: None,
        commit_sha: None,
    });
}

/// Formats the immutable pinned skills section injected into session `prefix.md`:
/// - Full content (capped safely) of `SkillScope::Always` project rules.
/// - Metadata-only catalog (`- <id>: <description>`) for `SkillScope::OnDemand` skills.
///   Bodies of `OnDemand` skills are NEVER read or included here.
pub fn format_pinned_skills_section(skills: &[SkillMeta]) -> String {
    let mut out = String::new();
    let mut always_budget = MAX_TOTAL_ALWAYS_CHARS;

    let mut always_rules = String::new();
    for s in skills {
        if s.scope != SkillScope::Always {
            continue;
        }
        if always_budget == 0 {
            break;
        }
        if let Ok(raw) = std::fs::read_to_string(&s.body_path) {
            let body = strip_frontmatter(&raw).trim();
            if body.is_empty() {
                continue;
            }
            let cap = MAX_ALWAYS_RULE_CHARS.min(always_budget);
            let clipped = truncate_chars(body, cap);
            always_budget = always_budget.saturating_sub(clipped.chars().count());
            always_rules.push_str(&format!(
                "\n### {} ({})\n{clipped}\n",
                s.name,
                s.format.as_str()
            ));
        }
    }
    if !always_rules.is_empty() {
        out.push_str("\n\n## Project Rules\n");
        out.push_str(&always_rules);
    }

    let on_demand: Vec<&SkillMeta> = skills
        .iter()
        .filter(|s| s.scope == SkillScope::OnDemand)
        .collect();
    if !on_demand.is_empty() {
        out.push_str("\n\n## Installed Skills Catalog\n");
        out.push_str("Call `activate_skill(id=...)` only when a skill matches the user task:\n");
        for s in on_demand {
            out.push_str(&format!("- {}: {}\n", s.id, s.description));
        }
    }

    out
}

/// Returns `Scope::Glob` and `Scope::NearestDir` rules matching a workspace-relative path
/// that have not already been attached in `already_attached`.
pub fn match_scoped_rules<'a>(
    skills: &'a [SkillMeta],
    rel_path: &str,
    already_attached: &BTreeSet<String>,
) -> Vec<&'a SkillMeta> {
    let norm = rel_path.replace('\\', "/");
    let norm = norm.strip_prefix("./").unwrap_or(&norm);
    let target = Path::new(norm);

    let mut matched = Vec::new();
    for s in skills {
        if already_attached.contains(&s.id) {
            continue;
        }
        match &s.scope {
            SkillScope::NearestDir(dir) => {
                let dir_norm = dir.to_string_lossy().replace('\\', "/");
                let dir_trim = dir_norm.trim_matches('/');
                if !dir_trim.is_empty()
                    && (norm == dir_trim || norm.starts_with(&format!("{dir_trim}/")))
                {
                    matched.push(s);
                }
            }
            SkillScope::Glob(patterns) => {
                if patterns.iter().any(|pat| glob_matches(pat, target, norm)) {
                    matched.push(s);
                }
            }
            SkillScope::Always | SkillScope::OnDemand => {}
        }
    }
    matched
}

/// Simple deterministic glob matcher supporting `**`, `*`, and `?`.
pub fn glob_matches(pattern: &str, _path: &Path, norm_path: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    let pat = pat.strip_prefix("./").unwrap_or(&pat);
    if pat.is_empty() {
        return false;
    }

    let mut regex_str = String::from("^");
    let chars: Vec<char> = pat.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    if i + 2 < chars.len() && chars[i + 2] == '/' {
                        regex_str.push_str("(?:.*/)?");
                        i += 3;
                    } else {
                        regex_str.push_str(".*");
                        i += 2;
                    }
                } else {
                    regex_str.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                regex_str.push_str("[^/]");
                i += 1;
            }
            c @ ('.' | '+' | '(' | ')' | '|' | '^' | '$' | '[' | ']' | '{' | '}' | '\\') => {
                regex_str.push('\\');
                regex_str.push(c);
                i += 1;
            }
            c => {
                regex_str.push(c);
                i += 1;
            }
        }
    }
    regex_str.push('$');
    Regex::new(&regex_str).is_ok_and(|re| re.is_match(norm_path))
}

pub fn read_installed_meta(skill_dir: &Path) -> Option<InstalledSkillMeta> {
    let p = skill_dir.join(".athena-meta.json");
    let text = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

fn file_sha256(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(format!("{:x}", hasher.finalize()))
}
