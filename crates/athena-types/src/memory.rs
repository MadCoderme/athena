use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Scope for an auditable improvement lesson.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LessonScope {
    #[default]
    Project,
    Global,
}

/// An auditable, human-editable lesson stored in `.athena/memory/lessons.toml`
/// or `~/.config/athena/memory/lessons.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LessonEntry {
    pub id: String,
    #[serde(default)]
    pub scope: LessonScope,
    #[serde(default)]
    pub triggers: Vec<String>,
    pub rule: String,
    #[serde(default)]
    pub evidence: String,
    #[serde(default = "default_confidence")]
    pub confidence: f32,
    #[serde(default)]
    pub times_applied: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<DateTime<Utc>>,
}

fn default_confidence() -> f32 {
    0.8
}

/// TOML container for persisted lessons.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LessonsFile {
    #[serde(default)]
    pub lessons: Vec<LessonEntry>,
}

/// A single completed run record stored in SQLite `run_telemetry`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunTelemetryRecord {
    pub session_id: String,
    pub task_hash: String,
    pub language: String,
    pub provider: String,
    pub model: String,
    pub role: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
    pub repair_cycles: usize,
    pub escalated: bool,
    pub passed: bool,
    pub duration_ms: u64,
    pub created_at: DateTime<Utc>,
}

/// Aggregated routing statistics grouped by `(language, model)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoutingStatRow {
    pub language: String,
    pub model: String,
    pub runs: u64,
    pub pass_rate: f64,
    pub avg_cost_usd: f64,
    pub avg_duration_ms: u64,
    pub avg_repair_cycles: f64,
    pub cache_hit_pct: f64,
}
