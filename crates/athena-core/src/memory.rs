use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use athena_providers::{ChatRequest, ProviderAdapter, ProviderEvent};
use athena_types::{LessonEntry, LessonScope, LessonsFile, Message};
use chrono::Utc;
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::CoreError;

/// Hard budget for injected lessons so prompt cost stays tightly bounded.
pub const MAX_INJECTED_LESSONS: usize = 5;
pub const MAX_INJECTED_LESSON_TOKENS: usize = 400;

/// Human-editable, auditable lesson store persisted in TOML:
/// - Project: `<workspace>/.athena/memory/lessons.toml`
/// - Global: `~/.config/athena/memory/lessons.toml`
pub struct LessonStore;

impl LessonStore {
    pub fn project_path(workspace_root: &Path) -> PathBuf {
        workspace_root
            .join(".athena")
            .join("memory")
            .join("lessons.toml")
    }

    pub fn global_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Some(PathBuf::from(xdg).join("athena/memory/lessons.toml"));
        }
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .map(|h| PathBuf::from(h).join(".config/athena/memory/lessons.toml"))
    }

    pub fn load_project(workspace_root: &Path) -> LessonsFile {
        load_toml_file(&Self::project_path(workspace_root))
    }

    pub fn load_global() -> LessonsFile {
        Self::global_path()
            .map(|p| load_toml_file(&p))
            .unwrap_or_default()
    }

    pub fn load_all(workspace_root: &Path) -> Vec<LessonEntry> {
        let mut all = Self::load_project(workspace_root).lessons;
        for mut g in Self::load_global().lessons {
            g.scope = LessonScope::Global;
            if !all.iter().any(|l| l.id == g.id) {
                all.push(g);
            }
        }
        all
    }

    pub fn save_project(workspace_root: &Path, file: &LessonsFile) -> Result<(), CoreError> {
        save_toml_file(&Self::project_path(workspace_root), file)
    }

    pub fn save_global(file: &LessonsFile) -> Result<(), CoreError> {
        let Some(path) = Self::global_path() else {
            return Err(CoreError::Backend(
                "could not determine global config path".into(),
            ));
        };
        save_toml_file(&path, file)
    }

    pub fn add_lesson(
        workspace_root: &Path,
        scope: LessonScope,
        rule: impl Into<String>,
        triggers: Vec<String>,
        evidence: impl Into<String>,
    ) -> Result<LessonEntry, CoreError> {
        let id = format!("les-{}", &Uuid::new_v4().simple().to_string()[..4]);
        let entry = LessonEntry {
            id,
            scope,
            triggers: triggers
                .into_iter()
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
                .collect(),
            rule: rule.into().trim().to_string(),
            evidence: evidence.into().trim().to_string(),
            confidence: 0.8,
            times_applied: 0,
            last_used: None,
        };
        match scope {
            LessonScope::Project => {
                let mut file = Self::load_project(workspace_root);
                file.lessons.push(entry.clone());
                Self::save_project(workspace_root, &file)?;
            }
            LessonScope::Global => {
                let mut file = Self::load_global();
                file.lessons.push(entry.clone());
                Self::save_global(&file)?;
            }
        }
        Ok(entry)
    }

    pub fn delete_lesson(workspace_root: &Path, id: &str) -> Result<bool, CoreError> {
        let mut proj = Self::load_project(workspace_root);
        let before = proj.lessons.len();
        proj.lessons.retain(|l| l.id != id);
        if proj.lessons.len() != before {
            Self::save_project(workspace_root, &proj)?;
            return Ok(true);
        }

        if let Some(gpath) = Self::global_path() {
            let mut global = load_toml_file(&gpath);
            let before_g = global.lessons.len();
            global.lessons.retain(|l| l.id != id);
            if global.lessons.len() != before_g {
                save_toml_file(&gpath, &global)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn clear_project(workspace_root: &Path) -> Result<usize, CoreError> {
        let proj = Self::load_project(workspace_root);
        let count = proj.lessons.len();
        if count > 0 {
            Self::save_project(workspace_root, &LessonsFile::default())?;
        }
        Ok(count)
    }

    pub fn promote_to_global(
        workspace_root: &Path,
        id: &str,
    ) -> Result<Option<LessonEntry>, CoreError> {
        let mut proj = Self::load_project(workspace_root);
        let Some(pos) = proj.lessons.iter().position(|l| l.id == id) else {
            return Ok(None);
        };
        let mut entry = proj.lessons.remove(pos);
        entry.scope = LessonScope::Global;
        Self::save_project(workspace_root, &proj)?;

        let mut global = Self::load_global();
        global.lessons.retain(|l| l.id != id);
        global.lessons.push(entry.clone());
        Self::save_global(&global)?;
        Ok(Some(entry))
    }
}

fn load_toml_file(path: &Path) -> LessonsFile {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return LessonsFile::default();
    };
    toml::from_str(&raw).unwrap_or_default()
}

fn save_toml_file(path: &Path, file: &LessonsFile) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = toml::to_string_pretty(file)
        .map_err(|e| CoreError::Backend(format!("failed to serialize lessons TOML: {e}")))?;
    std::fs::write(path, body)?;
    Ok(())
}

