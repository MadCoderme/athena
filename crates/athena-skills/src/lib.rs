pub mod discovery;
pub mod frontmatter;
pub mod installer;
pub mod registry;
pub mod scanner;
pub mod trigger;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use athena_types::{SkillMeta, SkillScope, SkillsConfig};
use thiserror::Error;

pub use discovery::{
    default_user_skill_roots, discover_local, format_pinned_skills_section, glob_matches,
    match_scoped_rules, read_installed_meta, slugify,
};
pub use frontmatter::{
    Frontmatter, parse_frontmatter_file, parse_frontmatter_str, strip_frontmatter,
};
pub use installer::{StagedSkill, remove_installed_skill};
pub use registry::{DefaultSkillRegistry, DownloadedSkill, SkillRegistry};
pub use scanner::SkillSecurityScanner;
pub use trigger::{
    SkillTriggerDecision, SkillTriggerEngine, detect_verifier_error_domain,
    find_covering_local_skill,
};

#[derive(Debug, Error)]
pub enum SkillError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("registry error: {0}")]
    Registry(String),
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("skill not found: {0}")]
    NotFound(String),
}

/// Manages locally discovered skills/rules and progressive-disclosure activation
/// for a single session.
#[derive(Debug, Clone, Default)]
pub struct SkillManager {
    pub workspace_root: PathBuf,
    pub skills: Vec<SkillMeta>,
    attached_scoped_ids: BTreeSet<String>,
}

impl SkillManager {
    /// Performs local-only discovery (zero network calls) using the configured options.
    pub fn discover(workspace_root: &Path, cfg: &SkillsConfig) -> Self {
        let user_roots = default_user_skill_roots();
        Self::discover_with_roots(workspace_root, &user_roots, cfg.auto_discover_project_rules)
    }

    pub fn discover_with_roots(
        workspace_root: &Path,
        user_roots: &[PathBuf],
        auto_discover_project_rules: bool,
    ) -> Self {
        let skills = discover_local(workspace_root, user_roots, auto_discover_project_rules);
        Self {
            workspace_root: workspace_root.to_path_buf(),
            skills,
            attached_scoped_ids: BTreeSet::new(),
        }
    }

    pub fn pinned_prefix_section(&self) -> String {
        format_pinned_skills_section(&self.skills)
    }

    /// Registers a newly installed skill into the active session catalog.
    pub fn register_skill(&mut self, meta: SkillMeta) {
        self.skills.retain(|s| s.id != meta.id);
        self.skills.push(meta);
    }

    /// Stage 2/3 progressive disclosure: loads full `SKILL.md` body and lists available
    /// `references/` and `scripts/` files (never executes scripts automatically).
    pub fn activate_skill(
        &self,
        id: &str,
        include_reference: Option<&str>,
    ) -> Result<String, SkillError> {
        let clean = slugify(id);
        let skill = self
            .skills
            .iter()
            .find(|s| s.id == clean || s.name.eq_ignore_ascii_case(id))
            .ok_or_else(|| SkillError::NotFound(format!("skill `{id}` is not installed")))?;

        let raw = std::fs::read_to_string(&skill.body_path)?;
        let body = strip_frontmatter(&raw).trim();
        let mut out = format!(
            "## Skill: {} (`{}`)\nSource: {}\n\n{body}\n",
            skill.name,
            skill.id,
            skill.source_repo.as_deref().unwrap_or("local")
        );

        let refs = list_subdir_files(&skill.root_dir.join("references"));
        if !refs.is_empty() {
            out.push_str("\n### Available References\n");
            for r in &refs {
                out.push_str(&format!("- `references/{r}`\n"));
            }
        }
        let scripts = list_subdir_files(&skill.root_dir.join("scripts"));
        if !scripts.is_empty() {
            out.push_str("\n### Available Scripts (NOT executed automatically)\n");
            for sc in &scripts {
                out.push_str(&format!("- `scripts/{sc}`\n"));
            }
        }

        if let Some(ref_name) = include_reference.filter(|r| !r.trim().is_empty()) {
            let trimmed = ref_name
                .trim()
                .strip_prefix("references/")
                .unwrap_or(ref_name.trim());
            if trimmed.contains("..") || trimmed.starts_with('/') {
                return Err(SkillError::InvalidPath(format!(
                    "invalid reference path `{ref_name}`"
                )));
            }
            let ref_path = skill.root_dir.join("references").join(trimmed);
            if ref_path.is_file() {
                let ref_content = std::fs::read_to_string(&ref_path)?;
                out.push_str(&format!("\n### Reference: {trimmed}\n{ref_content}\n"));
            } else {
                out.push_str(&format!("\n[Reference `{ref_name}` not found]\n"));
            }
        }

        Ok(out)
    }

    /// Lazily collects any matching `Scope::Glob` or `Scope::NearestDir` rules when
    /// the agent touches `rel_path`. Each scoped rule is returned at most once per session.
    pub fn take_matching_scoped_rules(&mut self, rel_path: &str) -> Vec<(String, String)> {
        let matched: Vec<SkillMeta> =
            match_scoped_rules(&self.skills, rel_path, &self.attached_scoped_ids)
                .into_iter()
                .cloned()
                .collect();
        let mut out = Vec::new();
        for s in matched {
            self.attached_scoped_ids.insert(s.id.clone());
            if let Ok(raw) = std::fs::read_to_string(&s.body_path) {
                let body = strip_frontmatter(&raw).trim().to_string();
                if !body.is_empty() {
                    let scope_label = match &s.scope {
                        SkillScope::NearestDir(d) => format!("dir:{}", d.display()),
                        SkillScope::Glob(globs) => format!("glob:{}", globs.join(",")),
                        _ => "rule".to_string(),
                    };
                    out.push((format!("{} [{scope_label}]", s.name), body));
                }
            }
        }
        out
    }

    /// Returns the install target directory for `"project"` or `"global"` scope.
    pub fn install_target_dir(&self, scope: &str) -> Result<PathBuf, SkillError> {
        match scope.to_lowercase().as_str() {
            "project" => Ok(self.workspace_root.join(".athena").join("skills")),
            "global" => {
                let roots = default_user_skill_roots();
                roots.into_iter().next().ok_or_else(|| {
                    SkillError::InvalidPath("cannot resolve HOME for global skills".into())
                })
            }
            other => Err(SkillError::InvalidPath(format!(
                "invalid install scope `{other}` (expected `project` or `global`)"
            ))),
        }
    }
}

fn list_subdir_files(dir: &Path) -> Vec<String> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .collect();
    files.sort();
    files
}
