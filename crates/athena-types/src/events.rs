use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::BackendKind;
use crate::swarm::SwarmWorkerStatus;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub workspace: String,
    pub backend: BackendKind,
    pub task: String,
    pub status: Option<RunStatus>,
    pub snapshot_id: Option<String>,
    pub usage: SessionUsage,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    Scout,
    Coder,
    Escalate,
    Verify,
    Vision,
    Btw,
}

impl ModelRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scout => "scout",
            Self::Coder => "coder",
            Self::Escalate => "escalate",
            Self::Verify => "verify",
            Self::Vision => "vision",
            Self::Btw => "btw",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum GraphNode {
    Triage,
    Scout,
    Code,
    Verify,
    Repair,
    Escalate,
    Done,
}

impl GraphNode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Scout => "scout",
            Self::Code => "code",
            Self::Verify => "verify",
            Self::Repair => "repair",
            Self::Escalate => "escalate",
            Self::Done => "done",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BudgetKind {
    StepLimit,
    CostLimit,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Succeeded,
    BudgetExceeded,
    LimitReached,
    MaxCyclesExceeded,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallSummary {
    pub call_id: String,
    pub name: String,
    pub args_preview: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
}

impl TokenUsage {
    pub fn total_input(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    pub fn add_assign(&mut self, other: &TokenUsage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cost_usd += other.cost_usd;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionUsage {
    pub total: TokenUsage,
    pub baseline_cost_usd: f64,
    pub by_role: Vec<(ModelRole, TokenUsage)>,
}

impl SessionUsage {
    pub fn record(&mut self, role: ModelRole, usage: &TokenUsage, baseline_cost_delta: f64) {
        self.total.add_assign(usage);
        self.baseline_cost_usd += baseline_cost_delta;
        if let Some((_, entry)) = self.by_role.iter_mut().find(|(r, _)| *r == role) {
            entry.add_assign(usage);
        } else {
            self.by_role.push((role, *usage));
        }
    }

    pub fn cache_hit_pct(&self) -> f64 {
        let total_in = self.total.total_input();
        if total_in == 0 {
            0.0
        } else {
            (self.total.cache_read as f64 / total_in as f64) * 100.0
        }
    }

    pub fn est_saved_pct(&self) -> f64 {
        if self.baseline_cost_usd <= 0.0 {
            return 0.0;
        }
        let saved =
            ((self.baseline_cost_usd - self.total.cost_usd) / self.baseline_cost_usd) * 100.0;
        saved.clamp(0.0, 100.0)
    }
}

/// Typed event stream emitted by `athena-core` to CLI, tests, and future desktop GUI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    SessionStarted {
        session_id: String,
        workspace: String,
        backend: BackendKind,
    },
    GraphNodeEntered {
        node: GraphNode,
        role: ModelRole,
        model: String,
    },
    TokenDelta {
        role: ModelRole,
        text: String,
        is_thinking: bool,
    },
    ToolBatchStarted {
        calls: Vec<ToolCallSummary>,
        parallel: bool,
    },
    ToolCompleted {
        call_id: String,
        name: String,
        duration_ms: u64,
        truncated_chars: usize,
        ok: bool,
        summary: String,
    },
    DiffProposed {
        path: String,
        unified_diff: String,
        added: usize,
        removed: usize,
    },
    VerifierFinished {
        command: String,
        passed: bool,
        error_signature: Option<String>,
        minified_output: String,
    },
    EscalationTriggered {
        reason: String,
        from_role: ModelRole,
        to_role: ModelRole,
    },
    ProviderRetry {
        role: ModelRole,
        model: String,
        status: Option<u16>,
        delay_ms: u64,
        attempt: u8,
        max_attempts: u8,
        reason: String,
    },
    StepTiming {
        role: ModelRole,
        model: String,
        ttft_ms: u64,
        total_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
        cached_tokens: u64,
    },
    UsageUpdated {
        usage: SessionUsage,
        est_saved_pct: f64,
    },
    ContextCompacted {
        before_tokens: u64,
        after_tokens: u64,
        checkpoint_path: String,
    },
    UserSteered {
        message: String,
    },
    BtwAnswered {
        question: String,
        answer: String,
        usage: TokenUsage,
    },
    BudgetReached {
        kind: BudgetKind,
        current: String,
        limit: String,
    },
    SwarmStarted {
        topology: String,
        worker_ids: Vec<String>,
    },
    SwarmWorkerUpdated {
        worker_id: String,
        label: String,
        status: SwarmWorkerStatus,
        step: usize,
        max_steps: usize,
        tokens: u64,
        cost_usd: f64,
        elapsed_ms: u64,
    },
    SwarmMerged {
        conflicts: Vec<String>,
        passed: bool,
        summary: String,
    },
    ToolGroupsLoaded {
        groups: Vec<String>,
        #[serde(default)]
        tool_count: usize,
        schema_tokens_added: usize,
    },
    RunCompleted {
        status: RunStatus,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_duration_ms: Option<u64>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_agent_events_round_trip_json() {
        let mut usage = SessionUsage::default();
        usage.record(
            ModelRole::Coder,
            &TokenUsage {
                input: 1000,
                output: 500,
                cache_read: 4000,
                cache_write: 200,
                cost_usd: 0.02,
            },
            0.10,
        );
        let events = vec![
            AgentEvent::SessionStarted {
                session_id: "sess-1".into(),
                workspace: "/tmp/repo".into(),
                backend: BackendKind::Local,
            },
            AgentEvent::GraphNodeEntered {
                node: GraphNode::Scout,
                role: ModelRole::Scout,
                model: "qwen2.5-coder:3b".into(),
            },
            AgentEvent::TokenDelta {
                role: ModelRole::Coder,
                text: "Hello".into(),
                is_thinking: false,
            },
            AgentEvent::ToolBatchStarted {
                calls: vec![ToolCallSummary {
                    call_id: "call_1".into(),
                    name: "read_file".into(),
                    args_preview: "src/main.rs".into(),
                    read_only: true,
                }],
                parallel: true,
            },
            AgentEvent::ToolCompleted {
                call_id: "call_1".into(),
                name: "read_file".into(),
                duration_ms: 4,
                truncated_chars: 0,
                ok: true,
                summary: "42 lines".into(),
            },
            AgentEvent::DiffProposed {
                path: "src/main.rs".into(),
                unified_diff: "@@ -1 +1 @@\n-a\n+b\n".into(),
                added: 1,
                removed: 1,
            },
            AgentEvent::VerifierFinished {
                command: "cargo test".into(),
                passed: true,
                error_signature: None,
                minified_output: "ok".into(),
            },
            AgentEvent::EscalationTriggered {
                reason: "repeated signature".into(),
                from_role: ModelRole::Coder,
                to_role: ModelRole::Escalate,
            },
            AgentEvent::ProviderRetry {
                role: ModelRole::Coder,
                model: "claude-sonnet-4-6".into(),
                status: Some(429),
                delay_ms: 3000,
                attempt: 2,
                max_attempts: 3,
                reason: "rate limited".into(),
            },
            AgentEvent::StepTiming {
                role: ModelRole::Coder,
                model: "claude-sonnet-4-6".into(),
                ttft_ms: 1200,
                total_ms: 6800,
                input_tokens: 3420,
                output_tokens: 230,
                cached_tokens: 2810,
            },
            AgentEvent::UsageUpdated {
                est_saved_pct: usage.est_saved_pct(),
                usage,
            },
            AgentEvent::ContextCompacted {
                before_tokens: 150_000,
                after_tokens: 12_000,
                checkpoint_path: ".athena/sessions/s1/checkpoint.md".into(),
            },
            AgentEvent::UserSteered {
                message: "use vitest instead".into(),
            },
            AgentEvent::BtwAnswered {
                question: "Why under /api?".into(),
                answer: "Matches reverse-proxy prefix.".into(),
                usage: TokenUsage {
                    input: 400,
                    output: 30,
                    cache_read: 350,
                    cache_write: 0,
                    cost_usd: 0.001,
                },
            },
            AgentEvent::BudgetReached {
                kind: BudgetKind::StepLimit,
                current: "30".into(),
                limit: "30".into(),
            },
            AgentEvent::SwarmStarted {
                topology: "map".into(),
                worker_ids: vec!["w1".into(), "w2".into()],
            },
            AgentEvent::SwarmWorkerUpdated {
                worker_id: "w1".into(),
                label: "routes".into(),
                status: SwarmWorkerStatus::Running,
                step: 4,
                max_steps: 15,
                tokens: 1200,
                cost_usd: 0.012,
                elapsed_ms: 4200,
            },
            AgentEvent::SwarmMerged {
                conflicts: vec![],
                passed: true,
                summary: "Merged 2 workers cleanly.".into(),
            },
            AgentEvent::ToolGroupsLoaded {
                groups: vec!["lsp".into()],
                tool_count: 4,
                schema_tokens_added: 380,
            },
            AgentEvent::RunCompleted {
                status: RunStatus::Succeeded,
                summary: "done".into(),
                active_duration_ms: Some(1234),
            },
        ];

        for event in events {
            let json = serde_json::to_string(&event).expect("serialize event");
            let back: AgentEvent = serde_json::from_str(&json).expect("deserialize event");
            assert_eq!(event, back);
        }
    }
}
