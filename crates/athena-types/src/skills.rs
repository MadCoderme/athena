use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Determines how and when a unified skill or project rule enters the prompt window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SkillScope {
    /// Always injected in the immutable pinned prefix (e.g., root AGENTS.md, CLAUDE.md).
    Always,
    /// Auto-loaded lazily when touching files under this directory (nested AGENTS.md).
    NearestDir(PathBuf),
    /// Auto-loaded lazily when reading or editing files matching any glob pattern.
    Glob(Vec<String>),
    /// Progressive disclosure: metadata ONLY at init; full body loaded via `activate_skill`.
    OnDemand,
}

/// Source specification format normalized into `SkillMeta`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkillSourceFormat {
    AgentSkillMd,
    AgentsMd,
    ClaudeMd,
    CursorMdc,
    CopilotInstructions,
    GeminiMd,
}

impl SkillSourceFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgentSkillMd => "SKILL.md",
            Self::AgentsMd => "AGENTS.md",
            Self::ClaudeMd => "CLAUDE.md",
            Self::CursorMdc => "cursor.mdc",
            Self::CopilotInstructions => "copilot-instructions",
            Self::GeminiMd => "GEMINI.md",
        }
    }
}

/// Metadata for a locally discovered rule or skill. For `OnDemand` skills, only the
/// YAML frontmatter is parsed at session initialization — never the full markdown body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillMeta {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub scope: SkillScope,
    pub format: SkillSourceFormat,
    pub root_dir: PathBuf,
    pub body_path: PathBuf,
    pub has_scripts: bool,
    pub has_references: bool,
    pub source_repo: Option<String>,
    pub commit_sha: Option<String>,
}

/// Compact metadata record written to `.athena-meta.json` after installing a remote skill.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledSkillMeta {
    pub id: String,
    pub name: String,
    pub source_repo: String,
    pub skill_path: String,
    pub commit_sha: String,
    pub trusted: bool,
    pub installed_at: DateTime<Utc>,
}

/// Candidate returned by `search_skills` registries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillSearchCandidate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub repo: String,
    pub skill_path: String,
    pub trusted: bool,
    pub has_scripts: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SkillRiskLevel {
    Low,
    Medium,
    High,
}

impl SkillRiskLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillScanFinding {
    pub file: String,
    pub line: Option<usize>,
    pub rule: String,
    pub detail: String,
}

/// Trust card presented to the user (or future GUI) before committing an installed skill.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillTrustCard {
    pub id: String,
    pub name: String,
    pub source_repo: String,
    pub skill_path: String,
    pub commit_sha: String,
    pub trusted: bool,
    pub risk_level: SkillRiskLevel,
    pub bundled_files: Vec<String>,
    pub has_scripts: bool,
    pub findings: Vec<SkillScanFinding>,
}
