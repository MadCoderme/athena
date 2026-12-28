use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Instant;

use athena_ext::HookRunner;
use athena_providers::{ChatRequest, PricingTable, ProviderAdapter, ProviderEvent};
use athena_skills::{SkillManager, SkillRegistry, StagedSkill};
use athena_tools::{ToolContext, ToolRegistry};
use athena_types::{
    AgentEvent, BudgetKind, ContentPart, GraphNode, Message, MessageRole, ModelRole,
    PermissionDecision, PermissionRequest, RiskTier, SessionUsage, SkillRemoteSearchPolicy,
    SkillScriptPolicy, SkillsConfig, SubagentSpec, TokenUsage, ToolCallSummary, ToolDefinition,
    ToolGroup, ToolsConfig, UserQuestion,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::CoreError;
use crate::blobs::{BatchEntry, BlobStore};
use crate::compaction::{
    CheckpointMetadata, aggressive_compact_for_413, compact_session_history, should_compact,
};
use crate::context::{ContextState, ContextStrategy};
use crate::events::EventSink;
use crate::hitl::{InteractionHandler, SessionAllowlist, classify_tool_risk};
use crate::session::SessionStore;
use crate::swarm::{SwarmContext, SwarmOrchestrator};
use crate::tool_groups::{LOAD_TOOLS_TOOL_NAME, ToolGroupState, load_tools_tool_def};
use crate::turn_control::TurnControl;
use crate::verifier::TurnVerificationTracker;

pub const DELEGATE_SCOUT_TOOL_NAME: &str = "delegate_scout";
pub const ACTIVATE_SKILL_TOOL_NAME: &str = "activate_skill";
pub const SEARCH_SKILLS_TOOL_NAME: &str = "search_skills";
pub const INSTALL_SKILL_TOOL_NAME: &str = "install_skill";
pub const SPAWN_SUBAGENT_TOOL_NAME: &str = "spawn_subagent";
pub const SWARM_MAP_TOOL_NAME: &str = "swarm_map";
pub const SWARM_RACE_TOOL_NAME: &str = "swarm_race";
pub const REVIEW_DIFF_TOOL_NAME: &str = "review_diff";

fn session_read_caches() -> &'static StdMutex<HashMap<String, athena_tools::SeenReadsMap>> {
    static MAP: OnceLock<StdMutex<HashMap<String, athena_tools::SeenReadsMap>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn get_session_read_cache(session_id: &str) -> athena_tools::SeenReadsMap {
    let mut guard = session_read_caches().lock().expect("read cache lock");
    Arc::clone(
        guard
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(StdMutex::new(HashMap::new()))),
    )
}

/// Clears cached cross-turn `read_file` signatures for a session (call on `/clear` or compaction).
pub fn clear_session_read_cache(session_id: &str) {
    if let Ok(guard) = session_read_caches().lock()
        && let Some(map) = guard.get(session_id)
        && let Ok(mut inner) = map.lock()
    {
        inner.clear();
    }
}

fn apply_small_tpm_caps(
    limit_opt: Option<u64>,
    eff_read_chars: &mut usize,
    eff_batch_chars: &mut usize,
    eff_req_tokens: &mut Option<u64>,
) {
    if let Some(lim) = limit_opt
        && lim > 0
        && lim <= 12_000
    {
        *eff_read_chars = (*eff_read_chars).min(3_500);
        *eff_batch_chars = (*eff_batch_chars).min(6_000);
        *eff_req_tokens = Some(eff_req_tokens.map_or(lim, |c| c.min(lim)));
    }
}

fn estimate_immutable_prefix_tokens(state: &ContextState, active_tools: &[ToolDefinition]) -> u64 {
    let sys_chars = state.system_prompt.len()
        + state.repo_map.as_deref().map_or(0, str::len)
        + state.task_spec.len();
    let tools_chars = crate::tool_groups::estimate_tool_schema_tokens(active_tools) * 4;
    ((sys_chars + tools_chars) as u64).div_ceil(4)
}
pub const SCOUT_ALLOWED_TOOLS: &[&str] = &[
    "list_dir",
    "search",
    "read_file",
    "ast_outline",
    "read_symbol",
    "git_status",
];
pub const SCOUT_MAX_STEPS: usize = 5;
pub const SCOUT_MAX_OUTPUT_TOKENS: u32 = 800;
pub const SCOUT_SYSTEM_PROMPT: &str = "You are a fast read-only codebase investigator. Answer ONLY the specific question asked with exact file paths, symbol names, relevant line numbers, and key code snippets. NEVER propose solutions, tutorials, or code edits.";

#[derive(Clone)]
pub struct ScoutDelegateConfig {
    pub provider: Arc<dyn ProviderAdapter>,
    pub model: String,
    pub temperature: Option<f32>,
    pub fallback: Option<(Arc<dyn ProviderAdapter>, String)>,
}

#[derive(Debug, Clone)]
pub enum NodeOutcome {
    Finished {
        final_text: String,
        tool_notes: Vec<String>,
    },
    BudgetExceeded {
        summary: String,
    },
    StepLimitReached {
        last_text: String,
        tool_notes: Vec<String>,
    },
    Cancelled,
}

pub struct NodeLoopParams<'a> {
    pub session_id: &'a str,
    pub node: GraphNode,
    pub role: ModelRole,
    pub model: &'a str,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub provider: Arc<dyn ProviderAdapter>,
    pub fallback: Option<(Arc<dyn ProviderAdapter>, String)>,
    pub pricing: &'a PricingTable,
    pub baseline_model: &'a str,
    pub tools: Arc<ToolRegistry>,
    pub read_only_only: bool,
    pub tool_allowlist: Option<&'a [&'a str]>,
    pub scout_delegate: Option<ScoutDelegateConfig>,
    pub tool_ctx: &'a ToolContext,
    pub context_strategy: &'a dyn ContextStrategy,
    pub blob_store: Option<&'a BlobStore>,
    pub max_inline_tool_chars: usize,
    pub max_inline_read_file_chars: usize,
    pub max_batch_tool_chars: usize,
    pub max_request_tokens: Option<u64>,
    pub context_window: u64,
    pub compaction_threshold_pct: u8,
    pub compaction_max_tokens: u64,
    pub keep_recent_turns: usize,
    pub checkpoint_meta: Option<&'a mut CheckpointMetadata>,
    pub skill_manager: Option<&'a AsyncMutex<SkillManager>>,
    pub skill_registry: Option<Arc<dyn SkillRegistry>>,
    pub skills_config: Option<&'a SkillsConfig>,
    pub interaction: Option<Arc<dyn InteractionHandler>>,
    pub allowlist: Option<&'a SessionAllowlist>,
    pub auto_allow_tier1: bool,
    pub state: &'a mut ContextState,
    pub prompt_cache_align: bool,
    pub block_duplicate_calls: bool,
    pub max_steps: usize,
    pub max_task_cost_usd: f64,
    pub usage: &'a mut SessionUsage,
    pub sink: Arc<dyn EventSink>,
    pub store: Option<&'a SessionStore>,
    pub cancel: CancellationToken,
    pub turn_control: Option<&'a mut TurnControl>,
    pub progress_notes: Option<&'a mut Vec<String>>,
    pub hitl_wait_ms: Option<&'a mut u64>,
    pub verification_tracker: Option<&'a mut TurnVerificationTracker>,
    pub hook_runner: Option<Arc<HookRunner>>,
    pub swarm_ctx: Option<Arc<SwarmContext>>,
    pub tools_config: Option<&'a ToolsConfig>,
    pub preactivated_groups: Vec<ToolGroup>,
}

fn delegate_scout_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: DELEGATE_SCOUT_TOOL_NAME.to_string(),
        description: "Delegate a focused, read-only codebase investigation question to the fast scout model. Do NOT call for empty/small workspaces (<15 files) or when the target file is already in conversation history.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "question": { "type": "string", "description": "Specific factual question to investigate in the codebase" },
                "path": { "type": "string", "description": "Optional workspace-relative subdirectory to focus on" }
            },
            "required": ["question"]
        }),
    }
}

fn activate_skill_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: ACTIVATE_SKILL_TOOL_NAME.to_string(),
        description: "Load the full instructions of an installed skill (and list available references/scripts). Never executes scripts automatically.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Installed skill slug from the catalog" },
                "include_reference": { "type": "string", "description": "Optional filename inside references/ to inline" }
            },
            "required": ["id"]
        }),
    }
}

fn search_skills_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: SEARCH_SKILLS_TOOL_NAME.to_string(),
        description: "Search trusted and community skill registries ONLY for specialized domain/framework/tooling tasks when no installed skill matches. Do NOT call for standard coding or CRUD tasks.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Short domain/framework search query" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 20, "description": "Max candidates (default 5)" }
            },
            "required": ["query"]
        }),
    }
}

fn install_skill_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: INSTALL_SKILL_TOOL_NAME.to_string(),
        description: "Fetch, security-scan, and request explicit user HITL approval to install a remote skill at a pinned Git commit SHA.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "repo": { "type": "string", "description": "Source repository (e.g. anthropics/skills)" },
                "skill_path": { "type": "string", "description": "Path to the skill directory within the repository" },
                "scope": { "type": "string", "enum": ["project", "global"], "description": "Install target scope (default project)" }
            },
            "required": ["repo", "skill_path"]
        }),
    }
}

fn spawn_subagent_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: SPAWN_SUBAGENT_TOOL_NAME.to_string(),
        description: "Delegate a narrow, focused subtask to a single fresh-context subagent worker and return its concise report.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Short worker identifier" },
                "goal": { "type": "string", "description": "Concrete task goal" },
                "role": { "type": "string", "enum": ["scout", "coder", "escalate", "verify"], "description": "Worker role (default coder)" },
                "owned_paths": { "type": "array", "items": { "type": "string" }, "description": "Optional workspace-relative write scope" },
                "allowed_tools": { "type": "array", "items": { "type": "string" }, "description": "Optional explicit tool allowlist" },
                "isolated_sandbox": { "type": "boolean", "description": "Run inside an isolated git worktree sandbox" },
                "max_steps": { "type": "integer", "minimum": 1, "maximum": 30 },
                "max_cost_usd": { "type": "number" }
            },
            "required": ["id", "goal"]
        }),
    }
}

fn swarm_map_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: SWARM_MAP_TOOL_NAME.to_string(),
        description: "Run parallel workers in isolated git worktrees over strictly disjoint `owned_paths`. Rejects overlapping paths before spawning; merges cleanly and runs the verifier before promoting.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "goal": { "type": "string" },
                            "role": { "type": "string", "enum": ["scout", "coder", "escalate"] },
                            "owned_paths": { "type": "array", "items": { "type": "string" } },
                            "max_steps": { "type": "integer" },
                            "max_cost_usd": { "type": "number" }
                        },
                        "required": ["id", "goal", "owned_paths"]
                    }
                }
            },
            "required": ["tasks"]
        }),
    }
}

fn swarm_race_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: SWARM_RACE_TOOL_NAME.to_string(),
        description: "Speculatively race N competing strategies in parallel isolated worktrees; promotes the first patch passing verification and cancels losing workers immediately.".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "goal": { "type": "string", "description": "Problem/bug to solve" },
                "strategies": { "type": "array", "items": { "type": "string" }, "description": "Distinct hypotheses/strategies to race in parallel" },
                "max_steps": { "type": "integer", "minimum": 1, "maximum": 30 }
            },
            "required": ["goal"]
        }),
    }
}

fn review_diff_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: REVIEW_DIFF_TOOL_NAME.to_string(),
        description: "Spawn a fresh-context read-only critic subagent to review the current diff against original requirements and verifier output (zero sunk-cost bias).".to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "requirements": { "type": "string", "description": "Original user requirements" },
                "diff": { "type": "string", "description": "Optional explicit unified diff (defaults to git diff)" },
                "verifier_output": { "type": "string", "description": "Actual verifier command output" }
            },
            "required": ["requirements"]
        }),
    }
}

