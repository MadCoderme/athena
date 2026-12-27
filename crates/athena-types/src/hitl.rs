use serde::{Deserialize, Serialize};

/// Risk classification tier controlling HITL permission gating.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    /// Read-only, always auto-allowed.
    Tier0,
    /// File mutations & safe detected verifiers (configurable via `[hitl].write_policy`).
    Tier1,
    /// Arbitrary shell commands, `install_skill`, or skill script execution (always confirm unless session-allowlisted).
    Tier2,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PermissionRequest {
    pub tool_name: String,
    pub tier: RiskTier,
    pub action_summary: String,
    pub session_pattern: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "decision", content = "value", rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    AllowSessionPattern(String),
    Deny,
    DenyWithReason(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserQuestion {
    pub question: String,
    pub options: Vec<String>,
    pub allow_freeform: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserAnswer {
    pub selected_index: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "decision", content = "feedback", rename_all = "snake_case")]
pub enum PlanDecision {
    Approve,
    EditInEditor,
    Revise(String),
    Cancel,
}