/// Applies confidence decay to unused lessons, boosts applied lessons, and prunes `< 0.25`.
pub fn decay_and_prune(file: &mut LessonsFile, applied_ids: &[String]) {
    let applied: BTreeSet<&str> = applied_ids.iter().map(String::as_str).collect();
    let now = Utc::now();
    for lesson in &mut file.lessons {
        if applied.contains(lesson.id.as_str()) {
            lesson.times_applied = lesson.times_applied.saturating_add(1);
            lesson.last_used = Some(now);
            lesson.confidence = (lesson.confidence + 0.05).min(1.0);
        } else {
            lesson.confidence *= 0.92;
        }
    }
    file.lessons.retain(|l| l.confidence >= 0.25);
}

/// Selects at most `MAX_INJECTED_LESSONS` (5) lessons fitting within `MAX_INJECTED_LESSON_TOKENS`
/// (400 est. tokens, `chars / 4`), ranked by `trigger_hits * confidence` against the prompt
/// and detected workspace manifests.
pub fn select_relevant_lessons(
    lessons: &[LessonEntry],
    prompt: &str,
    workspace_root: &Path,
) -> Vec<LessonEntry> {
    if lessons.is_empty() {
        return Vec::new();
    }
    let mut terms: BTreeSet<String> = prompt
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|s| s.len() >= 2)
        .map(String::from)
        .collect();

    if workspace_root.join("Cargo.toml").exists() {
        terms.extend(["rust", "cargo", "crate"].into_iter().map(String::from));
    }
    if workspace_root.join("package.json").exists() {
        terms.extend(
            ["ts", "typescript", "js", "node", "npm", "vitest"]
                .into_iter()
                .map(String::from),
        );
    }
    if workspace_root.join("pyproject.toml").exists()
        || workspace_root.join("requirements.txt").exists()
    {
        terms.extend(["python", "pytest", "pip"].into_iter().map(String::from));
    }
    if workspace_root.join("go.mod").exists() {
        terms.extend(["go", "golang"].into_iter().map(String::from));
    }

    let prompt_lower = prompt.to_lowercase();
    let mut scored: Vec<(f32, &LessonEntry)> = lessons
        .iter()
        .filter(|l| l.confidence >= 0.25 && !l.rule.trim().is_empty())
        .map(|lesson| {
            let hits = if lesson.triggers.is_empty() {
                0.5_f32
            } else {
                lesson
                    .triggers
                    .iter()
                    .filter(|t| {
                        let tl = t.to_lowercase();
                        terms.contains(&tl) || prompt_lower.contains(&tl)
                    })
                    .count() as f32
            };
            (hits * lesson.confidence, lesson)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.1.confidence
                    .partial_cmp(&a.1.confidence)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let max_chars = MAX_INJECTED_LESSON_TOKENS * 4;
    let mut used_chars = 0usize;
    let mut selected = Vec::new();
    for (_score, lesson) in scored {
        if selected.len() >= MAX_INJECTED_LESSONS {
            break;
        }
        let line_len = format!("- [{}] {}\n", lesson.id, lesson.rule).len();
        if !selected.is_empty() && used_chars + line_len > max_chars {
            break;
        }
        if used_chars + line_len > max_chars {
            continue;
        }
        used_chars += line_len;
        selected.push(lesson.clone());
    }
    selected
}

/// Formats selected lessons as a compact Markdown section for inclusion in the turn packet.
pub fn format_lessons_section(lessons: &[LessonEntry]) -> String {
    if lessons.is_empty() {
        return String::new();
    }
    let mut out = String::from("### Learned Project Lessons\n");
    for lesson in lessons {
        out.push_str(&format!("- [{}] {}\n", lesson.id, lesson.rule));
    }
    out
}

/// Extracts concise reusable lessons after repair/escalation runs.
pub struct LessonExtractor;

impl LessonExtractor {
    /// Parses up to 2 lessons from a JSON array (optionally fenced in markdown).
    pub fn parse_extracted_lessons(raw: &str) -> Vec<LessonEntry> {
        let trimmed = raw.trim();
        let json_slice = if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
            if start <= end {
                &trimmed[start..=end]
            } else {
                return Vec::new();
            }
        } else {
            return Vec::new();
        };

        #[derive(serde::Deserialize)]
        struct RawLesson {
            rule: String,
            #[serde(default)]
            triggers: Vec<String>,
            #[serde(default)]
            evidence: String,
        }

        let parsed: Vec<RawLesson> = match serde_json::from_str(json_slice) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };

        parsed
            .into_iter()
            .filter(|l| !l.rule.trim().is_empty())
            .take(2)
            .map(|l| LessonEntry {
                id: format!("les-{}", &Uuid::new_v4().simple().to_string()[..4]),
                scope: LessonScope::Project,
                triggers: l
                    .triggers
                    .into_iter()
                    .map(|t| t.trim().to_lowercase())
                    .filter(|t| !t.is_empty())
                    .collect(),
                rule: l.rule.trim().to_string(),
                evidence: l.evidence.trim().to_string(),
                confidence: 0.8,
                times_applied: 0,
                last_used: None,
            })
            .collect()
    }

    /// Runs a tiny single-shot LLM call to extract at most 2 reusable lessons from a repair.
    pub async fn extract_post_repair(
        provider: &dyn ProviderAdapter,
        model: &str,
        failure_summary: &str,
        fix_summary: &str,
        cancel: CancellationToken,
    ) -> Result<Vec<LessonEntry>, CoreError> {
        let prompt = format!(
            "Extract at most 2 concise, reusable engineering lessons that would prevent this repair cycle in future runs.\n\
Respond ONLY with a JSON array of objects: [{{\"rule\":\"...\",\"triggers\":[\"kw\"],\"evidence\":\"...\"}}]. Return [] if no generalizable lesson exists.\n\n\
## Failure\n{failure_summary}\n\n## Resolution\n{fix_summary}"
        );
        let req = ChatRequest {
            model: model.to_string(),
            messages: vec![
                Message::system("You distill concise engineering rules into strict JSON arrays."),
                Message::user_text(prompt),
            ],
            tools: Vec::new(),
            max_tokens: Some(400),
            temperature: Some(0.0),
            prompt_cache_align: false,
        };
        let mut stream = provider.stream_chat(req, cancel).await?;
        let mut buf = String::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(ProviderEvent::TextDelta(t)) => buf.push_str(&t),
                Ok(ProviderEvent::Done { .. }) => break,
                Ok(_) => {}
                Err(e) => return Err(CoreError::Provider(e)),
            }
        }
        Ok(Self::parse_extracted_lessons(&buf))
    }
}

/// Writes a crystallized procedural skill to `.athena/skills/learned-<slug>/SKILL.md`.
pub fn crystallize_learned_skill(
    workspace_root: &Path,
    slug: &str,
    instructions: &str,
) -> Result<PathBuf, CoreError> {
    let clean_slug: String = slug
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    if clean_slug.is_empty() {
        return Err(CoreError::Backend(
            "skill slug must contain at least one alphanumeric character".into(),
        ));
    }
    let dir_name = if clean_slug.starts_with("learned-") {
        clean_slug.clone()
    } else {
        format!("learned-{clean_slug}")
    };
    let skill_dir = workspace_root
        .join(".athena")
        .join("skills")
        .join(&dir_name);
    std::fs::create_dir_all(&skill_dir)?;

    let first_line = instructions
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("User-saved procedural skill");
    let desc: String = first_line.chars().take(160).collect();
    let desc_escaped = desc.replace('"', "'");

    let content = format!(
        "---\nname: {dir_name}\ndescription: \"{desc_escaped}\"\ntags: [learned, {clean_slug}]\n---\n\n# {dir_name}\n\n{}\n",
        instructions.trim()
    );
    let path = skill_dir.join("SKILL.md");
    std::fs::write(&path, content)?;
    Ok(path)
}