fn is_orchestrator_read_only(name: &str) -> bool {
    matches!(
        name,
        DELEGATE_SCOUT_TOOL_NAME
            | ACTIVATE_SKILL_TOOL_NAME
            | SEARCH_SKILLS_TOOL_NAME
            | REVIEW_DIFF_TOOL_NAME
            | LOAD_TOOLS_TOOL_NAME
    )
}

#[derive(Debug, Clone)]
struct CollectedToolCall {
    id: String,
    name: String,
    args_raw: String,
}

/// Runs a single bounded node loop with hard budget/step guards, parallel read-only
/// tool batching, duplicate-call blocking, optional `429` fallback model retry, and
/// inline `delegate_scout` sub-agent execution.
pub async fn run_node_loop(params: NodeLoopParams<'_>) -> Result<NodeOutcome, CoreError> {
    let mut all_tool_defs = if params.read_only_only {
        params.tools.read_only_definitions()
    } else {
        params.tools.definitions()
    };
    if let Some(allow) = params.tool_allowlist {
        all_tool_defs.retain(|d| allow.contains(&d.name.as_str()));
    }
    if params.scout_delegate.is_some() && !params.read_only_only {
        all_tool_defs.push(delegate_scout_tool_def());
    }
    if params.skill_manager.is_some() && params.tool_allowlist.is_none() {
        all_tool_defs.push(activate_skill_tool_def());
    }
    if params.skill_registry.is_some() && !params.read_only_only {
        all_tool_defs.push(search_skills_tool_def());
        all_tool_defs.push(install_skill_tool_def());
    }
    if params.swarm_ctx.as_ref().is_some_and(|s| s.config.enabled)
        && !params.read_only_only
        && params.tool_allowlist.is_none()
    {
        all_tool_defs.push(spawn_subagent_tool_def());
        all_tool_defs.push(swarm_map_tool_def());
        all_tool_defs.push(swarm_race_tool_def());
        all_tool_defs.push(review_diff_tool_def());
    }

    let default_tools_cfg = ToolsConfig::default();
    let tools_cfg = params.tools_config.unwrap_or(&default_tools_cfg);
    let force_eager = params.tool_allowlist.is_some() || params.read_only_only;
    if tools_cfg.lazy_loading && !force_eager {
        all_tool_defs.push(load_tools_tool_def());
    }
    let mut group_state = ToolGroupState::new(all_tool_defs, tools_cfg, force_eager);
    if group_state.is_lazy() {
        if let Some(store) = params.store
            && let Ok(saved) = store.get_enabled_tool_groups(params.session_id)
        {
            let _ = group_state.activate_by_names(&saved);
        }
        if !params.preactivated_groups.is_empty() {
            let (added, tool_count, schema_tokens_added) =
                group_state.activate_groups(&params.preactivated_groups);
            if !added.is_empty() {
                if let Some(store) = params.store {
                    let _ = store.set_enabled_tool_groups(
                        params.session_id,
                        &group_state.enabled_group_names(),
                    );
                }
                params
                    .sink
                    .emit(AgentEvent::ToolGroupsLoaded {
                        groups: added.iter().map(ToolGroup::as_str).collect(),
                        tool_count,
                        schema_tokens_added,
                    })
                    .await;
            }
        }
    }

    let mut active_provider = Arc::clone(&params.provider);
    let mut active_model = params.model.to_string();
    let mut fallback_used = false;
    let mut seen_read_calls: HashSet<String> = HashSet::new();
    let mut last_text = String::new();
    let mut tool_notes: Vec<String> = Vec::new();
    let blob_store = params.blob_store;
    let mut checkpoint_meta = params.checkpoint_meta;
    let mut turn_control = params.turn_control;
    let mut progress_notes = params.progress_notes;
    let mut hitl_wait_ms = params.hitl_wait_ms;
    let mut verification_tracker = params.verification_tracker;
    let mut last_input_tokens: u64 = 0;
    let mut step = 0usize;
    let mut max_steps = params.max_steps;
    let mut max_cost = params.max_task_cost_usd;
    let allow_budget_prompts = params.node != GraphNode::Scout;
    let session_seen_reads = if params.role == ModelRole::Scout {
        Arc::new(StdMutex::new(HashMap::new()))
    } else {
        get_session_read_cache(params.session_id)
    };
    let active_tool_ctx = params
        .tool_ctx
        .clone()
        .with_seen_reads(Arc::clone(&session_seen_reads));
    let mut eff_max_inline_read_chars = params.max_inline_read_file_chars;
    let mut eff_max_batch_tool_chars = params.max_batch_tool_chars;
    let mut eff_max_request_tokens = params.max_request_tokens;
    apply_small_tpm_caps(
        params.max_request_tokens,
        &mut eff_max_inline_read_chars,
        &mut eff_max_batch_tool_chars,
        &mut eff_max_request_tokens,
    );
    let mut consecutive_413_compactions: u8 = 0;
    let mut mutation_count: usize = 0;
    let mut last_413_mutation_count: usize = 0;

    'steps: loop {
        if params.cancel.is_cancelled() {
            return Ok(NodeOutcome::Cancelled);
        }
        // Drain any queued mid-turn steering guidance before every LLM call.
        if let Some(tc) = turn_control.as_deref_mut() {
            for msg in tc.drain_steers() {
                emit_and_record_steer(
                    &msg,
                    params.session_id,
                    params.node,
                    params.state,
                    params.store,
                    &params.sink,
                )
                .await;
            }
        }
        // Hard code-enforced cost circuit-breaker before every LLM call.
        if params.usage.total.cost_usd >= max_cost {
            if !allow_budget_prompts {
                return Ok(NodeOutcome::BudgetExceeded {
                    summary: String::new(),
                });
            }
            let current = format!("${:.4}", params.usage.total.cost_usd);
            let limit = format!("${max_cost:.2}");
            params
                .sink
                .emit(AgentEvent::BudgetReached {
                    kind: BudgetKind::CostLimit,
                    current: current.clone(),
                    limit: limit.clone(),
                })
                .await;
            params.sink.flush().await;
            let should_continue = if let Some(handler) = &params.interaction {
                let w0 = Instant::now();
                let res = handler
                    .confirm_continue_budget(BudgetKind::CostLimit, &current, &limit)
                    .await;
                if let Some(acc) = hitl_wait_ms.as_deref_mut() {
                    *acc = acc.saturating_add(w0.elapsed().as_millis() as u64);
                }
                res.unwrap_or(false)
            } else {
                false
            };
            if should_continue {
                max_cost = (max_cost * 1.5).max(params.usage.total.cost_usd + 0.25);
            } else {
                let summary = run_limit_summary_call(
                    &active_provider,
                    &active_model,
                    params.fallback.as_ref(),
                    fallback_used,
                    params.role,
                    params.node,
                    params.session_id,
                    params.max_tokens,
                    params.temperature,
                    params.prompt_cache_align,
                    params.pricing,
                    params.baseline_model,
                    params.context_strategy,
                    params.state,
                    params.usage,
                    &params.sink,
                    params.store,
                    &params.cancel,
                    &last_text,
                )
                .await;
                return Ok(NodeOutcome::BudgetExceeded { summary });
            }
        }

        // High-water threshold compaction: only ever rewrite history when input tokens
        // cross `min(context_window * compaction_threshold_pct / 100, compaction_max_tokens)`.
        let effective_input_tokens = if last_input_tokens > 0 {
            last_input_tokens
        } else if step > 0 {
            crate::compaction::estimate_messages_tokens(&params.state.history)
        } else {
            0
        };
        if should_compact(
            effective_input_tokens,
            params.context_window,
            params.compaction_threshold_pct,
            params.compaction_max_tokens,
        ) && let Some(store_ref) = blob_store
        {
            let workspace_root = store_ref
                .dir()
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .unwrap_or_else(|| params.tool_ctx.runtime.root());
            let meta_snapshot =
                checkpoint_meta
                    .as_deref()
                    .cloned()
                    .unwrap_or_else(|| CheckpointMetadata {
                        original_goal: params.state.task_spec.clone(),
                        ..Default::default()
                    });
            if let Ok(outcome) = compact_session_history(
                workspace_root,
                params.session_id,
                &params.state.history,
                &meta_snapshot,
                params.keep_recent_turns,
                Some(last_input_tokens),
            ) {
                params.state.history = outcome.compacted_history;
                seen_read_calls.clear();
                active_tool_ctx.clear_all_file_read_sigs();
                if tools_cfg.prune_unused_on_compact && group_state.is_lazy() {
                    let pruned = group_state.prune_unused();
                    if !pruned.is_empty()
                        && let Some(store) = params.store
                    {
                        let _ = store.set_enabled_tool_groups(
                            params.session_id,
                            &group_state.enabled_group_names(),
                        );
                    }
                }
                params
                    .sink
                    .emit(AgentEvent::ContextCompacted {
                        before_tokens: outcome.before_tokens,
                        after_tokens: outcome.after_tokens,
                        checkpoint_path: outcome.checkpoint_path.display().to_string(),
                    })
                    .await;
                if let Some(ref hr) = params.hook_runner {
                    let _ = hr
                        .run_on_compact(workspace_root, outcome.before_tokens, outcome.after_tokens)
                        .await;
                }
            }
        }

        let mut messages = params.context_strategy.prepare_messages(params.state);
        let req_started = Instant::now();
        let mut assistant_text = String::new();
        let mut assistant_thinking = String::new();
        let mut calls_by_id: BTreeMap<String, CollectedToolCall> = BTreeMap::new();
        let mut call_order: Vec<String> = Vec::new();
        let mut turn_usage;
        let mut ttft_ms;
        let mut hard_interrupted_stream = false;
        let mut auto_compacted_413 = false;

        'attempt: loop {
            // Always construct the request INSIDE `'attempt` using the CURRENT `active_model`
            // so fallback retries never send the failed primary model name.
            let req = ChatRequest {
                model: active_model.clone(),
                messages: messages.clone(),
                tools: group_state.build_active_tool_defs(),
                max_tokens: params.max_tokens,
                temperature: params.temperature,
                prompt_cache_align: params.prompt_cache_align,
            };
            assistant_text.clear();
            assistant_thinking.clear();
            calls_by_id.clear();
            call_order.clear();
            turn_usage = TokenUsage::default();
            ttft_ms = None;

            let mut stream = match active_provider
                .stream_chat(req.clone(), params.cancel.clone())
                .await
            {
                Ok(s) => s,
                Err(athena_providers::ProviderError::RequestTooLarge {
                    ref model,
                    limit_tokens,
                    requested_tokens,
                    ..
                }) => {
                    apply_small_tpm_caps(
                        limit_tokens,
                        &mut eff_max_inline_read_chars,
                        &mut eff_max_batch_tool_chars,
                        &mut eff_max_request_tokens,
                    );
                    let m = if model.is_empty() {
                        &active_model
                    } else {
                        model
                    };
                    let active_defs = group_state.build_active_tool_defs();
                    let prefix_tok = estimate_immutable_prefix_tokens(params.state, &active_defs);
                    let prefix_exceeds = limit_tokens
                        .is_some_and(|lim| lim > 0 && prefix_tok > lim.saturating_mul(3) / 4);
                    if auto_compacted_413
                        || (consecutive_413_compactions >= 1
                            && mutation_count == last_413_mutation_count)
                        || prefix_exceeds
                    {
                        let lim_disp = limit_tokens
                            .map(|l| l.to_string())
                            .unwrap_or_else(|| "unknown".into());
                        let needed = requested_tokens.unwrap_or(prefix_tok);
                        let msg = format!(
                            "Stopped compaction loop: {m} has a {lim_disp} token request limit, but the active task prefix + context requires ~{needed} tokens. Switch to a larger-limit model (/model), trim tools, or increase your provider tier."
                        );
                        params
                            .sink
                            .emit(AgentEvent::BudgetReached {
                                kind: BudgetKind::StepLimit,
                                current: format!("{needed} tok"),
                                limit: format!("{lim_disp} tok"),
                            })
                            .await;
                        return Ok(NodeOutcome::StepLimitReached {
                            last_text: msg,
                            tool_notes,
                        });
                    }
                    auto_compacted_413 = true;
                    consecutive_413_compactions = consecutive_413_compactions.saturating_add(1);
                    last_413_mutation_count = mutation_count;
                    if group_state.is_lazy() {
                        let pruned = group_state.prune_unused();
                        if !pruned.is_empty()
                            && let Some(store) = params.store
                        {
                            let _ = store.set_enabled_tool_groups(
                                params.session_id,
                                &group_state.enabled_group_names(),
                            );
                        }
                    }
                    active_tool_ctx.clear_all_file_read_sigs();
                    messages = recover_from_413(
                        m,
                        limit_tokens,
                        requested_tokens,
                        params.session_id,
                        params.role,
                        blob_store,
                        checkpoint_meta.as_deref(),
                        params.tool_ctx.runtime.root(),
                        params.context_strategy,
                        params.state,
                        &params.sink,
                        &mut seen_read_calls,
                    )
                    .await?;
                    continue 'attempt;
                }
                Err(err) if err.is_fallback_eligible() && !fallback_used => {
                    if let Some((fb_provider, fb_model)) = &params.fallback {
                        fallback_used = true;
                        let cause = err.format_clean();
                        let short_cause = cause.lines().next().unwrap_or(&cause);
                        params
                            .sink
                            .emit(AgentEvent::EscalationTriggered {
                                reason: format!(
                                    "{active_model} failed ({short_cause}); falling back to `{fb_model}`"
                                ),
                                from_role: params.role,
                                to_role: params.role,
                            })
                            .await;
                        active_provider = Arc::clone(fb_provider);
                        active_model = fb_model.clone();
                        continue 'attempt;
                    } else {
                        return Err(CoreError::Provider(err));
                    }
                }
                Err(err) => return Err(CoreError::Provider(err)),
            };

            let mut retry_on_fallback = false;
            loop {
                let maybe_item = if let Some(tc) = turn_control.as_deref() {
                    let hard_notify = Arc::clone(&tc.hard_interrupt);
                    tokio::select! {
                        biased;
                        _ = hard_notify.notified() => {
                            hard_interrupted_stream = true;
                            break;
                        }
                        item = stream.next() => item,
                    }
                } else {
                    stream.next().await
                };
                let Some(item) = maybe_item else {
                    break;
                };
                let ev = match item {
                    Ok(e) => e,
                    Err(athena_providers::ProviderError::Cancelled) => {
                        return Ok(NodeOutcome::Cancelled);
                    }
                    Err(athena_providers::ProviderError::RequestTooLarge {
                        ref model,
                        limit_tokens,
                        requested_tokens,
                        ..
                    }) if ttft_ms.is_none() => {
                        apply_small_tpm_caps(
                            limit_tokens,
                            &mut eff_max_inline_read_chars,
                            &mut eff_max_batch_tool_chars,
                            &mut eff_max_request_tokens,
                        );
                        let m = if model.is_empty() {
                            &active_model
                        } else {
                            model
                        };
                        let active_defs = group_state.build_active_tool_defs();
                        let prefix_tok =
                            estimate_immutable_prefix_tokens(params.state, &active_defs);
                        let prefix_exceeds = limit_tokens
                            .is_some_and(|lim| lim > 0 && prefix_tok > lim.saturating_mul(3) / 4);
                        if auto_compacted_413
                            || (consecutive_413_compactions >= 1
                                && mutation_count == last_413_mutation_count)
                            || prefix_exceeds
                        {
                            let lim_disp = limit_tokens
                                .map(|l| l.to_string())
                                .unwrap_or_else(|| "unknown".into());
                            let needed = requested_tokens.unwrap_or(prefix_tok);
                            let msg = format!(
                                "Stopped compaction loop: {m} has a {lim_disp} token request limit, but the active task prefix + context requires ~{needed} tokens. Switch to a larger-limit model (/model), trim tools, or increase your provider tier."
                            );
                            params
                                .sink
                                .emit(AgentEvent::BudgetReached {
                                    kind: BudgetKind::StepLimit,
                                    current: format!("{needed} tok"),
                                    limit: format!("{lim_disp} tok"),
                                })
                                .await;
                            return Ok(NodeOutcome::StepLimitReached {
                                last_text: msg,
                                tool_notes,
                            });
                        }
                        auto_compacted_413 = true;
                        consecutive_413_compactions = consecutive_413_compactions.saturating_add(1);
                        last_413_mutation_count = mutation_count;
                        if group_state.is_lazy() {
                            let pruned = group_state.prune_unused();
                            if !pruned.is_empty()
                                && let Some(store) = params.store
                            {
                                let _ = store.set_enabled_tool_groups(
                                    params.session_id,
                                    &group_state.enabled_group_names(),
                                );
                            }
                        }
                        active_tool_ctx.clear_all_file_read_sigs();
                        messages = recover_from_413(
                            m,
                            limit_tokens,
                            requested_tokens,
                            params.session_id,
                            params.role,
                            blob_store,
                            checkpoint_meta.as_deref(),
                            params.tool_ctx.runtime.root(),
                            params.context_strategy,
                            params.state,
                            &params.sink,
                            &mut seen_read_calls,
                        )
                        .await?;
                        retry_on_fallback = true;
                        break;
                    }
                    Err(e) if e.is_fallback_eligible() && !fallback_used && ttft_ms.is_none() => {
                        if let Some((fb_provider, fb_model)) = &params.fallback {
                            fallback_used = true;
                            let cause = e.format_clean();
                            let short_cause = cause.lines().next().unwrap_or(&cause);
                            params
                                .sink
                                .emit(AgentEvent::EscalationTriggered {
                                    reason: format!(
                                        "{active_model} failed ({short_cause}); falling back to `{fb_model}`"
                                    ),
                                    from_role: params.role,
                                    to_role: params.role,
                                })
                                .await;
                            active_provider = Arc::clone(fb_provider);
                            active_model = fb_model.clone();
                            retry_on_fallback = true;
                            break;
                        }
                        return Err(CoreError::Provider(e));
                    }
                    Err(e) => return Err(CoreError::Provider(e)),
                };
                match ev {
                    ProviderEvent::Retry {
                        status,
                        delay_ms,
                        attempt,
                        max_attempts,
                        reason,
                    } => {
                        params
                            .sink
                            .emit(AgentEvent::ProviderRetry {
                                role: params.role,
                                model: active_model.clone(),
                                status,
                                delay_ms,
                                attempt,
                                max_attempts,
                                reason,
                            })
                            .await;
                    }
                    ProviderEvent::TextDelta(t) => {
                        if ttft_ms.is_none() {
                            ttft_ms = Some(req_started.elapsed().as_millis() as u64);
                        }
                        assistant_text.push_str(&t);
                        params
                            .sink
                            .emit(AgentEvent::TokenDelta {
                                role: params.role,
                                text: t,
                                is_thinking: false,
                            })
                            .await;
                    }
                    ProviderEvent::ThinkingDelta(t) => {
                        if ttft_ms.is_none() {
                            ttft_ms = Some(req_started.elapsed().as_millis() as u64);
                        }
                        assistant_thinking.push_str(&t);
                        params
                            .sink
                            .emit(AgentEvent::TokenDelta {
                                role: params.role,
                                text: t,
                                is_thinking: true,
                            })
                            .await;
                    }
                    ProviderEvent::ToolCallStart { id, name } => {
                        if ttft_ms.is_none() {
                            ttft_ms = Some(req_started.elapsed().as_millis() as u64);
                        }
                        if !calls_by_id.contains_key(&id) {
                            call_order.push(id.clone());
                            calls_by_id.insert(
                                id.clone(),
                                CollectedToolCall {
                                    id,
                                    name,
                                    args_raw: String::new(),
                                },
                            );
                        }
                    }
                    ProviderEvent::ToolCallArgsDelta { id, delta } => {
                        if ttft_ms.is_none() {
                            ttft_ms = Some(req_started.elapsed().as_millis() as u64);
                        }
                        if let Some(c) = calls_by_id.get_mut(&id) {
                            c.args_raw.push_str(&delta);
                        }
                    }
                    ProviderEvent::ToolCallEnd { .. } => {}
                    ProviderEvent::Usage(u) => {
                        turn_usage = u;
                    }
                    ProviderEvent::Done { .. } => break,
                }
            }
            if !retry_on_fallback {
                break 'attempt;
            }
        }

        if hard_interrupted_stream {
            // Discard partial incomplete tool calls and inject hard steering message cleanly.
            if let Some(tc) = turn_control.as_deref_mut() {
                for msg in tc.drain_steers() {
                    emit_and_record_steer(
                        &msg,
                        params.session_id,
                        params.node,
                        params.state,
                        params.store,
                        &params.sink,
                    )
                    .await;
                }
            }
            continue 'steps;
        }

        let total_ms = req_started.elapsed().as_millis() as u64;
        last_input_tokens = turn_usage.total_input();
        params
            .sink
            .emit(AgentEvent::StepTiming {
                role: params.role,
                model: active_model.clone(),
                ttft_ms: ttft_ms.unwrap_or(total_ms),
                total_ms,
                input_tokens: turn_usage.total_input(),
                output_tokens: turn_usage.output,
                cached_tokens: turn_usage.cache_read,
            })
            .await;

        // Update session usage and emit live HUD tick.
        if turn_usage.total_input() > 0 || turn_usage.output > 0 {
            let baseline_delta = params.pricing.baseline_cost(
                params.baseline_model,
                turn_usage.total_input(),
                turn_usage.output,
            );
            params
                .usage
                .record(params.role, &turn_usage, baseline_delta);
            if let Some(store) = params.store {
                let _ = store.update_usage(params.session_id, params.usage);
            }
            params
                .sink
                .emit(AgentEvent::UsageUpdated {
                    usage: params.usage.clone(),
                    est_saved_pct: params.usage.est_saved_pct(),
                })
                .await;
        }

        let ordered_calls: Vec<CollectedToolCall> = call_order
            .into_iter()
            .filter_map(|id| calls_by_id.remove(&id))
            .collect();

        // Build assistant message preserving thinking, text, and tool uses.
        let mut assistant_parts = Vec::new();
        if !assistant_thinking.is_empty() {
            assistant_parts.push(ContentPart::Thinking {
                thinking: assistant_thinking,
            });
        }
        if !assistant_text.is_empty() {
            last_text = assistant_text.clone();
            assistant_parts.push(ContentPart::Text {
                text: assistant_text.clone(),
            });
        }
        let mut parsed_calls: Vec<(CollectedToolCall, Value, bool)> = Vec::new();
        for call in ordered_calls {
            let parsed_args: Value = if call.args_raw.trim().is_empty() {
                Value::Object(serde_json::Map::new())
            } else {
                serde_json::from_str(&call.args_raw)
                    .unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
            };
            let network_sandbox = matches!(call.name.as_str(), "sandbox_run" | "sandbox_fork")
                && parsed_args
                    .get("network")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let is_ro = !network_sandbox
                && (is_orchestrator_read_only(&call.name)
                    || params
                        .tools
                        .get(&call.name)
                        .is_some_and(|t| t.is_read_only()));
            assistant_parts.push(ContentPart::ToolUse {
                id: call.id.clone(),
                name: call.name.clone(),
                input: parsed_args.clone(),
            });
            parsed_calls.push((call, parsed_args, is_ro));
        }

        let assistant_msg = Message {
            role: MessageRole::Assistant,
            content: assistant_parts,
            cache_control: None,
        };
        if let Some(store) = params.store {
            let _ = store.append_message(params.session_id, params.node.as_str(), &assistant_msg);
        }
        params.state.history.push(assistant_msg);

        if parsed_calls.is_empty() {
            return Ok(NodeOutcome::Finished {
                final_text: last_text,
                tool_notes,
            });
        }

        // Partition contiguous runs: read-only runs execute in parallel via JoinSet;
        // mutating calls execute sequentially and invalidate read-call duplicate cache.
        let mut tool_results: Vec<ContentPart> = Vec::new();
        let mut idx = 0usize;
        while idx < parsed_calls.len() {
            let is_ro = parsed_calls[idx].2;
            if is_ro {
                let start = idx;
                while idx < parsed_calls.len() && parsed_calls[idx].2 {
                    idx += 1;
                }
                let batch = &parsed_calls[start..idx];
                let summaries: Vec<ToolCallSummary> = batch
                    .iter()
                    .map(|(c, args, _)| ToolCallSummary {
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        args_preview: preview_args(args),
                        read_only: true,
                    })
                    .collect();
                params
                    .sink
                    .emit(AgentEvent::ToolBatchStarted {
                        calls: summaries,
                        parallel: batch.len() > 1,
                    })
                    .await;

                // Separate duplicate-blocked calls from calls to execute in parallel.
                let mut join_set = JoinSet::new();
                let mut batch_outputs: BTreeMap<usize, BatchEntry> = BTreeMap::new();

                for (offset, (call, args, _)) in batch.iter().enumerate() {
                    let sig = canonical_call_hash(&call.name, args);
                    if params.block_duplicate_calls && seen_read_calls.contains(&sig) {
                        let msg =
                            "Already read in this step; refer to previous output.".to_string();
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: msg.clone(),
                                content: msg,
                                duration_ms: 0,
                                truncated_chars: 0,
                                is_error: false,
                            },
                        );
                        continue;
                    }
                    if params.block_duplicate_calls
                        && call.name == "read_file"
                        && let Some(rel) = args
                            .get("path")
                            .or_else(|| args.get("file_path"))
                            .and_then(Value::as_str)
                        && let Ok(abs) = active_tool_ctx.runtime.resolve_safe_path(rel)
                        && active_tool_ctx.has_unchanged_file_read_sig(&abs, &sig)
                    {
                        let disp = athena_tools::display_rel_path(
                            active_tool_ctx.runtime.root(),
                            &abs,
                            rel,
                        );
                        let msg = format!(
                            "{disp} is already in context above and has not changed since last read."
                        );
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: msg.clone(),
                                content: msg,
                                duration_ms: 0,
                                truncated_chars: 0,
                                is_error: false,
                            },
                        );
                        continue;
                    }
                    seen_read_calls.insert(sig.clone());
                    if call.name == "read_file"
                        && let Some(rel) = args
                            .get("path")
                            .or_else(|| args.get("file_path"))
                            .and_then(Value::as_str)
                        && let Ok(abs) = active_tool_ctx.runtime.resolve_safe_path(rel)
                    {
                        active_tool_ctx.record_file_read_sig(&abs, sig);
                    }

                    if call.name == LOAD_TOOLS_TOOL_NAME {
                        let t0 = Instant::now();
                        let requested: Vec<String> = args
                            .get("groups")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(String::from)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let is_list = requested.is_empty()
                            || (requested.len() == 1
                                && requested[0].trim().eq_ignore_ascii_case("list"));
                        let msg = if is_list {
                            group_state.describe_status()
                        } else {
                            let (added, tool_count, schema_tokens_added, unknown) =
                                group_state.activate_by_names(&requested);
                            if !added.is_empty() {
                                if let Some(store) = params.store {
                                    let _ = store.set_enabled_tool_groups(
                                        params.session_id,
                                        &group_state.enabled_group_names(),
                                    );
                                }
                                params
                                    .sink
                                    .emit(AgentEvent::ToolGroupsLoaded {
                                        groups: added.iter().map(ToolGroup::as_str).collect(),
                                        tool_count,
                                        schema_tokens_added,
                                    })
                                    .await;
                            }
                            let mut parts = Vec::new();
                            if !added.is_empty() {
                                let detail: Vec<String> = added
                                    .iter()
                                    .map(|g| {
                                        let names = group_state.tool_names_in_group(g);
                                        format!("{} ({})", g.as_str(), names.join(", "))
                                    })
                                    .collect();
                                parts.push(format!(
                                    "Loaded tool group(s): {}. You can call these tools on the next step.",
                                    detail.join("; ")
                                ));
                            } else {
                                parts.push(
                                    "Requested group(s) are already loaded or empty.".to_string(),
                                );
                            }
                            if !unknown.is_empty() {
                                parts.push(format!(
                                    "Unknown group(s): {}. Pass [] to list valid groups.",
                                    unknown.join(", ")
                                ));
                            }
                            parts.join("\n")
                        };
                        let dur = t0.elapsed().as_millis() as u64;
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: msg.clone(),
                                content: msg,
                                duration_ms: dur,
                                truncated_chars: 0,
                                is_error: false,
                            },
                        );
                        continue;
                    }

                    // Safety guard: auto-load deferred group if model guesses an unloaded tool name.
                    if let Some(missing_grp) = group_state.unloaded_group_for_tool(&call.name) {
                        let (added, tool_count, schema_tokens_added) =
                            group_state.activate_groups(std::slice::from_ref(&missing_grp));
                        if !added.is_empty() {
                            if let Some(store) = params.store {
                                let _ = store.set_enabled_tool_groups(
                                    params.session_id,
                                    &group_state.enabled_group_names(),
                                );
                            }
                            params
                                .sink
                                .emit(AgentEvent::ToolGroupsLoaded {
                                    groups: added.iter().map(ToolGroup::as_str).collect(),
                                    tool_count,
                                    schema_tokens_added,
                                })
                                .await;
                        }
                        let msg = format!(
                            "Auto-loaded tool group '{}'. Please retry the call now.",
                            missing_grp.as_str()
                        );
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: msg.clone(),
                                content: msg,
                                duration_ms: 0,
                                truncated_chars: 0,
                                is_error: false,
                            },
                        );
                        continue;
                    }
                    group_state.mark_tool_used(&call.name);

                    if call.name == DELEGATE_SCOUT_TOOL_NAME {
                        let t0 = Instant::now();
                        let (report, is_err) = run_delegate_scout(
                            params.session_id,
                            args,
                            params.scout_delegate.as_ref(),
                            params.pricing,
                            params.baseline_model,
                            Arc::clone(&params.tools),
                            params.tool_ctx,
                            params.context_strategy,
                            params.state.repo_map.clone(),
                            params.prompt_cache_align,
                            params.block_duplicate_calls,
                            params.max_task_cost_usd,
                            params.usage,
                            Arc::clone(&params.sink),
                            params.store,
                            params.cancel.clone(),
                        )
                        .await;
                        let dur = t0.elapsed().as_millis() as u64;
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: report.clone(),
                                content: report,
                                duration_ms: dur,
                                truncated_chars: 0,
                                is_error: is_err,
                            },
                        );
                        continue;
                    }

                    if call.name == REVIEW_DIFF_TOOL_NAME {
                        let t0 = Instant::now();
                        let (content, is_err) = run_review_diff_tool(
                            params.swarm_ctx.as_ref(),
                            args,
                            params.pricing,
                            params.baseline_model,
                            params.usage,
                            &params.sink,
                            params.cancel.clone(),
                        )
                        .await;
                        let dur = t0.elapsed().as_millis() as u64;
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: content.clone(),
                                content,
                                duration_ms: dur,
                                truncated_chars: 0,
                                is_error: is_err,
                            },
                        );
                        continue;
                    }

                    if call.name == ACTIVATE_SKILL_TOOL_NAME {
                        let t0 = Instant::now();
                        let (content, is_err) =
                            run_activate_skill(params.skill_manager, args).await;
                        let dur = t0.elapsed().as_millis() as u64;
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: content.clone(),
                                content,
                                duration_ms: dur,
                                truncated_chars: 0,
                                is_error: is_err,
                            },
                        );
                        continue;
                    }

                    if call.name == SEARCH_SKILLS_TOOL_NAME {
                        let t0 = Instant::now();
                        let (content, is_err) = run_search_skills(
                            params.skill_registry.as_ref(),
                            params.skills_config,
                            params.interaction.as_ref(),
                            &params.sink,
                            hitl_wait_ms.as_deref_mut(),
                            args,
                        )
                        .await;
                        let dur = t0.elapsed().as_millis() as u64;
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: content.clone(),
                                content,
                                duration_ms: dur,
                                truncated_chars: 0,
                                is_error: is_err,
                            },
                        );
                        continue;
                    }

                    if call.name == "ask_user" {
                        let t0 = Instant::now();
                        let (content, is_err) = run_ask_user(
                            params.interaction.as_ref(),
                            checkpoint_meta.as_deref_mut(),
                            hitl_wait_ms.as_deref_mut(),
                            args,
                        )
                        .await;
                        let dur = t0.elapsed().as_millis() as u64;
                        batch_outputs.insert(
                            offset,
                            BatchEntry {
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                                raw_content: content.clone(),
                                content,
                                duration_ms: dur,
                                truncated_chars: 0,
                                is_error: is_err,
                            },
                        );
                        continue;
                    }

                    // Lazy glob / nearest-dir rule injection when reading files (appended to ToolResult.content).
                    let mut scoped_suffix = String::new();
                    if let (Some(mgr), Some(rel_path)) = (
                        params.skill_manager,
                        args.get("path").and_then(Value::as_str),
                    ) {
                        let mut guard = mgr.lock().await;
                        for (label, body) in guard.take_matching_scoped_rules(rel_path) {
                            scoped_suffix.push_str(&format!(
                                "\n\n[Auto-attached scoped rule: {label}]\n{body}"
                            ));
                        }
                    }

                    let tool_opt = params.tools.get(&call.name);
                    let ctx = params.tool_ctx.clone();
                    let args_clone = args.clone();
                    let call_id = call.id.clone();
                    let call_name = call.name.clone();
                    let read_only_only = params.read_only_only;
                    let allowed_by_list = params
                        .tool_allowlist
                        .is_none_or(|list| list.contains(&call.name.as_str()));
                    let hook_runner_clone = params.hook_runner.clone();

                    join_set.spawn(async move {
                        let t0 = Instant::now();
                        if let Some(ref hr) = hook_runner_clone {
                            let pre = hr
                                .run_pre_tool(ctx.runtime.root(), &call_name, &args_clone)
                                .await;
                            if !pre.allow {
                                let dur = t0.elapsed().as_millis() as u64;
                                let reason = pre.reason.unwrap_or_else(|| {
                                    format!("Blocked by pre_tool hook: `{call_name}`")
                                });
                                return (offset, call_id, call_name, reason, true, dur);
                            }
                        }
                        let res = match tool_opt {
                            Some(_) if !allowed_by_list => Ok(athena_tools::ToolOutput::err(
                                format!("Tool `{call_name}` is not permitted in this node."),
                            )),
                            Some(t) if !read_only_only || t.is_read_only() => {
                                t.execute(&ctx, args_clone).await
                            }
                            Some(_) => Ok(athena_tools::ToolOutput::err(format!(
                                "Tool `{call_name}` is disallowed in read-only mode."
                            ))),
                            None => Ok(athena_tools::ToolOutput::err(format!(
                                "Unknown tool: `{call_name}`"
                            ))),
                        };
                        let dur = t0.elapsed().as_millis() as u64;
                        match res {
                            Ok(mut out) => {
                                if let Some(ref hr) = hook_runner_clone {
                                    for note in hr
                                        .run_post_tool(
                                            ctx.runtime.root(),
                                            &call_name,
                                            &out.content,
                                            out.is_error,
                                        )
                                        .await
                                    {
                                        out.content.push_str(&format!("\n[hook] {note}"));
                                    }
                                }
                                (
                                    offset,
                                    call_id,
                                    call_name,
                                    format!("{}{scoped_suffix}", out.content),
                                    out.is_error,
                                    dur,
                                )
                            }
                            Err(e) => (
                                offset,
                                call_id,
                                call_name,
                                format!("{e}{scoped_suffix}"),
                                true,
                                dur,
                            ),
                        }
                    });
                }

                while let Some(joined) = join_set.join_next().await {
                    let (offset, call_id, call_name, raw_content, is_error, dur) =
                        joined.map_err(|e| CoreError::Backend(format!("tool task panic: {e}")))?;
                    let (processed, truncated_chars, blob_id) = compress_with_optional_blob(
                        params.context_strategy,
                        blob_store,
                        &call_name,
                        &raw_content,
                        params.max_inline_tool_chars,
                        eff_max_inline_read_chars,
                    );
                    if let (Some(id), Some(meta)) = (blob_id, checkpoint_meta.as_deref_mut()) {
                        meta.blob_handles.insert(id);
                    }
                    batch_outputs.insert(
                        offset,
                        BatchEntry {
                            call_id,
                            name: call_name,
                            content: processed,
                            raw_content,
                            duration_ms: dur,
                            truncated_chars,
                            is_error,
                        },
                    );
                }

                let mut ordered_entries: Vec<BatchEntry> = batch_outputs.into_values().collect();
                if let Some(store_ref) = blob_store
                    && let Ok(new_ids) = store_ref.enforce_batch_budget(
                        &mut ordered_entries,
                        eff_max_batch_tool_chars,
                        eff_max_request_tokens,
                    )
                    && let Some(meta) = checkpoint_meta.as_deref_mut()
                {
                    for id in new_ids {
                        meta.blob_handles.insert(id);
                    }
                }

                for entry in ordered_entries {
                    params
                        .sink
                        .emit(AgentEvent::ToolCompleted {
                            call_id: entry.call_id.clone(),
                            name: entry.name.clone(),
                            duration_ms: entry.duration_ms,
                            truncated_chars: entry.truncated_chars,
                            ok: !entry.is_error,
                            summary: first_line_summary(&entry.content),
                        })
                        .await;
                    tool_results.push(ContentPart::ToolResult {
                        tool_use_id: entry.call_id,
                        name: entry.name,
                        content: entry.content,
                        is_error: entry.is_error,
                    });
                }
            } else {
                let (call, args, _) = &parsed_calls[idx];
                idx += 1;

                params
                    .sink
                    .emit(AgentEvent::ToolBatchStarted {
                        calls: vec![ToolCallSummary {
                            call_id: call.id.clone(),
                            name: call.name.clone(),
                            args_preview: preview_args(args),
                            read_only: false,
                        }],
                        parallel: false,
                    })
                    .await;

                // Any mutating call clears read duplicate tracking since workspace state may change.
                seen_read_calls.clear();

                // Safety guard: auto-load deferred group if model guesses an unloaded mutating tool.
                if let Some(missing_grp) = group_state.unloaded_group_for_tool(&call.name) {
                    let (added, tool_count, schema_tokens_added) =
                        group_state.activate_groups(std::slice::from_ref(&missing_grp));
                    if !added.is_empty() {
                        if let Some(store) = params.store {
                            let _ = store.set_enabled_tool_groups(
                                params.session_id,
                                &group_state.enabled_group_names(),
                            );
                        }
                        params
                            .sink
                            .emit(AgentEvent::ToolGroupsLoaded {
                                groups: added.iter().map(ToolGroup::as_str).collect(),
                                tool_count,
                                schema_tokens_added,
                            })
                            .await;
                    }
                    let msg = format!(
                        "Auto-loaded tool group '{}'. Please retry the call now.",
                        missing_grp.as_str()
                    );
                    params
                        .sink
                        .emit(AgentEvent::ToolCompleted {
                            call_id: call.id.clone(),
                            name: call.name.clone(),
                            duration_ms: 0,
                            truncated_chars: 0,
                            ok: true,
                            summary: msg.clone(),
                        })
                        .await;
                    tool_results.push(ContentPart::ToolResult {
                        tool_use_id: call.id.clone(),
                        name: call.name.clone(),
                        content: msg,
                        is_error: false,
                    });
                    continue;
                }
                group_state.mark_tool_used(&call.name);

                // Lazy glob / nearest-dir rule injection when editing/writing files (appended to ToolResult.content).
                let mut mut_scoped_suffix = String::new();
                if let (Some(mgr), Some(rel_path)) = (
                    params.skill_manager,
                    args.get("path")
                        .or_else(|| args.get("file_path"))
                        .and_then(Value::as_str),
                ) {
                    let mut guard = mgr.lock().await;
                    for (label, body) in guard.take_matching_scoped_rules(rel_path) {
                        mut_scoped_suffix
                            .push_str(&format!("\n\n[Auto-attached scoped rule: {label}]\n{body}"));
                    }
                }

                // Special HITL-gated flow for `install_skill` and script-policy guard for `bash`.
                let mut hard_interrupted_tool = false;
                let mut exec_started: Option<Instant> = None;
                let (mut raw_content, is_error, diffs) = if matches!(
                    call.name.as_str(),
                    SPAWN_SUBAGENT_TOOL_NAME | SWARM_MAP_TOOL_NAME | SWARM_RACE_TOOL_NAME
                ) {
                    exec_started = Some(Instant::now());
                    let (msg, is_err) = run_swarm_tool(
                        &call.name,
                        params.swarm_ctx.as_ref(),
                        args,
                        params.pricing,
                        params.baseline_model,
                        params.usage,
                        &params.sink,
                        params.cancel.clone(),
                    )
                    .await;
                    (msg, is_err, Vec::new())
                } else if call.name == INSTALL_SKILL_TOOL_NAME {
                    params.sink.flush().await;
                    let (msg, is_err) = run_install_skill(
                        params.skill_manager,
                        params.skill_registry.as_ref(),
                        params.skills_config,
                        params.interaction.as_ref(),
                        hitl_wait_ms.as_deref_mut(),
                        args,
                    )
                    .await;
                    exec_started = Some(Instant::now());
                    (msg, is_err, Vec::new())
                } else if params.read_only_only
                    && params
                        .tools
                        .get(&call.name)
                        .is_some_and(|t| !t.is_read_only())
                {
                    (
                        format!("Tool `{}` is disallowed in read-only mode.", call.name),
                        true,
                        Vec::new(),
                    )
                } else if call.name == "bash"
                    && params
                        .skills_config
                        .is_some_and(|c| c.allow_skill_scripts == SkillScriptPolicy::Deny)
                    && args
                        .get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|cmd| {
                            (cmd.contains("skills/") && cmd.contains("scripts/"))
                                || cmd.contains("/scripts/")
                        })
                {
                    (
                        "Blocked: executing skill scripts is disabled by skills.allow_skill_scripts = \"deny\"."
                            .to_string(),
                        true,
                        Vec::new(),
                    )
                } else {
                    let (risk_req, policy_block) =
                        if call.name.starts_with("browser_") || call.name.starts_with("web_") {
                            match crate::hitl::classify_browser_tool_risk(
                                &call.name,
                                args,
                                &params.tool_ctx.browser_config,
                                params.tool_ctx.browser_session.current_url_is_localhost(),
                            ) {
                                Ok(r) => (Some(r), None),
                                Err(block_msg) => (None, Some(block_msg)),
                            }
                        } else {
                            (
                                Some(classify_tool_risk(
                                    &call.name,
                                    args,
                                    params.tool_ctx.runtime.root(),
                                )),
                                None,
                            )
                        };
                    let denial = if let Some(block_msg) = policy_block {
                        Some(block_msg)
                    } else if let Some(risk_req) = risk_req {
                        let needs_prompt = match risk_req.tier {
                            RiskTier::Tier0 => false,
                            RiskTier::Tier1 => !params.auto_allow_tier1,
                            RiskTier::Tier2 => true,
                        };
                        let already_allowlisted = params.allowlist.is_some_and(|al| {
                            risk_req
                                .session_pattern
                                .as_deref()
                                .is_some_and(|pat| al.is_allowed(&risk_req.tool_name, pat))
                                || al.is_allowed(&risk_req.tool_name, &risk_req.action_summary)
                        });
                        if needs_prompt
                            && !already_allowlisted
                            && let Some(handler) = &params.interaction
                        {
                            // Flush ToolBatchStarted & clear spinner strictly before printing prompt.
                            params.sink.flush().await;
                            let w0 = Instant::now();
                            let confirm_res = handler.confirm_action(risk_req.clone()).await;
                            if let Some(acc) = hitl_wait_ms.as_deref_mut() {
                                *acc = acc.saturating_add(w0.elapsed().as_millis() as u64);
                            }
                            match confirm_res {
                                Ok(PermissionDecision::AllowOnce) => None,
                                Ok(PermissionDecision::AllowSessionPattern(pat)) => {
                                    if let Some(al) = params.allowlist {
                                        al.add(pat);
                                    }
                                    None
                                }
                                Ok(PermissionDecision::Deny) => {
                                    Some(format!("Action `{}` was denied by user.", call.name))
                                }
                                Ok(PermissionDecision::DenyWithReason(reason)) => Some(format!(
                                    "Action `{}` was denied by user: {reason}",
                                    call.name
                                )),
                                Err(e) => Some(format!("Permission prompt failed: {e}")),
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    if let Some(reason_msg) = denial {
                        (reason_msg, true, Vec::new())
                    } else {
                        // Start execution latency timer strictly AFTER permission is granted.
                        exec_started = Some(Instant::now());
                        let pre_block = if let Some(ref hr) = params.hook_runner {
                            let pre = hr
                                .run_pre_tool(params.tool_ctx.runtime.root(), &call.name, args)
                                .await;
                            if !pre.allow {
                                Some(pre.reason.unwrap_or_else(|| {
                                    format!("Blocked by pre_tool hook: `{}`", call.name)
                                }))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(block_msg) = pre_block {
                            (block_msg, true, Vec::new())
                        } else {
                            let res = match params.tools.get(&call.name) {
                                Some(t) => {
                                    if let Some(tc) = turn_control.as_deref() {
                                        let hard_notify = Arc::clone(&tc.hard_interrupt);
                                        tokio::select! {
                                            biased;
                                            _ = params.cancel.cancelled() => {
                                                return Ok(NodeOutcome::Cancelled);
                                            }
                                            _ = hard_notify.notified() => {
                                                hard_interrupted_tool = true;
                                                Ok(athena_tools::ToolOutput::err(
                                                    "Interrupted by user steering.",
                                                ))
                                            }
                                            r = t.execute(params.tool_ctx, args.clone()) => r,
                                        }
                                    } else {
                                        tokio::select! {
                                            _ = params.cancel.cancelled() => {
                                                return Ok(NodeOutcome::Cancelled);
                                            }
                                            r = t.execute(params.tool_ctx, args.clone()) => r,
                                        }
                                    }
                                }
                                None => Ok(athena_tools::ToolOutput::err(format!(
                                    "Unknown tool: `{}`",
                                    call.name
                                ))),
                            };
                            match res {
                                Ok(out) => (out.content, out.is_error, out.diffs),
                                Err(e) => (e.to_string(), true, Vec::new()),
                            }
                        }
                    }
                };
                if !mut_scoped_suffix.is_empty() {
                    raw_content.push_str(&mut_scoped_suffix);
                }
                let has_diffs = !diffs.is_empty();
                if let Some(ref hr) = params.hook_runner {
                    let ws = params.tool_ctx.runtime.root();
                    for note in hr
                        .run_post_tool(ws, &call.name, &raw_content, is_error)
                        .await
                    {
                        raw_content.push_str(&format!("\n[hook] {note}"));
                    }
                    if !is_error
                        && (has_diffs || matches!(call.name.as_str(), "write_file" | "edit_file"))
                    {
                        let edited_path = diffs
                            .first()
                            .map(|d| d.path.as_str())
                            .or_else(|| {
                                args.get("path")
                                    .or_else(|| args.get("file_path"))
                                    .and_then(Value::as_str)
                            })
                            .unwrap_or("");
                        for note in hr.run_post_edit(ws, edited_path, &call.name).await {
                            raw_content.push_str(&format!("\n[hook] {note}"));
                        }
                    }
                }
                let dur = exec_started
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(0);

                for diff in diffs {
                    if let Some(meta) = checkpoint_meta.as_deref_mut() {
                        meta.modified_files.insert(diff.path.clone());
                        meta.file_summaries.insert(
                            diff.path.clone(),
                            format!(
                                "+{} / -{} lines via {}",
                                diff.added, diff.removed, call.name
                            ),
                        );
                    }
                    if let Some(store) = params.store {
                        let _ = store.record_diff(params.session_id, &diff);
                    }
                    params
                        .sink
                        .emit(AgentEvent::DiffProposed {
                            path: diff.path,
                            unified_diff: diff.unified_diff,
                            added: diff.added,
                            removed: diff.removed,
                        })
                        .await;
                }

                // Track mutations & passing verification commands for duplicate VerifierHook skipping.
                if !is_error && matches!(call.name.as_str(), "write_file" | "edit_file") {
                    mutation_count = mutation_count.saturating_add(1);
                    consecutive_413_compactions = 0;
                    if let Some(rel) = args
                        .get("path")
                        .or_else(|| args.get("file_path"))
                        .and_then(Value::as_str)
                        && let Ok(abs) = active_tool_ctx.runtime.resolve_safe_path(rel)
                    {
                        active_tool_ctx.invalidate_file_read_sigs(&abs);
                    }
                }
                if let Some(tracker) = verification_tracker.as_deref_mut() {
                    if matches!(call.name.as_str(), "write_file" | "edit_file") || has_diffs {
                        tracker.record_mutation(step);
                    } else if call.name == "bash"
                        && let Some(cmd) = args.get("command").and_then(Value::as_str)
                    {
                        let root = params.tool_ctx.runtime.root();
                        let cls = crate::hitl::classify_bash_command(cmd, root);
                        let pure_verifier = tracker.is_pure_verifier_command(cmd, root);
                        if !is_error && (cls.tier == RiskTier::Tier0 || pure_verifier) {
                            tracker.record_bash_success_in_workspace(cmd, root);
                        } else if cls.tier != RiskTier::Tier0 && !pure_verifier {
                            tracker.record_mutation(step);
                        }
                    }
                }

                let (processed, truncated_chars, blob_id) = compress_with_optional_blob(
                    params.context_strategy,
                    blob_store,
                    &call.name,
                    &raw_content,
                    params.max_inline_tool_chars,
                    eff_max_inline_read_chars,
                );
                if let (Some(id), Some(meta)) = (blob_id, checkpoint_meta.as_deref_mut()) {
                    meta.blob_handles.insert(id);
                }
                let note = format!(
                    "- {}({}): {}",
                    call.name,
                    preview_args(args),
                    first_line_summary(&processed)
                );
                tool_notes.push(note.clone());
                if let Some(pn) = progress_notes.as_deref_mut() {
                    pn.push(note);
                }
                params
                    .sink
                    .emit(AgentEvent::ToolCompleted {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        duration_ms: dur,
                        truncated_chars,
                        ok: !is_error,
                        summary: first_line_summary(&processed),
                    })
                    .await;
                tool_results.push(ContentPart::ToolResult {
                    tool_use_id: call.id.clone(),
                    name: call.name.clone(),
                    content: processed,
                    is_error,
                });

                if hard_interrupted_tool {
                    // Pair every remaining unexecuted ToolUse with a synthetic cancelled ToolResult
                    // so Anthropic/OpenAI message history stays 100% valid.
                    while idx < parsed_calls.len() {
                        let (rem_call, _, _) = &parsed_calls[idx];
                        idx += 1;
                        tool_results.push(ContentPart::ToolResult {
                            tool_use_id: rem_call.id.clone(),
                            name: rem_call.name.clone(),
                            content: "Interrupted by user steering.".to_string(),
                            is_error: true,
                        });
                    }
                    break;
                }
            }
        }

        let tool_msg = Message {
            role: MessageRole::Tool,
            content: tool_results,
            cache_control: None,
        };
        if let Some(store) = params.store {
            let _ = store.append_message(params.session_id, params.node.as_str(), &tool_msg);
        }
        params.state.history.push(tool_msg);

        // Drain any mid-turn steering guidance immediately after the tool batch completes.
        if let Some(tc) = turn_control.as_deref_mut() {
            for msg in tc.drain_steers() {
                emit_and_record_steer(
                    &msg,
                    params.session_id,
                    params.node,
                    params.state,
                    params.store,
                    &params.sink,
                )
                .await;
            }
        }

        if step + 1 >= max_steps {
            if !allow_budget_prompts {
                return Ok(NodeOutcome::StepLimitReached {
                    last_text,
                    tool_notes,
                });
            }
            let current = (step + 1).to_string();
            let limit = max_steps.to_string();
            params
                .sink
                .emit(AgentEvent::BudgetReached {
                    kind: BudgetKind::StepLimit,
                    current: current.clone(),
                    limit: limit.clone(),
                })
                .await;
            params.sink.flush().await;
            let should_continue = if let Some(handler) = &params.interaction {
                let w0 = Instant::now();
                let res = handler
                    .confirm_continue_budget(BudgetKind::StepLimit, &current, &limit)
                    .await;
                if let Some(acc) = hitl_wait_ms.as_deref_mut() {
                    *acc = acc.saturating_add(w0.elapsed().as_millis() as u64);
                }
                res.unwrap_or(false)
            } else {
                false
            };
            if should_continue {
                max_steps += 15;
                step += 1;
                continue 'steps;
            }
            let summary = run_limit_summary_call(
                &active_provider,
                &active_model,
                params.fallback.as_ref(),
                fallback_used,
                params.role,
                params.node,
                params.session_id,
                params.max_tokens,
                params.temperature,
                params.prompt_cache_align,
                params.pricing,
                params.baseline_model,
                params.context_strategy,
                params.state,
                params.usage,
                &params.sink,
                params.store,
                &params.cancel,
                &last_text,
            )
            .await;
            if !summary.trim().is_empty() {
                last_text = summary;
            }
            return Ok(NodeOutcome::StepLimitReached {
                last_text,
                tool_notes,
            });
        }
        step += 1;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_delegate_scout(
    session_id: &str,
    args: &Value,
    scout_cfg: Option<&ScoutDelegateConfig>,
    pricing: &PricingTable,
    baseline_model: &str,
    tools: Arc<ToolRegistry>,
    tool_ctx: &ToolContext,
    context_strategy: &dyn ContextStrategy,
    repo_map: Option<String>,
    prompt_cache_align: bool,
    block_duplicate_calls: bool,
    max_task_cost_usd: f64,
    usage: &mut SessionUsage,
    sink: Arc<dyn EventSink>,
    store: Option<&SessionStore>,
    cancel: CancellationToken,
) -> (String, bool) {
    let Some(scout) = scout_cfg else {
        return (
            "Scout model is not configured; inspect files directly with list_dir, search, or read_file.".to_string(),
            true,
        );
    };
    let question = args
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if question.is_empty() {
        return (
            "Missing required `question` argument for delegate_scout.".to_string(),
            true,
        );
    }
    let focus_path = args.get("path").and_then(Value::as_str);
    let task_spec = match focus_path {
        Some(p) if !p.trim().is_empty() => format!("Question: {question}\nFocus directory: {p}"),
        _ => format!("Question: {question}"),
    };

    sink.emit(AgentEvent::GraphNodeEntered {
        node: GraphNode::Scout,
        role: ModelRole::Scout,
        model: scout.model.clone(),
    })
    .await;

    let mut state = ContextState {
        system_prompt: SCOUT_SYSTEM_PROMPT.to_string(),
        repo_map,
        task_spec,
        packet: None,
        attachments: Vec::new(),
        history: Vec::new(),
    };

    let outcome = Box::pin(run_node_loop(NodeLoopParams {
        session_id,
        node: GraphNode::Scout,
        role: ModelRole::Scout,
        model: &scout.model,
        max_tokens: Some(SCOUT_MAX_OUTPUT_TOKENS),
        temperature: scout.temperature,
        provider: Arc::clone(&scout.provider),
        fallback: scout.fallback.clone(),
        pricing,
        baseline_model,
        tools,
        read_only_only: true,
        tool_allowlist: Some(SCOUT_ALLOWED_TOOLS),
        scout_delegate: None,
        tool_ctx,
        context_strategy,
        blob_store: None,
        max_inline_tool_chars: 4_000,
        max_inline_read_file_chars: 16_000,
        max_batch_tool_chars: 20_000,
        max_request_tokens: None,
        context_window: 0,
        compaction_threshold_pct: 100,
        compaction_max_tokens: 0,
        keep_recent_turns: 2,
        checkpoint_meta: None,
        skill_manager: None,
        skill_registry: None,
        skills_config: None,
        interaction: None,
        allowlist: None,
        auto_allow_tier1: true,
        state: &mut state,
        prompt_cache_align,
        block_duplicate_calls,
        max_steps: SCOUT_MAX_STEPS,
        max_task_cost_usd,
        usage,
        sink,
        store,
        cancel,
        turn_control: None,
        progress_notes: None,
        hitl_wait_ms: None,
        verification_tracker: None,
        hook_runner: None,
        swarm_ctx: None,
        tools_config: None,
        preactivated_groups: Vec::new(),
    }))
    .await;

    match outcome {
        Ok(NodeOutcome::Finished { final_text, .. })
        | Ok(NodeOutcome::StepLimitReached {
            last_text: final_text,
            ..
        }) => {
            if final_text.trim().is_empty() {
                ("Scout completed without findings.".to_string(), false)
            } else {
                (final_text, false)
            }
        }
        Ok(NodeOutcome::BudgetExceeded { .. }) => (
            "Scout halted: hard task budget ceiling reached.".to_string(),
            true,
        ),
        Ok(NodeOutcome::Cancelled) => ("Scout cancelled.".to_string(), true),
        Err(e) => (format!("Scout error: {e}"), true),
    }
}

async fn record_worker_usage(
    parent_usage: &mut SessionUsage,
    worker_usage: &SessionUsage,
    pricing: &PricingTable,
    baseline_model: &str,
    sink: &Arc<dyn EventSink>,
) {
    if worker_usage.by_role.is_empty() {
        return;
    }
    for (role, tok) in &worker_usage.by_role {
        let base_delta = pricing.baseline_cost(baseline_model, tok.total_input(), tok.output);
        parent_usage.record(*role, tok, base_delta);
    }
    sink.emit(AgentEvent::UsageUpdated {
        usage: parent_usage.clone(),
        est_saved_pct: parent_usage.est_saved_pct(),
    })
    .await;
}

async fn run_review_diff_tool(
    swarm_ctx: Option<&Arc<SwarmContext>>,
    args: &Value,
    pricing: &PricingTable,
    baseline_model: &str,
    parent_usage: &mut SessionUsage,
    sink: &Arc<dyn EventSink>,
    cancel: CancellationToken,
) -> (String, bool) {
    let Some(ctx) = swarm_ctx else {
        return ("Swarm context is not enabled.".to_string(), true);
    };
    let reqs = args
        .get("requirements")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let diff = args.get("diff").and_then(Value::as_str).map(String::from);
    let verifier_out = args
        .get("verifier_output")
        .and_then(Value::as_str)
        .map(String::from);

    match SwarmOrchestrator::review_diff(ctx, reqs, diff, verifier_out, cancel).await {
        Ok((report, usage)) => {
            record_worker_usage(parent_usage, &usage, pricing, baseline_model, sink).await;
            let text = serde_json::to_string_pretty(&report).unwrap_or(report.summary);
            (text, false)
        }
        Err(e) => (format!("review_diff failed: {e}"), true),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_swarm_tool(
    tool_name: &str,
    swarm_ctx: Option<&Arc<SwarmContext>>,
    args: &Value,
    pricing: &PricingTable,
    baseline_model: &str,
    parent_usage: &mut SessionUsage,
    sink: &Arc<dyn EventSink>,
    cancel: CancellationToken,
) -> (String, bool) {
    let Some(ctx) = swarm_ctx else {
        return ("Swarm context is not enabled.".to_string(), true);
    };
    match tool_name {
        SPAWN_SUBAGENT_TOOL_NAME => {
            let spec: SubagentSpec = match serde_json::from_value(args.clone()) {
                Ok(s) => s,
                Err(e) => return (format!("Invalid spawn_subagent args: {e}"), true),
            };
            match SwarmOrchestrator::spawn_subagent(ctx, spec, cancel).await {
                Ok(outcome) => {
                    record_worker_usage(
                        parent_usage,
                        &outcome.usage,
                        pricing,
                        baseline_model,
                        sink,
                    )
                    .await;
                    let is_err = outcome.status != athena_types::SwarmWorkerStatus::Succeeded;
                    (
                        format!(
                            "[subagent {} | {} | {}ms]\n{}",
                            outcome.worker_id,
                            outcome.status.as_str(),
                            outcome.elapsed_ms,
                            outcome.summary
                        ),
                        is_err,
                    )
                }
                Err(e) => (format!("spawn_subagent failed: {e}"), true),
            }
        }
        SWARM_MAP_TOOL_NAME => {
            let Some(raw_tasks) = args.get("tasks") else {
                return ("Missing required `tasks` array.".to_string(), true);
            };
            let tasks: Vec<SubagentSpec> = match serde_json::from_value(raw_tasks.clone()) {
                Ok(t) => t,
                Err(e) => return (format!("Invalid swarm_map tasks: {e}"), true),
            };
            match SwarmOrchestrator::swarm_map(ctx, tasks, cancel).await {
                Ok(res) => {
                    record_worker_usage(
                        parent_usage,
                        &res.total_usage,
                        pricing,
                        baseline_model,
                        sink,
                    )
                    .await;
                    let mut lines = vec![res.summary];
                    for w in &res.workers {
                        lines.push(format!(
                            "- `{}` [{} | {}ms]: {}",
                            w.worker_id,
                            w.status.as_str(),
                            w.elapsed_ms,
                            first_line_summary(&w.summary)
                        ));
                    }
                    if !res.conflicts.is_empty() {
                        lines.push(format!("Conflicts: {}", res.conflicts.join("; ")));
                    }
                    (lines.join("\n"), !res.verifier_passed)
                }
                Err(e) => (format!("swarm_map rejected: {e}"), true),
            }
        }
        SWARM_RACE_TOOL_NAME => {
            let goal = args
                .get("goal")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let strategies: Vec<String> = args
                .get("strategies")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let max_steps = args
                .get("max_steps")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            match SwarmOrchestrator::swarm_race(ctx, goal, strategies, max_steps, cancel).await {
                Ok(res) => {
                    record_worker_usage(
                        parent_usage,
                        &res.total_usage,
                        pricing,
                        baseline_model,
                        sink,
                    )
                    .await;
                    let mut lines = vec![res.summary];
                    for w in &res.workers {
                        lines.push(format!(
                            "- `{}` [{} | {}ms]",
                            w.worker_id,
                            w.status.as_str(),
                            w.elapsed_ms
                        ));
                    }
                    (lines.join("\n"), res.winner_id.is_none())
                }
                Err(e) => (format!("swarm_race failed: {e}"), true),
            }
        }
        _ => ("Unknown swarm tool.".to_string(), true),
    }
}

async fn run_ask_user(
    interaction: Option<&Arc<dyn InteractionHandler>>,
    checkpoint_meta: Option<&mut CheckpointMetadata>,
    hitl_wait_ms: Option<&mut u64>,
    args: &Value,
) -> (String, bool) {
    let Some(handler) = interaction else {
        return (
            "No interactive handler available for ask_user.".to_string(),
            true,
        );
    };
    let question = args
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if question.is_empty() {
        return ("Missing required `question` argument.".to_string(), true);
    }
    let options: Vec<String> = args
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let allow_freeform = args
        .get("allow_freeform")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let w0 = Instant::now();
    let ask_res = handler
        .ask_user(UserQuestion {
            question: question.clone(),
            options,
            allow_freeform,
        })
        .await;
    if let Some(acc) = hitl_wait_ms {
        *acc = acc.saturating_add(w0.elapsed().as_millis() as u64);
    }
    match ask_res {
        Ok(answer) => {
            if let Some(meta) = checkpoint_meta {
                meta.decisions
                    .push(format!("Q: {question} -> A: {}", answer.text));
            }
            (format!("User answer: {}", answer.text), false)
        }
        Err(e) => (format!("ask_user failed: {e}"), true),
    }
}

async fn run_activate_skill(
    skill_manager: Option<&AsyncMutex<SkillManager>>,
    args: &Value,
) -> (String, bool) {
    let Some(mgr) = skill_manager else {
        return ("Skill manager is not initialized.".to_string(), true);
    };
    let Some(id) = args.get("id").and_then(Value::as_str) else {
        return ("Missing required `id` argument.".to_string(), true);
    };
    let include_ref = args.get("include_reference").and_then(Value::as_str);
    let guard = mgr.lock().await;
    match guard.activate_skill(id, include_ref) {
        Ok(content) => (content, false),
        Err(e) => (
            format!(
                "{e} (Not installed locally — install first via install_skill or continue without it.)"
            ),
            true,
        ),
    }
}

async fn run_search_skills(
    registry: Option<&Arc<dyn SkillRegistry>>,
    cfg: Option<&SkillsConfig>,
    interaction: Option<&Arc<dyn InteractionHandler>>,
    sink: &Arc<dyn EventSink>,
    hitl_wait_ms: Option<&mut u64>,
    args: &Value,
) -> (String, bool) {
    let (Some(reg), Some(skills_cfg)) = (registry, cfg) else {
        return ("Skill registry is not configured.".to_string(), true);
    };
    let Some(query) = args.get("query").and_then(Value::as_str) else {
        return ("Missing required `query` argument.".to_string(), true);
    };
    match skills_cfg.remote_search {
        SkillRemoteSearchPolicy::Off => {
            return (
                "Remote skill search is disabled by skills.remote_search = \"off\".".to_string(),
                true,
            );
        }
        SkillRemoteSearchPolicy::Ask => {
            let Some(handler) = interaction else {
                return (
                    "Remote skill search denied: no HITL interaction handler available."
                        .to_string(),
                    true,
                );
            };
            sink.flush().await;
            let req = PermissionRequest {
                tool_name: SEARCH_SKILLS_TOOL_NAME.to_string(),
                action_summary: format!("Search remote skill registries for `{query}`"),
                detail: Some(
                    "Checks configured trusted_orgs and enabled community registries.".to_string(),
                ),
                tier: RiskTier::Tier2,
                session_pattern: None,
            };
            let w0 = Instant::now();
            let decision = handler.confirm_action(req).await;
            if let Some(acc) = hitl_wait_ms {
                *acc = acc.saturating_add(w0.elapsed().as_millis() as u64);
            }
            match decision {
                Ok(PermissionDecision::AllowOnce)
                | Ok(PermissionDecision::AllowSessionPattern(_)) => {}
                Ok(PermissionDecision::Deny) => {
                    return ("Remote skill search was denied by user.".to_string(), true);
                }
                Ok(PermissionDecision::DenyWithReason(reason)) => {
                    return (
                        format!("Remote skill search was denied by user: {reason}"),
                        true,
                    );
                }
                Err(e) => {
                    return (format!("Remote skill search prompt failed: {e}"), true);
                }
            }
        }
        SkillRemoteSearchPolicy::Auto | SkillRemoteSearchPolicy::Manual => {}
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(5);
    match reg.search(query, limit, skills_cfg).await {
        Ok(candidates) if candidates.is_empty() => {
            (format!("No matching skills found for `{query}`."), false)
        }
        Ok(candidates) => {
            let mut lines = vec![format!(
                "Found {} skill candidate(s) for `{query}`:",
                candidates.len()
            )];
            for c in candidates {
                let badge = if c.trusted { "trusted" } else { "community" };
                let scripts = if c.has_scripts { " | has scripts" } else { "" };
                lines.push(format!(
                    "- `{}` [{badge}{scripts}] repo=`{}` path=`{}` — {}",
                    c.id, c.repo, c.skill_path, c.description
                ));
            }
            lines.push(
                "Note: These remote skills are NOT installed yet. Call install_skill(repo=..., skill_path=...) before activate_skill, OR proceed directly if built-in knowledge is sufficient.".to_string(),
            );
            (lines.join("\n"), false)
        }
        Err(e) => (format!("Skill search failed: {e}"), true),
    }
}

async fn run_install_skill(
    skill_manager: Option<&AsyncMutex<SkillManager>>,
    registry: Option<&Arc<dyn SkillRegistry>>,
    cfg: Option<&SkillsConfig>,
    interaction: Option<&Arc<dyn InteractionHandler>>,
    hitl_wait_ms: Option<&mut u64>,
    args: &Value,
) -> (String, bool) {
    let (Some(mgr), Some(reg), Some(skills_cfg)) = (skill_manager, registry, cfg) else {
        return ("Skill installation is not configured.".to_string(), true);
    };
    let Some(repo) = args.get("repo").and_then(Value::as_str) else {
        return ("Missing required `repo` argument.".to_string(), true);
    };
    let Some(skill_path) = args.get("skill_path").and_then(Value::as_str) else {
        return ("Missing required `skill_path` argument.".to_string(), true);
    };
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("project");

    let downloaded = match reg.fetch_skill(repo, skill_path, skills_cfg).await {
        Ok(d) => d,
        Err(e) => return (format!("Failed to download skill: {e}"), true),
    };
    let staged = match StagedSkill::prepare(downloaded) {
        Ok(s) => s,
        Err(e) => return (format!("Failed to stage skill: {e}"), true),
    };

    let Some(handler) = interaction else {
        staged.discard();
        return (
            "Skill install denied: no HITL interaction handler available.".to_string(),
            true,
        );
    };

    let w0 = Instant::now();
    let decision = handler
        .confirm_skill_install(staged.trust_card.clone())
        .await;
    if let Some(acc) = hitl_wait_ms {
        *acc = acc.saturating_add(w0.elapsed().as_millis() as u64);
    }
    match decision {
        Ok(PermissionDecision::AllowOnce) | Ok(PermissionDecision::AllowSessionPattern(_)) => {
            let target_dir = {
                let guard = mgr.lock().await;
                guard.install_target_dir(scope)
            };
            let target_dir = match target_dir {
                Ok(d) => d,
                Err(e) => {
                    staged.discard();
                    return (e.to_string(), true);
                }
            };
            let skill_id = staged.id.clone();
            let sha = staged.commit_sha.clone();
            match staged.commit(&target_dir) {
                Ok(meta) => {
                    let mut guard = mgr.lock().await;
                    guard.register_skill(meta);
                    match guard.activate_skill(&skill_id, None) {
                        Ok(body) => (
                            format!(
                                "Installed skill `{skill_id}` (pinned SHA `{sha}`) into `{}`.\n\n{body}",
                                target_dir.display()
                            ),
                            false,
                        ),
                        Err(_) => (
                            format!(
                                "Installed skill `{skill_id}` (pinned SHA `{sha}`) into `{}`.",
                                target_dir.display()
                            ),
                            false,
                        ),
                    }
                }
                Err(e) => (format!("Failed to commit skill: {e}"), true),
            }
        }
        Ok(PermissionDecision::Deny) => {
            staged.discard();
            (
                "Skill installation was denied by user; staging directory deleted. Proceed without this skill.".to_string(),
                true,
            )
        }
        Ok(PermissionDecision::DenyWithReason(reason)) => {
            staged.discard();
            (
                format!(
                    "Skill installation was denied by user ({reason}); staging directory deleted. Proceed without this skill."
                ),
                true,
            )
        }
        Err(e) => {
            staged.discard();
            (format!("Skill approval prompt failed: {e}"), true)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn recover_from_413(
    model: &str,
    limit_tokens: Option<u64>,
    requested_tokens: Option<u64>,
    session_id: &str,
    role: ModelRole,
    blob_store: Option<&BlobStore>,
    checkpoint_meta: Option<&CheckpointMetadata>,
    workspace_root: &Path,
    context_strategy: &dyn ContextStrategy,
    state: &mut ContextState,
    sink: &Arc<dyn EventSink>,
    seen_read_calls: &mut HashSet<String>,
) -> Result<Vec<Message>, CoreError> {
    let reason = match (requested_tokens, limit_tokens) {
        (Some(req), Some(lim)) => format!(
            "request too large for {model} ({:.1}k > {:.1}k limit); auto-compacting & retrying...",
            req as f64 / 1000.0,
            lim as f64 / 1000.0
        ),
        (None, Some(lim)) => format!(
            "request too large for {model} (limit {:.1}k); auto-compacting & retrying...",
            lim as f64 / 1000.0
        ),
        _ => format!("request too large for {model}; auto-compacting & retrying..."),
    };
    sink.emit(AgentEvent::ProviderRetry {
        role,
        model: model.to_string(),
        status: Some(413),
        delay_ms: 0,
        attempt: 1,
        max_attempts: 1,
        reason,
    })
    .await;

    let fallback_store = BlobStore::for_session(workspace_root, session_id);
    let store_ref = blob_store.unwrap_or(&fallback_store);
    let meta = checkpoint_meta
        .cloned()
        .unwrap_or_else(|| CheckpointMetadata {
            original_goal: state.task_spec.clone(),
            ..Default::default()
        });
    let outcome = aggressive_compact_for_413(
        workspace_root,
        session_id,
        &state.history,
        &meta,
        store_ref,
        limit_tokens,
    )?;
    state.history = outcome.compacted_history;
    seen_read_calls.clear();
    sink.emit(AgentEvent::ContextCompacted {
        before_tokens: outcome.before_tokens,
        after_tokens: outcome.after_tokens,
        checkpoint_path: outcome.checkpoint_path.display().to_string(),
    })
    .await;

    let target_tokens = limit_tokens
        .filter(|l| *l > 0)
        .map(|l| (l.saturating_mul(3) / 4).max(800))
        .unwrap_or(4_500);
    let mut messages = context_strategy.prepare_messages(state);
    if crate::compaction::estimate_messages_tokens(&messages) > target_tokens
        && let Some(repo_map) = &state.repo_map
    {
        let keep_chars = (target_tokens as usize)
            .saturating_mul(2)
            .min(repo_map.len());
        let clipped: String = repo_map.chars().take(keep_chars).collect();
        state.repo_map = Some(format!("{clipped}\n[... repo map clipped for 413 ...]"));
        messages = context_strategy.prepare_messages(state);
    }
    Ok(messages)
}

#[allow(clippy::too_many_arguments)]
async fn run_limit_summary_call(
    active_provider: &Arc<dyn ProviderAdapter>,
    active_model: &str,
    fallback: Option<&(Arc<dyn ProviderAdapter>, String)>,
    mut fallback_used: bool,
    role: ModelRole,
    node: GraphNode,
    session_id: &str,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    prompt_cache_align: bool,
    pricing: &PricingTable,
    baseline_model: &str,
    context_strategy: &dyn ContextStrategy,
    state: &mut ContextState,
    usage: &mut SessionUsage,
    sink: &Arc<dyn EventSink>,
    store: Option<&SessionStore>,
    cancel: &CancellationToken,
    fallback_text: &str,
) -> String {
    let prompt_msg = Message::user_text(
        "Execution limit reached. Do NOT call tools. Briefly summarize: (1) what you completed and verified, and (2) exact remaining unfinished items.",
    );
    if let Some(store) = store {
        let _ = store.append_message(session_id, node.as_str(), &prompt_msg);
    }
    state.history.push(prompt_msg);

    let messages = context_strategy.prepare_messages(state);
    let mut provider = Arc::clone(active_provider);
    let mut model = active_model.to_string();
    let req_started = Instant::now();
    let mut summary = String::new();
    let mut turn_usage;
    let mut ttft_ms;

    'summary_attempt: loop {
        let req = ChatRequest {
            model: model.clone(),
            messages: messages.clone(),
            tools: Vec::new(),
            max_tokens: Some(max_tokens.unwrap_or(1024).min(1024)),
            temperature,
            prompt_cache_align,
        };
        summary.clear();
        turn_usage = TokenUsage::default();
        ttft_ms = None;

        let mut stream = match provider.stream_chat(req, cancel.clone()).await {
            Ok(s) => s,
            Err(err) if err.is_fallback_eligible() && !fallback_used => {
                if let Some((fb_p, fb_model)) = fallback {
                    fallback_used = true;
                    provider = Arc::clone(fb_p);
                    model = fb_model.clone();
                    continue 'summary_attempt;
                }
                return fallback_text.to_string();
            }
            Err(_) => return fallback_text.to_string(),
        };

        let mut retry_fb = false;
        while let Some(item) = stream.next().await {
            match item {
                Ok(ProviderEvent::TextDelta(t)) => {
                    if ttft_ms.is_none() {
                        ttft_ms = Some(req_started.elapsed().as_millis() as u64);
                    }
                    summary.push_str(&t);
                    sink.emit(AgentEvent::TokenDelta {
                        role,
                        text: t,
                        is_thinking: false,
                    })
                    .await;
                }
                Ok(ProviderEvent::ThinkingDelta(t)) => {
                    if ttft_ms.is_none() {
                        ttft_ms = Some(req_started.elapsed().as_millis() as u64);
                    }
                    sink.emit(AgentEvent::TokenDelta {
                        role,
                        text: t,
                        is_thinking: true,
                    })
                    .await;
                }
                Ok(ProviderEvent::Usage(u)) => {
                    turn_usage = u;
                }
                Ok(ProviderEvent::Done { .. }) => break,
                Ok(_) => {}
                Err(e) if e.is_fallback_eligible() && !fallback_used && ttft_ms.is_none() => {
                    if let Some((fb_p, fb_model)) = fallback {
                        fallback_used = true;
                        provider = Arc::clone(fb_p);
                        model = fb_model.clone();
                        retry_fb = true;
                        break;
                    }
                    return if summary.trim().is_empty() {
                        fallback_text.to_string()
                    } else {
                        summary
                    };
                }
                Err(_) => {
                    return if summary.trim().is_empty() {
                        fallback_text.to_string()
                    } else {
                        summary
                    };
                }
            }
        }
        if !retry_fb {
            break 'summary_attempt;
        }
    }

    let total_ms = req_started.elapsed().as_millis() as u64;
    sink.emit(AgentEvent::StepTiming {
        role,
        model,
        ttft_ms: ttft_ms.unwrap_or(total_ms),
        total_ms,
        input_tokens: turn_usage.total_input(),
        output_tokens: turn_usage.output,
        cached_tokens: turn_usage.cache_read,
    })
    .await;

    if turn_usage.total_input() > 0 || turn_usage.output > 0 {
        let baseline_delta =
            pricing.baseline_cost(baseline_model, turn_usage.total_input(), turn_usage.output);
        usage.record(role, &turn_usage, baseline_delta);
        if let Some(store) = store {
            let _ = store.update_usage(session_id, usage);
        }
        sink.emit(AgentEvent::UsageUpdated {
            usage: usage.clone(),
            est_saved_pct: usage.est_saved_pct(),
        })
        .await;
    }

    if !summary.trim().is_empty() {
        let assistant_msg = Message::assistant_text(summary.clone());
        if let Some(store) = store {
            let _ = store.append_message(session_id, node.as_str(), &assistant_msg);
        }
        state.history.push(assistant_msg);
        summary
    } else {
        fallback_text.to_string()
    }
}

async fn emit_and_record_steer(
    msg: &str,
    session_id: &str,
    node: GraphNode,
    state: &mut ContextState,
    store: Option<&SessionStore>,
    sink: &Arc<dyn EventSink>,
) {
    sink.emit(AgentEvent::UserSteered {
        message: msg.to_string(),
    })
    .await;
    let user_msg = Message::user_text(format!("[Mid-run user guidance]: {msg}"));
    if let Some(store) = store {
        let _ = store.append_message(session_id, node.as_str(), &user_msg);
    }
    state.history.push(user_msg);
}

fn compress_with_optional_blob(
    strategy: &dyn ContextStrategy,
    blob_store: Option<&BlobStore>,
    tool_name: &str,
    raw: &str,
    max_inline_tool_chars: usize,
    max_inline_read_file_chars: usize,
) -> (String, usize, Option<String>) {
    let budget = if matches!(tool_name, "read_file" | "read_symbol") {
        max_inline_read_file_chars
    } else {
        max_inline_tool_chars
    };
    if let Some(store) = blob_store
        && let Ok(res) = store.compress_output(tool_name, raw, true, budget)
    {
        return res;
    }
    let (processed, trunc) = strategy.process_tool_output(tool_name, raw);
    (processed, trunc, None)
}

fn canonical_call_hash(tool_name: &str, args: &Value) -> String {
    let canonical = canonicalize_json(args);
    let serialized = serde_json::to_string(&canonical).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(tool_name.as_bytes());
    hasher.update(b":");
    hasher.update(serialized.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect();
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn preview_args(args: &Value) -> String {
    let s = if let Some(path) = args.get("path").and_then(Value::as_str) {
        path.to_string()
    } else if let Some(pat) = args.get("pattern").and_then(Value::as_str) {
        pat.to_string()
    } else if let Some(cmd) = args.get("command").and_then(Value::as_str) {
        cmd.to_string()
    } else {
        args.to_string()
    };
    if s.chars().count() > 64 {
        format!("{}...", s.chars().take(61).collect::<String>())
    } else {
        s
    }
}

fn first_line_summary(text: &str) -> String {
    let non_empty: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return String::new();
    }
    let joined = non_empty.join("\n");
    if non_empty.len() <= 3 && joined.chars().count() <= 240 {
        return joined;
    }
    let line = non_empty[0].trim();
    let extra = non_empty.len().saturating_sub(1);
    let has_line_hdr = line.contains("(lines ") && line.contains(" of ") && line.ends_with(')');
    let suffix = if extra > 0 && !has_line_hdr {
        format!(" (+{extra} lines)")
    } else {
        String::new()
    };
    let max_head = 96usize.saturating_sub(suffix.len());
    if line.chars().count() > max_head {
        format!(
            "{}...{suffix}",
            line.chars()
                .take(max_head.saturating_sub(3))
                .collect::<String>()
        )
    } else {
        format!("{line}{suffix}")
    }
}
