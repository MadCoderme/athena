pub mod backend;
pub mod blobs;
pub mod compaction;
pub mod context;
pub mod context_resolver;
pub mod events;
pub mod graph;
pub mod hitl;
pub mod loop_runner;
pub mod memory;
pub mod minify;
pub mod self_heal;
pub mod session;
pub mod swarm;
pub mod tool_groups;
pub mod turn_control;
pub mod verifier;

use thiserror::Error;

pub use backend::{BackendToolRuntime, ExecutionBackend, GitWorktreeBackend, LocalBackend};
pub use blobs::{BatchEntry, BlobHandle, BlobStore};
pub use compaction::{
    CheckpointMetadata, CompactionOutcome, aggressive_compact_for_413, compact_session_history,
    estimate_messages_tokens, format_checkpoint_markdown, should_compact,
};
pub use context::{
    ContextState, ContextStrategy, DefaultContextStrategy, read_handoff_packet,
    write_handoff_packet,
};
pub use context_resolver::{ContextResolver, ResolvedContext, format_resolved_contexts};
pub use events::{ChannelEventSink, CollectingEventSink, EventSink, NullEventSink};
pub use graph::{BtwResult, RunResult, WorkflowEngine};
pub use hitl::{
    AutoPolicyHandler, BashClassification, InteractionHandler, SessionAllowlist,
    classify_bash_command, classify_browser_tool_risk, classify_tool_risk,
};
pub use loop_runner::{
    DELEGATE_SCOUT_TOOL_NAME, SCOUT_ALLOWED_TOOLS, SCOUT_MAX_OUTPUT_TOKENS, SCOUT_MAX_STEPS,
    ScoutDelegateConfig, clear_session_read_cache,
};
pub use memory::{
    LessonExtractor, LessonStore, MAX_INJECTED_LESSON_TOKENS, MAX_INJECTED_LESSONS,
    crystallize_learned_skill, decay_and_prune, format_lessons_section, select_relevant_lessons,
};
pub use minify::minify_tool_output;
pub use self_heal::{
    HealDiagnosis, SelfHealController, VerifierFailureClass, classify_verifier_failure,
};
pub use session::SessionStore;
pub use swarm::{
    SharedSwarmBudget, SwarmContext, SwarmMapResult, SwarmOrchestrator, SwarmRaceResult,
    WorkerOutcome, validate_disjoint_ownership,
};
pub use tool_groups::{
    LOAD_TOOLS_TOOL_NAME, ToolGroupState, estimate_tool_schema_tokens, load_tools_tool_def,
    preactivate_groups_for_input,
};
pub use turn_control::{SteerKind, TurnControl, TurnHandle};
pub use verifier::{
    ALREADY_VERIFIED_MARKER, AutoVerifierHook, TurnVerificationTracker, VerifierHook,
    VerifierResult, canonical_verify_keys, canonical_verify_keys_in_workspace,
    compute_error_signature,
};

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("path escape blocked: {0}")]
    PathEscape(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("tool error: {0}")]
    Tool(#[from] athena_tools::ToolError),
    #[error("skill error: {0}")]
    Skill(#[from] athena_skills::SkillError),
    #[error("provider error: {0}")]
    Provider(#[from] athena_providers::ProviderError),
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("backend error: {0}")]
    Backend(String),
    #[error("configuration error: {0}")]
    Config(#[from] athena_types::ConfigError),
}

impl CoreError {
    /// Returns a crisp human-readable error message with actionable tips for provider errors.
    pub fn format_clean(&self) -> String {
        match self {
            Self::Provider(p) => p.format_clean(),
            other => other.to_string(),
        }
    }
}
