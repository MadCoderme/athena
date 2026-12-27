use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::events::ModelRole;

/// Configuration for deterministic, budget-capped parallel subagents and swarms.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SwarmConfig {
    pub enabled: bool,
    pub max_concurrency: usize,
    pub max_swarm_cost_usd: f64,
    pub default_worker_steps: usize,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_concurrency: 3,
            max_swarm_cost_usd: 2.00,
            default_worker_steps: 15,
        }
    }
}

fn default_worker_role() -> ModelRole {
    ModelRole::Coder
}

fn default_worker_steps() -> usize {
    15
}

fn default_worker_cost() -> f64 {
    0.75
}

/// Bounded specification for a single subagent worker inside a swarm topology.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubagentSpec {
    pub id: String,
    #[serde(default = "default_worker_role")]
    pub role: ModelRole,
    pub goal: String,
    #[serde(default)]
    pub owned_paths: Vec<PathBuf>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub isolated_sandbox: bool,
    #[serde(default = "default_worker_steps")]
    pub max_steps: usize,
    #[serde(default = "default_worker_cost")]
    pub max_cost_usd: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SwarmWorkerStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl SwarmWorkerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Pass,
    ActionableIssues,
}

impl ReviewVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::ActionableIssues => "actionable_issues",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewFinding {
    #[serde(default = "default_severity")]
    pub severity: String,
    #[serde(default)]
    pub file: Option<String>,
    pub detail: String,
}

fn default_severity() -> String {
    "medium".to_string()
}

/// Structured output returned by the fresh-context `review_diff` critic subagent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewReport {
    pub verdict: ReviewVerdict,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
}
