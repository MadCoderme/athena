use std::path::{Component, Path, PathBuf};

use athena_types::{InstalledSkillMeta, SkillMeta, SkillScope, SkillSourceFormat, SkillTrustCard};
use chrono::Utc;
use tempfile::TempDir;

use crate::SkillError;
use crate::discovery::slugify;
use crate::frontmatter::{parse_frontmatter_file, truncate_chars};
use crate::registry::DownloadedSkill;
use crate::scanner::SkillSecurityScanner;

/// Staged skill inside a temporary directory that is automatically deleted on drop or denial.
pub struct StagedSkill {
    temp_dir: TempDir,
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub source_repo: String,
    pub skill_path: String,
    pub commit_sha: String,
    pub trusted: bool,
    pub trust_card: SkillTrustCard,
}

impl StagedSkill {
    pub fn staging_path(&self) -> &Path {
        self.temp_dir.path()
    }

    /// Writes downloaded files into an isolated staging directory and runs
    /// `SkillSecurityScanner` before returning the `SkillTrustCard`.
    pub fn prepare(downloaded: DownloadedSkill) -> Result<Self, SkillError> {
        let temp_dir = TempDir::new()?;
        let mut bundled_files = Vec::new();
        let mut has_scripts = false;

        for (rel, content) in &downloaded.files {
            validate_rel_file(rel)?;
            let target = temp_dir.path().join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, content)?;
            if rel.starts_with("scripts/") {
                has_scripts = true;
            }
            bundled_files.push(rel.clone());
        }
        bundled_files.sort();

        let skill_md = temp_dir.path().join("SKILL.md");
        if !skill_md.is_file() {
            return Err(SkillError::NotFound(
                "downloaded skill archive is missing SKILL.md".to_string(),
            ));
        }

        let fm = parse_frontmatter_file(&skill_md);
        let fallback_name = Path::new(&downloaded.skill_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill")
            .to_string();
        let name = fm.name.unwrap_or(fallback_name);
        let id = slugify(&name);
        if id.is_empty() {
            return Err(SkillError::InvalidPath(format!(
                "invalid skill identifier derived from `{name}`"
            )));
        }
        let description = truncate_chars(
            &fm.description
                .unwrap_or_else(|| format!("Installed skill `{name}`")),
            200,
        );

        let (risk_level, findings) =
            SkillSecurityScanner::scan_dir(temp_dir.path(), downloaded.trusted, has_scripts);

        let trust_card = SkillTrustCard {
            id: id.clone(),
            name: name.clone(),
            source_repo: downloaded.repo.clone(),
            skill_path: downloaded.skill_path.clone(),
            commit_sha: downloaded.commit_sha.clone(),
            trusted: downloaded.trusted,
            risk_level,
            bundled_files,
            has_scripts,
            findings,
        };

        Ok(Self {
            temp_dir,
            id,
            name,
            description,
            tags: fm.tags,
            source_repo: downloaded.repo,
            skill_path: downloaded.skill_path,
            commit_sha: downloaded.commit_sha,
            trusted: downloaded.trusted,
            trust_card,
        })
    }

    /// Commits the staged skill atomically into `target_skills_root/<id>/` and writes
    /// `.athena-meta.json` with the pinned commit SHA.
    pub fn commit(self, target_skills_root: &Path) -> Result<SkillMeta, SkillError> {
        std::fs::create_dir_all(target_skills_root)?;
        let dest = target_skills_root.join(&self.id);
        let tmp_dest = target_skills_root.join(format!(".staging-{}", self.id));
        if tmp_dest.exists() {
            std::fs::remove_dir_all(&tmp_dest)?;
        }
        copy_dir_recursive(self.temp_dir.path(), &tmp_dest)?;

        let meta_record = InstalledSkillMeta {
            id: self.id.clone(),
            name: self.name.clone(),
            source_repo: self.source_repo.clone(),
            skill_path: self.skill_path.clone(),
            commit_sha: self.commit_sha.clone(),
            trusted: self.trusted,
            installed_at: Utc::now(),
        };
        let meta_json = serde_json::to_string_pretty(&meta_record)?;
        std::fs::write(tmp_dest.join(".athena-meta.json"), meta_json)?;

        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        std::fs::rename(&tmp_dest, &dest)?;

        let body_path = dest.join("SKILL.md");
        Ok(SkillMeta {
            id: self.id,
            name: self.name,
            description: self.description,
            tags: self.tags,
            scope: SkillScope::OnDemand,
            format: SkillSourceFormat::AgentSkillMd,
            has_scripts: dest.join("scripts").is_dir(),
            has_references: dest.join("references").is_dir(),
            root_dir: dest,
            body_path,
            source_repo: Some(self.source_repo),
            commit_sha: Some(self.commit_sha),
        })
    }

    /// Explicitly discards the staging directory (also happens automatically on drop).
    pub fn discard(self) -> PathBuf {
        let path = self.temp_dir.path().to_path_buf();
        drop(self);
        path
    }
}

/// Removes an installed skill by slug from the given skills root directories.
pub fn remove_installed_skill(id: &str, roots: &[PathBuf]) -> Result<Option<PathBuf>, SkillError> {
    let clean = slugify(id);
    if clean.is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(SkillError::InvalidPath(format!("invalid skill id `{id}`")));
    }
    for root in roots {
        let candidate = root.join(&clean);
        if candidate.is_dir() {
            std::fs::remove_dir_all(&candidate)?;
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn validate_rel_file(rel: &str) -> Result<(), SkillError> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(SkillError::InvalidPath(format!(
            "absolute path rejected in skill archive: `{rel}`"
        )));
    }
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(SkillError::InvalidPath(format!(
                "unsafe path component rejected in skill archive: `{rel}`"
            )));
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), SkillError> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
