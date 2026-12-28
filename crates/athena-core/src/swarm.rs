use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use athena_providers::{PricingTable, ProviderAdapter};
use athena_sandbox::{SandboxManager, parse_unified_diffs};
use athena_tools::{ToolContext, ToolOutput, ToolPlugin, ToolRegistry};
use athena_types::{
    AgentEvent, GraphNode, ModelConfig, ModelRole, ReviewReport, ReviewVerdict, SandboxConfig,
    SessionUsage, SubagentSpec, SwarmConfig, SwarmWorkerStatus,
};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::CoreError;
use crate::backend::{BackendToolRuntime, LocalBackend};
use crate::context::{ContextState, ContextStrategy};
use crate::events::EventSink;
use crate::loop_runner::{NodeLoopParams, NodeOutcome, run_node_loop};
use crate::verifier::VerifierHook;

const REVIEW_READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "search",
    "ast_outline",
    "git_diff",
    "git_status",
];

const WORKER_DEFAULT_READ_ONLY_TOOLS: &[&str] = &[
    "list_dir",
    "search",
    "read_file",
    "ast_outline",
    "read_symbol",
    "git_status",
    "git_diff",
];

/// Shared execution context passed from `WorkflowEngine` to swarm tools.
/// Workers always receive `swarm_ctx: None` to guarantee zero recursive swarm spawning.
pub struct SwarmContext {
    pub config: SwarmConfig,
    pub workspace_root: PathBuf,
    pub providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>>,
    pub fallback_providers: BTreeMap<ModelRole, (Arc<dyn ProviderAdapter>, String)>,
    pub models: BTreeMap<ModelRole, ModelConfig>,
    pub pricing: PricingTable,
    pub baseline_model: String,
    pub tools: Arc<ToolRegistry>,
    pub context_strategy: Arc<dyn ContextStrategy>,
    pub verifier: Arc<dyn VerifierHook>,
    pub sandbox_config: SandboxConfig,
    pub prompt_cache_align: bool,
    pub block_duplicate_calls: bool,
    pub max_inline_tool_chars: usize,
    pub max_inline_read_file_chars: usize,
    pub max_batch_tool_chars: usize,
    pub sink: Arc<dyn EventSink>,
    /// Serializes brief git worktree add/remove/promote operations to avoid `.git/index.lock` races.
    git_worktree_lock: Arc<AsyncMutex<()>>,
}

impl SwarmContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: SwarmConfig,
        workspace_root: PathBuf,
        providers: BTreeMap<ModelRole, Arc<dyn ProviderAdapter>>,
        fallback_providers: BTreeMap<ModelRole, (Arc<dyn ProviderAdapter>, String)>,
        models: BTreeMap<ModelRole, ModelConfig>,
        pricing: PricingTable,
        baseline_model: String,
        tools: Arc<ToolRegistry>,
        context_strategy: Arc<dyn ContextStrategy>,
        verifier: Arc<dyn VerifierHook>,
        sandbox_config: SandboxConfig,
        prompt_cache_align: bool,
        block_duplicate_calls: bool,
        max_inline_tool_chars: usize,
        max_inline_read_file_chars: usize,
        max_batch_tool_chars: usize,
        sink: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            config,
            workspace_root,
            providers,
            fallback_providers,
            models,
            pricing,
            baseline_model,
            tools,
            context_strategy,
            verifier,
            sandbox_config,
            prompt_cache_align,
            block_duplicate_calls,
            max_inline_tool_chars,
            max_inline_read_file_chars,
            max_batch_tool_chars,
            sink,
            git_worktree_lock: Arc::new(AsyncMutex::new(())),
        }
    }

    fn resolve_role(
        &self,
        requested: ModelRole,
    ) -> Result<(ModelRole, Arc<dyn ProviderAdapter>, &ModelConfig), CoreError> {
        if let (Some(p), Some(m)) = (self.providers.get(&requested), self.models.get(&requested)) {
            return Ok((requested, Arc::clone(p), m));
        }
        if let (Some(p), Some(m)) = (
            self.providers.get(&ModelRole::Coder),
            self.models.get(&ModelRole::Coder),
        ) {
            return Ok((ModelRole::Coder, Arc::clone(p), m));
        }
        Err(CoreError::Backend(
            "no provider configured for swarm worker".into(),
        ))
    }
}

/// Result of a single worker run.
#[derive(Debug, Clone)]
pub struct WorkerOutcome {
    pub worker_id: String,
    pub status: SwarmWorkerStatus,
    pub summary: String,
    pub unified_diff: String,
    pub usage: SessionUsage,
    pub elapsed_ms: u64,
}

/// Result of a parallel `swarm_map` run.
#[derive(Debug, Clone)]
pub struct SwarmMapResult {
    pub workers: Vec<WorkerOutcome>,
    pub conflicts: Vec<String>,
    pub verifier_passed: bool,
    pub merged_diff: String,
    pub total_usage: SessionUsage,
    pub summary: String,
}

/// Result of a speculative best-of-N `swarm_race` run.
#[derive(Debug, Clone)]
pub struct SwarmRaceResult {
    pub winner_id: Option<String>,
    pub winner_strategy: Option<String>,
    pub winning_diff: String,
    pub workers: Vec<WorkerOutcome>,
    pub total_usage: SessionUsage,
    pub summary: String,
}

/// Shared atomic cost ceiling enforced across all concurrent swarm workers.
pub struct SharedSwarmBudget {
    spent_micros: AtomicU64,
    limit_micros: u64,
    exceeded: AtomicBool,
    cancel: CancellationToken,
}

impl SharedSwarmBudget {
    pub fn new(max_cost_usd: f64, cancel: CancellationToken) -> Self {
        let limit_micros = if max_cost_usd.is_finite() && max_cost_usd > 0.0 {
            (max_cost_usd * 1_000_000.0).round() as u64
        } else {
            u64::MAX
        };
        Self {
            spent_micros: AtomicU64::new(0),
            limit_micros,
            exceeded: AtomicBool::new(false),
            cancel,
        }
    }

    pub fn is_exceeded(&self) -> bool {
        self.exceeded.load(Ordering::SeqCst)
    }

    pub fn spent_usd(&self) -> f64 {
        self.spent_micros.load(Ordering::SeqCst) as f64 / 1_000_000.0
    }

    /// Charges `delta_usd` atomically. Cancels the swarm immediately if total hits or exceeds limit.
    pub fn record_cost_delta(&self, delta_usd: f64) -> bool {
        if delta_usd <= 0.0 || !delta_usd.is_finite() {
            return self.is_exceeded();
        }
        let add_micros = (delta_usd * 1_000_000.0).round() as u64;
        let prev = self.spent_micros.fetch_add(add_micros, Ordering::SeqCst);
        let total = prev.saturating_add(add_micros);
        if total >= self.limit_micros {
            self.exceeded.store(true, Ordering::SeqCst);
            self.cancel.cancel();
            return true;
        }
        false
    }
}

/// Validates that all workers in a parallel `swarm_map` batch have strictly disjoint `owned_paths`.
pub fn validate_disjoint_ownership(tasks: &[SubagentSpec]) -> Result<(), String> {
    if tasks.is_empty() {
        return Err("swarm_map requires at least one task".to_string());
    }
    let mut seen_ids = BTreeSet::new();
    let mut normalized: Vec<(&str, Vec<PathBuf>)> = Vec::with_capacity(tasks.len());

    for task in tasks {
        if task.id.trim().is_empty() {
            return Err("swarm worker id must not be empty".to_string());
        }
        if !seen_ids.insert(task.id.as_str()) {
            return Err(format!("duplicate swarm worker id `{}`", task.id));
        }
        if tasks.len() > 1 && task.owned_paths.is_empty() {
            return Err(format!(
                "worker `{}` must declare non-empty owned_paths for parallel swarm_map",
                task.id
            ));
        }
        let mut norm_paths = Vec::with_capacity(task.owned_paths.len());
        for raw in &task.owned_paths {
            let norm = normalize_rel_path(raw)?;
            norm_paths.push(norm);
        }
        normalized.push((task.id.as_str(), norm_paths));
    }

    for i in 0..normalized.len() {
        for j in (i + 1)..normalized.len() {
            let (id_a, paths_a) = &normalized[i];
            let (id_b, paths_b) = &normalized[j];
            for pa in paths_a {
                for pb in paths_b {
                    if paths_overlap(pa, pb) {
                        return Err(format!(
                            "overlapping owned_paths between `{id_a}` (`{}`) and `{id_b}` (`{}`)",
                            pa.display(),
                            pb.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn normalize_rel_path(raw: &Path) -> Result<PathBuf, String> {
    if raw.is_absolute() {
        return Err(format!(
            "owned_path `{}` must be workspace-relative",
            raw.display()
        ));
    }
    let mut out = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "owned_path `{}` must not escape workspace",
                    raw.display()
                ));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err("owned_path must not be empty or `.`".to_string());
    }
    Ok(out)
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn path_is_within_owned(candidate: &str, owned: &[PathBuf]) -> bool {
    if owned.is_empty() {
        return true;
    }
    let Ok(norm) = normalize_rel_path(Path::new(candidate)) else {
        return false;
    };
    owned.iter().any(|o| norm == *o || norm.starts_with(o))
}

/// Wraps mutating file tools (`write_file`, `edit_file`) to enforce a worker's `owned_paths` lock.
struct ScopedWriteTool {
    inner: Arc<dyn ToolPlugin>,
    owned_paths: Vec<PathBuf>,
}

#[async_trait]
impl ToolPlugin for ScopedWriteTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn schema(&self) -> Value {
        self.inner.schema()
    }

    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        args: Value,
    ) -> Result<ToolOutput, athena_tools::ToolError> {
        let rel = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !path_is_within_owned(rel, &self.owned_paths) {
            let allowed: Vec<String> = self
                .owned_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            return Ok(ToolOutput::err(format!(
                "Write scope violation: `{rel}` is outside owned_paths [{}]",
                allowed.join(", ")
            )));
        }
        self.inner.execute(ctx, args).await
    }
}

/// Channel sink forwarding worker progress/cost into `SharedSwarmBudget` and parent `EventSink`
/// while suppressing raw worker token streaming noise.
struct SwarmWorkerSink {
    worker_id: String,
    label: String,
    max_steps: usize,
    started: Instant,
    step: AtomicUsize,
    tokens: AtomicU64,
    cost_micros: AtomicU64,
    budget: Arc<SharedSwarmBudget>,
    parent_sink: Arc<dyn EventSink>,
}

impl SwarmWorkerSink {
    fn new(
        worker_id: String,
        label: String,
        max_steps: usize,
        budget: Arc<SharedSwarmBudget>,
        parent_sink: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            worker_id,
            label,
            max_steps,
            started: Instant::now(),
            step: AtomicUsize::new(0),
            tokens: AtomicU64::new(0),
            cost_micros: AtomicU64::new(0),
            budget,
            parent_sink,
        }
    }

    async fn emit_status(&self, status: SwarmWorkerStatus) {
        self.parent_sink
            .emit(AgentEvent::SwarmWorkerUpdated {
                worker_id: self.worker_id.clone(),
                label: self.label.clone(),
                status,
                step: self.step.load(Ordering::SeqCst),
                max_steps: self.max_steps,
                tokens: self.tokens.load(Ordering::SeqCst),
                cost_usd: self.cost_micros.load(Ordering::SeqCst) as f64 / 1_000_000.0,
                elapsed_ms: self.started.elapsed().as_millis() as u64,
            })
            .await;
    }
}

#[async_trait]
impl EventSink for SwarmWorkerSink {
    async fn emit(&self, event: AgentEvent) {
        match event {
            AgentEvent::ToolBatchStarted { .. } => {
                self.step.fetch_add(1, Ordering::SeqCst);
                self.emit_status(SwarmWorkerStatus::Running).await;
            }
            AgentEvent::UsageUpdated { usage, .. } => {
                let total_tok = usage.total.total_input() + usage.total.output;
                self.tokens.store(total_tok, Ordering::SeqCst);
                let new_micros = (usage.total.cost_usd.max(0.0) * 1_000_000.0).round() as u64;
                let prev_micros = self.cost_micros.swap(new_micros, Ordering::SeqCst);
                if new_micros > prev_micros {
                    let delta = (new_micros - prev_micros) as f64 / 1_000_000.0;
                    self.budget.record_cost_delta(delta);
                }
                self.emit_status(SwarmWorkerStatus::Running).await;
            }
            _ => {}
        }
    }
}

fn build_worker_tools(base: &ToolRegistry, spec: &SubagentSpec) -> Arc<ToolRegistry> {
    let mut reg = ToolRegistry::default();
    let allow_all_default = spec.allowed_tools.is_empty();
    let read_only_default = !spec.isolated_sandbox && spec.owned_paths.is_empty();

    for def in base.definitions() {
        let name = def.name;
        if matches!(
            name.as_str(),
            "spawn_subagent" | "swarm_map" | "swarm_race" | "review_diff" | "ask_user"
        ) {
            continue;
        }
        let allowed = if allow_all_default {
            if read_only_default {
                WORKER_DEFAULT_READ_ONLY_TOOLS.contains(&name.as_str())
            } else {
                true
            }
        } else {
            spec.allowed_tools.iter().any(|t| t == &name)
        };
        if !allowed {
            continue;
        }
        let Some(plugin) = base.get(&name) else {
            continue;
        };
        if !spec.owned_paths.is_empty() && matches!(name.as_str(), "write_file" | "edit_file") {
            let owned: Vec<PathBuf> = spec
                .owned_paths
                .iter()
                .filter_map(|p| normalize_rel_path(p).ok())
                .collect();
            reg.register(Arc::new(ScopedWriteTool {
                inner: plugin,
                owned_paths: owned,
            }));
        } else {
            reg.register(plugin);
        }
    }
    Arc::new(reg)
}

fn short_worker_label(spec: &SubagentSpec) -> String {
    if let Some(first) = spec.owned_paths.first() {
        let name = first
            .file_stem()
            .or_else(|| first.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(&spec.id);
        return name.to_string();
    }
    spec.id.clone()
}

fn merge_usage(dst: &mut SessionUsage, src: &SessionUsage) {
    for (role, tok) in &src.by_role {
        dst.record(*role, tok, 0.0);
    }
    dst.baseline_cost_usd += src.baseline_cost_usd;
}

/// Deterministic, budget-capped, worktree-isolated swarm orchestrator.
pub struct SwarmOrchestrator;

impl SwarmOrchestrator {
    /// Delegates a single focused subtask with a fresh small context window.
    pub async fn spawn_subagent(
        ctx: &Arc<SwarmContext>,
        spec: SubagentSpec,
        parent_cancel: CancellationToken,
    ) -> Result<WorkerOutcome, CoreError> {
        let cancel = parent_cancel.child_token();
        let budget = Arc::new(SharedSwarmBudget::new(
            spec.max_cost_usd.min(ctx.config.max_swarm_cost_usd),
            cancel.clone(),
        ));
        ctx.sink
            .emit(AgentEvent::SwarmStarted {
                topology: "subagent".to_string(),
                worker_ids: vec![spec.id.clone()],
            })
            .await;

        let (outcome, maybe_sb_id) = run_single_worker(ctx, &spec, budget, cancel).await;
        if let Some(sb_id) = maybe_sb_id {
            let _g = ctx.git_worktree_lock.lock().await;
            let _ = SandboxManager::new(&ctx.workspace_root).discard(&sb_id);
        }
        Ok(outcome)
    }

    /// Parallel divide-and-conquer across disjoint `owned_paths` in isolated git worktrees.
    /// Rejects overlapping ownership BEFORE spawning any worker or worktree.
    pub async fn swarm_map(
        ctx: &Arc<SwarmContext>,
        tasks: Vec<SubagentSpec>,
        parent_cancel: CancellationToken,
    ) -> Result<SwarmMapResult, CoreError> {
        if let Err(reason) = validate_disjoint_ownership(&tasks) {
            return Err(CoreError::Backend(reason));
        }

        let worker_ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
        ctx.sink
            .emit(AgentEvent::SwarmStarted {
                topology: "map".to_string(),
                worker_ids,
            })
            .await;

        let swarm_cancel = parent_cancel.child_token();
        let budget = Arc::new(SharedSwarmBudget::new(
            ctx.config.max_swarm_cost_usd,
            swarm_cancel.clone(),
        ));
        let sem = Arc::new(Semaphore::new(ctx.config.max_concurrency.max(1)));
        let mut handles = Vec::with_capacity(tasks.len());

        for mut spec in tasks {
            spec.isolated_sandbox = true;
            if spec.max_steps == 0 {
                spec.max_steps = ctx.config.default_worker_steps.max(1);
            }
            let c = Arc::clone(ctx);
            let b = Arc::clone(&budget);
            let cancel = swarm_cancel.clone();
            let permit_sem = Arc::clone(&sem);
            handles.push(tokio::spawn(async move {
                let Ok(_permit) = permit_sem.acquire_owned().await else {
                    return (
                        spec.clone(),
                        WorkerOutcome {
                            worker_id: spec.id,
                            status: SwarmWorkerStatus::Cancelled,
                            summary: "Swarm semaphore closed.".into(),
                            unified_diff: String::new(),
                            usage: SessionUsage::default(),
                            elapsed_ms: 0,
                        },
                        None,
                    );
                };
                let (mut outcome, maybe_sb) = run_single_worker(&c, &spec, b, cancel).await;

                // Verify worker diff did not touch files outside declared `owned_paths`.
                if outcome.status == SwarmWorkerStatus::Succeeded
                    && !outcome.unified_diff.is_empty()
                {
                    let owned_norm: Vec<PathBuf> = spec
                        .owned_paths
                        .iter()
                        .filter_map(|p| normalize_rel_path(p).ok())
                        .collect();
                    for diff in parse_unified_diffs(&outcome.unified_diff) {
                        if !path_is_within_owned(&diff.path, &owned_norm) {
                            outcome.status = SwarmWorkerStatus::Failed;
                            outcome.summary = format!(
                                "Out-of-scope file modified by `{}`: `{}`",
                                spec.id, diff.path
                            );
                            break;
                        }
                    }
                }
                (spec, outcome, maybe_sb)
            }));
        }

        let mut workers = Vec::with_capacity(handles.len());
        let mut sandbox_ids = Vec::new();
        let mut total_usage = SessionUsage::default();
        for h in handles {
            let (_spec, outcome, maybe_sb) = h
                .await
                .map_err(|e| CoreError::Backend(format!("swarm worker panic: {e}")))?;
            merge_usage(&mut total_usage, &outcome.usage);
            if let Some(sb) = maybe_sb {
                sandbox_ids.push(sb);
            }
            workers.push(outcome);
        }

        // Always clean up all worker worktrees.
        {
            let _g = ctx.git_worktree_lock.lock().await;
            let mgr = SandboxManager::new(&ctx.workspace_root);
            for sb_id in &sandbox_ids {
                let _ = mgr.discard(sb_id);
            }
        }

        if budget.is_exceeded() {
            let summary = format!(
                "Swarm halted: shared budget exceeded (${:.4} / ${:.2}).",
                budget.spent_usd(),
                ctx.config.max_swarm_cost_usd
            );
            ctx.sink
                .emit(AgentEvent::SwarmMerged {
                    conflicts: Vec::new(),
                    passed: false,
                    summary: summary.clone(),
                })
                .await;
            return Ok(SwarmMapResult {
                workers,
                conflicts: Vec::new(),
                verifier_passed: false,
                merged_diff: String::new(),
                total_usage,
                summary,
            });
        }

        if swarm_cancel.is_cancelled() {
            let summary = "Swarm cancelled before merge.".to_string();
            ctx.sink
                .emit(AgentEvent::SwarmMerged {
                    conflicts: Vec::new(),
                    passed: false,
                    summary: summary.clone(),
                })
                .await;
            return Ok(SwarmMapResult {
                workers,
                conflicts: Vec::new(),
                verifier_passed: false,
                merged_diff: String::new(),
                total_usage,
                summary,
            });
        }

        if let Some(failed) = workers
            .iter()
            .find(|w| w.status != SwarmWorkerStatus::Succeeded)
        {
            let summary = format!(
                "Swarm aborted before merge: worker `{}` {:?} ({})",
                failed.worker_id, failed.status, failed.summary
            );
            ctx.sink
                .emit(AgentEvent::SwarmMerged {
                    conflicts: Vec::new(),
                    passed: false,
                    summary: summary.clone(),
                })
                .await;
            return Ok(SwarmMapResult {
                workers,
                conflicts: Vec::new(),
                verifier_passed: false,
                merged_diff: String::new(),
                total_usage,
                summary,
            });
        }

        // Merge all worker diffs into a clean staging worktree and run unified VerifierHook.
        let mgr = SandboxManager::new(&ctx.workspace_root);
        let staging_info = {
            let _g = ctx.git_worktree_lock.lock().await;
            mgr.fork(Some("swarm-merge"))
                .map_err(|e| CoreError::Backend(e.to_string()))?
        };
        let mut conflicts = Vec::new();
        for w in &workers {
            if w.unified_diff.trim().is_empty() {
                continue;
            }
            if let Err(err) = apply_patch_in_dir(&staging_info.path, &w.unified_diff, &w.worker_id)
            {
                conflicts.push(format!("{}: {err}", w.worker_id));
            }
        }

        let (verifier_passed, merged_diff, summary) = if !conflicts.is_empty() {
            // Self-heal: attempt 1 targeted conflict-resolver worker inside the staging worktree.
            let diffs_summary: String = workers
                .iter()
                .filter(|w| !w.unified_diff.trim().is_empty())
                .map(|w| {
                    format!(
                        "### Worker `{}`\n```diff\n{}\n```",
                        w.worker_id, w.unified_diff
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            let resolver_spec = SubagentSpec {
                id: "conflict-resolver".to_string(),
                role: ModelRole::Coder,
                goal: format!(
                    "Resolve these swarm merge conflict(s) cleanly inside the current staging worktree.\n\
Conflicts: {}\n\n{}\n\nApply only the combined intended edits so all worker changes coexist cleanly.",
                    conflicts.join("; "),
                    diffs_summary
                ),
                owned_paths: Vec::new(),
                allowed_tools: vec![
                    "list_dir".into(),
                    "read_file".into(),
                    "edit_file".into(),
                    "write_file".into(),
                    "search".into(),
                    "git_status".into(),
                    "git_diff".into(),
                ],
                isolated_sandbox: false,
                max_steps: 8,
                max_cost_usd: ctx.config.max_swarm_cost_usd.min(0.50),
            };
            let staging_ctx = Arc::new(SwarmContext {
                config: ctx.config.clone(),
                workspace_root: staging_info.path.clone(),
                providers: ctx.providers.clone(),
                fallback_providers: ctx.fallback_providers.clone(),
                models: ctx.models.clone(),
                pricing: ctx.pricing.clone(),
                baseline_model: ctx.baseline_model.clone(),
                tools: Arc::clone(&ctx.tools),
                context_strategy: Arc::clone(&ctx.context_strategy),
                verifier: Arc::clone(&ctx.verifier),
                sandbox_config: ctx.sandbox_config.clone(),
                prompt_cache_align: ctx.prompt_cache_align,
                block_duplicate_calls: ctx.block_duplicate_calls,
                max_inline_tool_chars: ctx.max_inline_tool_chars,
                max_inline_read_file_chars: ctx.max_inline_read_file_chars,
                max_batch_tool_chars: ctx.max_batch_tool_chars,
                sink: Arc::clone(&ctx.sink),
                git_worktree_lock: Arc::clone(&ctx.git_worktree_lock),
            });
            let (resolver_out, _) = run_single_worker(
                &staging_ctx,
                &resolver_spec,
                Arc::clone(&budget),
                swarm_cancel.clone(),
            )
            .await;
            merge_usage(&mut total_usage, &resolver_out.usage);

            if resolver_out.status == SwarmWorkerStatus::Succeeded {
                let staging_backend = LocalBackend::new(&staging_info.path)?;
                let verify_res = ctx.verifier.run(&staging_backend).await?;
                let all_ok = verify_res.iter().all(|r| r.passed);
                let combined_diff = mgr.diff(&staging_info.id).unwrap_or_default();
                if all_ok {
                    let _g = ctx.git_worktree_lock.lock().await;
                    match mgr.promote(&staging_info.id) {
                        Ok(_) => {
                            conflicts.clear();
                            (
                                true,
                                combined_diff,
                                format!(
                                    "Self-healed merge conflict(s) and promoted {} worker(s) cleanly.",
                                    workers.len()
                                ),
                            )
                        }
                        Err(e) => {
                            let _ = mgr.discard(&staging_info.id);
                            (false, String::new(), format!("Promote failed: {e}"))
                        }
                    }
                } else {
                    let _g = ctx.git_worktree_lock.lock().await;
                    let _ = mgr.discard(&staging_info.id);
                    (
                        false,
                        combined_diff,
                        format!(
                            "Conflict resolver ran, but unified verifier still failed ({}).",
                            conflicts.join("; ")
                        ),
                    )
                }
            } else {
                let _g = ctx.git_worktree_lock.lock().await;
                let _ = mgr.discard(&staging_info.id);
                (
                    false,
                    String::new(),
                    format!("Swarm merge conflict(s): {}", conflicts.join("; ")),
                )
            }
        } else {
            let staging_backend = LocalBackend::new(&staging_info.path)?;
            let verify_res = ctx.verifier.run(&staging_backend).await?;
            let all_ok = verify_res.iter().all(|r| r.passed);
            let combined_diff = mgr.diff(&staging_info.id).unwrap_or_default();
            if all_ok {
                let _g = ctx.git_worktree_lock.lock().await;
                match mgr.promote(&staging_info.id) {
                    Ok(_) => (
                        true,
                        combined_diff,
                        format!(
                            "Merged {} worker(s) cleanly and passed verification.",
                            workers.len()
                        ),
                    ),
                    Err(e) => {
                        let _ = mgr.discard(&staging_info.id);
                        (false, String::new(), format!("Promote failed: {e}"))
                    }
                }
            } else {
                let failed_cmd = verify_res
                    .iter()
                    .find(|r| !r.passed)
                    .map(|r| r.command.as_str())
                    .unwrap_or("verifier");
                let _g = ctx.git_worktree_lock.lock().await;
                let _ = mgr.discard(&staging_info.id);
                (
                    false,
                    combined_diff,
                    format!("Swarm merged cleanly, but verifier `{failed_cmd}` failed."),
                )
            }
        };

        ctx.sink
            .emit(AgentEvent::SwarmMerged {
                conflicts: conflicts.clone(),
                passed: verifier_passed,
                summary: summary.clone(),
            })
            .await;

        Ok(SwarmMapResult {
            workers,
            conflicts,
            verifier_passed,
            merged_diff,
            total_usage,
            summary,
        })
    }

    /// Speculative best-of-N race in isolated worktrees.
    /// The first worker whose `VerifierHook` passes cancels all losing workers immediately.
    pub async fn swarm_race(
        ctx: &Arc<SwarmContext>,
        goal: String,
        strategies: Vec<String>,
        max_steps: Option<usize>,
        parent_cancel: CancellationToken,
    ) -> Result<SwarmRaceResult, CoreError> {
        let strats = if strategies.len() >= 2 {
            strategies
        } else {
            vec![
                "Direct minimal fix".to_string(),
                "Alternative root-cause fix".to_string(),
            ]
        };
        let worker_ids: Vec<String> = (1..=strats.len()).map(|i| format!("r{i}")).collect();
        ctx.sink
            .emit(AgentEvent::SwarmStarted {
                topology: "race".to_string(),
                worker_ids: worker_ids.clone(),
            })
            .await;

        let race_cancel = parent_cancel.child_token();
        let budget = Arc::new(SharedSwarmBudget::new(
            ctx.config.max_swarm_cost_usd,
            race_cancel.clone(),
        ));
        let sem = Arc::new(Semaphore::new(ctx.config.max_concurrency.max(1)));
        let steps_cap = max_steps.unwrap_or(ctx.config.default_worker_steps).max(1);
        let (win_tx, mut win_rx) = mpsc::unbounded_channel::<(String, String, String, String)>();
        let mut handles = Vec::with_capacity(strats.len());

        for (i, strategy) in strats.into_iter().enumerate() {
            let wid = worker_ids[i].clone();
            let spec = SubagentSpec {
                id: wid.clone(),
                role: ModelRole::Coder,
                goal: format!("{goal}\n\nStrategy: {strategy}"),
                owned_paths: Vec::new(),
                allowed_tools: Vec::new(),
                isolated_sandbox: true,
                max_steps: steps_cap,
                max_cost_usd: ctx.config.max_swarm_cost_usd,
            };
            let c = Arc::clone(ctx);
            let b = Arc::clone(&budget);
            let cancel = race_cancel.clone();
            let permit_sem = Arc::clone(&sem);
            let tx = win_tx.clone();
            handles.push(tokio::spawn(async move {
                let Ok(_permit) = permit_sem.acquire_owned().await else {
                    return (
                        WorkerOutcome {
                            worker_id: wid,
                            status: SwarmWorkerStatus::Cancelled,
                            summary: "Cancelled before start.".into(),
                            unified_diff: String::new(),
                            usage: SessionUsage::default(),
                            elapsed_ms: 0,
                        },
                        None,
                    );
                };
                let (mut outcome, maybe_sb) = run_single_worker(&c, &spec, b, cancel.clone()).await;
                if outcome.status == SwarmWorkerStatus::Succeeded
                    && !cancel.is_cancelled()
                    && let Some(ref sb_id) = maybe_sb
                {
                    let sb_path = c.workspace_root.join(".athena/sandboxes").join(sb_id);
                    if let Ok(sb_backend) = LocalBackend::new(&sb_path)
                        && let Ok(verify_res) = c.verifier.run(&sb_backend).await
                        && verify_res.iter().all(|r| r.passed)
                    {
                        let _ = tx.send((
                            wid.clone(),
                            strategy,
                            sb_id.clone(),
                            outcome.unified_diff.clone(),
                        ));
                        // Immediately cancel losing workers to save tokens!
                        cancel.cancel();
                    } else {
                        outcome.status = SwarmWorkerStatus::Failed;
                        outcome.summary = "Verifier failed inside race worktree.".into();
                    }
                }
                (outcome, maybe_sb)
            }));
        }
        drop(win_tx);

        // Wait for all tasks to finish (losers abort promptly once winner cancels race_cancel).
        let mut workers = Vec::with_capacity(handles.len());
        let mut all_sandboxes = Vec::new();
        let mut total_usage = SessionUsage::default();
        for h in handles {
            let (outcome, maybe_sb) = h
                .await
                .map_err(|e| CoreError::Backend(format!("race worker panic: {e}")))?;
            merge_usage(&mut total_usage, &outcome.usage);
            if let Some(sb) = maybe_sb {
                all_sandboxes.push(sb);
            }
            workers.push(outcome);
        }

        let winner = win_rx.try_recv().ok();
        let mgr = SandboxManager::new(&ctx.workspace_root);
        let (winner_id, winner_strategy, winning_diff, summary) =
            if let Some((wid, strat, sb_id, wdiff)) = winner {
                let _g = ctx.git_worktree_lock.lock().await;
                for other in &all_sandboxes {
                    if other != &sb_id {
                        let _ = mgr.discard(other);
                    }
                }
                match mgr.promote(&sb_id) {
                    Ok(_) => (
                        Some(wid.clone()),
                        Some(strat.clone()),
                        wdiff,
                        format!(
                            "Race winner `{wid}` ({strat}) passed verification and was promoted."
                        ),
                    ),
                    Err(e) => {
                        let _ = mgr.discard(&sb_id);
                        (
                            None,
                            None,
                            String::new(),
                            format!("Winner promote failed: {e}"),
                        )
                    }
                }
            } else {
                let _g = ctx.git_worktree_lock.lock().await;
                for sb in &all_sandboxes {
                    let _ = mgr.discard(sb);
                }
                let reason = if budget.is_exceeded() {
                    format!(
                        "Race halted: shared budget exceeded (${:.4} / ${:.2}).",
                        budget.spent_usd(),
                        ctx.config.max_swarm_cost_usd
                    )
                } else {
                    "No race worker passed verification.".to_string()
                };
                (None, None, String::new(), reason)
            };

        ctx.sink
            .emit(AgentEvent::SwarmMerged {
                conflicts: Vec::new(),
                passed: winner_id.is_some(),
                summary: summary.clone(),
            })
            .await;

        Ok(SwarmRaceResult {
            winner_id,
            winner_strategy,
            winning_diff,
            workers,
            total_usage,
            summary,
        })
    }

    /// Runs a fresh-context, read-only adversarial critic subagent against requirements,
    /// current `git diff`, and verifier output.
    pub async fn review_diff(
        ctx: &Arc<SwarmContext>,
        requirements: String,
        diff_override: Option<String>,
        verifier_output: Option<String>,
        parent_cancel: CancellationToken,
    ) -> Result<(ReviewReport, SessionUsage), CoreError> {
        let diff_text = match diff_override {
            Some(d) => d,
            None => Command::new("git")
                .args(["diff"])
                .current_dir(&ctx.workspace_root)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default(),
        };
        let verifier_text = verifier_output.unwrap_or_else(|| "(not provided)".to_string());

        let goal = format!(
            "Review ONLY the diff below against the original requirements and verifier output.\n\
Check for: unverified claims, missing requirement coverage, security issues (SSRF, auth bypass, secret leaks), and edge-case bugs.\n\
Respond ONLY with JSON matching: {{\"verdict\":\"pass\"|\"actionable_issues\",\"summary\":\"...\",\"findings\":[{{\"severity\":\"high|medium|low\",\"file\":\"path\",\"detail\":\"...\"}}]}}\n\n\
## Requirements\n{requirements}\n\n\
## Diff\n```diff\n{diff_text}\n```\n\n\
## Verifier Output\n```\n{verifier_text}\n```"
        );
        let spec = SubagentSpec {
            id: "critic".to_string(),
            role: ModelRole::Coder,
            goal,
            owned_paths: Vec::new(),
            allowed_tools: REVIEW_READ_ONLY_TOOLS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            isolated_sandbox: false,
            max_steps: 5,
            max_cost_usd: ctx.config.max_swarm_cost_usd.min(0.50),
        };
        let outcome = Self::spawn_subagent(ctx, spec, parent_cancel).await?;
        let report = parse_review_report(&outcome.summary);
        Ok((report, outcome.usage))
    }
}

fn run_single_worker<'a>(
    ctx: &'a Arc<SwarmContext>,
    spec: &'a SubagentSpec,
    budget: Arc<SharedSwarmBudget>,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (WorkerOutcome, Option<String>)> + Send + 'a>>
{
    Box::pin(async move {
        let started = Instant::now();
        let label = short_worker_label(spec);
        let max_steps = spec.max_steps.max(1);
        let worker_sink = Arc::new(SwarmWorkerSink::new(
            spec.id.clone(),
            label,
            max_steps,
            Arc::clone(&budget),
            Arc::clone(&ctx.sink),
        ));
        worker_sink.emit_status(SwarmWorkerStatus::Running).await;

        let (role, provider, model_cfg) = match ctx.resolve_role(spec.role) {
            Ok(triple) => triple,
            Err(e) => {
                worker_sink.emit_status(SwarmWorkerStatus::Failed).await;
                return (
                    WorkerOutcome {
                        worker_id: spec.id.clone(),
                        status: SwarmWorkerStatus::Failed,
                        summary: e.to_string(),
                        unified_diff: String::new(),
                        usage: SessionUsage::default(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    },
                    None,
                );
            }
        };

        let (work_root, maybe_sb_id) = if spec.isolated_sandbox {
            let fork_res = {
                let _g = ctx.git_worktree_lock.lock().await;
                SandboxManager::new(&ctx.workspace_root).fork(Some(&spec.id))
            };
            match fork_res {
                Ok(info) => (info.path, Some(info.id)),
                Err(e) => {
                    worker_sink.emit_status(SwarmWorkerStatus::Failed).await;
                    return (
                        WorkerOutcome {
                            worker_id: spec.id.clone(),
                            status: SwarmWorkerStatus::Failed,
                            summary: format!("Failed to fork sandbox: {e}"),
                            unified_diff: String::new(),
                            usage: SessionUsage::default(),
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        },
                        None,
                    );
                }
            }
        } else {
            (ctx.workspace_root.clone(), None)
        };

        let backend = match LocalBackend::new(&work_root) {
            Ok(b) => Arc::new(b),
            Err(e) => {
                worker_sink.emit_status(SwarmWorkerStatus::Failed).await;
                return (
                    WorkerOutcome {
                        worker_id: spec.id.clone(),
                        status: SwarmWorkerStatus::Failed,
                        summary: e.to_string(),
                        unified_diff: String::new(),
                        usage: SessionUsage::default(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    },
                    maybe_sb_id,
                );
            }
        };

        let worker_tools = build_worker_tools(&ctx.tools, spec);
        let tool_ctx = ToolContext::new(Arc::new(BackendToolRuntime::new(backend)))
            .with_sandbox_config(ctx.sandbox_config.clone());

        let scope_note = if spec.owned_paths.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = spec
                .owned_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            format!(
                "\nYou may ONLY create/modify files under: {}",
                list.join(", ")
            )
        };
        let system_prompt = format!(
            "You are Athena Swarm Worker `{}`. Complete ONLY your narrow assigned goal cleanly and concisely.{scope_note}",
            spec.id
        );
        let mut state = ContextState {
            system_prompt,
            repo_map: None,
            task_spec: spec.goal.clone(),
            packet: None,
            attachments: Vec::new(),
            history: Vec::new(),
        };
        let mut usage = SessionUsage::default();
        let read_only_only = !spec.isolated_sandbox && spec.owned_paths.is_empty();
        let worker_max_cost = spec.max_cost_usd.min(ctx.config.max_swarm_cost_usd);

        let loop_res = run_node_loop(NodeLoopParams {
            session_id: &format!("swarm-{}", spec.id),
            node: GraphNode::Code,
            role,
            model: &model_cfg.model,
            max_tokens: model_cfg.max_tokens,
            temperature: model_cfg.temperature,
            provider,
            fallback: ctx.fallback_providers.get(&role).cloned(),
            pricing: &ctx.pricing,
            baseline_model: &ctx.baseline_model,
            tools: worker_tools,
            read_only_only,
            tool_allowlist: None,
            scout_delegate: None,
            tool_ctx: &tool_ctx,
            context_strategy: ctx.context_strategy.as_ref(),
            blob_store: None,
            max_inline_tool_chars: ctx.max_inline_tool_chars,
            max_inline_read_file_chars: ctx.max_inline_read_file_chars,
            max_batch_tool_chars: ctx.max_batch_tool_chars,
            max_request_tokens: model_cfg.max_request_tokens,
            context_window: model_cfg.effective_context_window(),
            compaction_threshold_pct: 90,
            compaction_max_tokens: 0,
            keep_recent_turns: 2,
            checkpoint_meta: None,
            skill_manager: None,
            skill_registry: None,
            skills_config: None,
            interaction: None,
            allowlist: None,
            auto_allow_tier1: spec.isolated_sandbox,
            state: &mut state,
            prompt_cache_align: ctx.prompt_cache_align,
            block_duplicate_calls: ctx.block_duplicate_calls,
            max_steps,
            max_task_cost_usd: worker_max_cost,
            usage: &mut usage,
            sink: worker_sink.clone(),
            store: None,
            cancel: cancel.clone(),
            turn_control: None,
            progress_notes: None,
            hitl_wait_ms: None,
            verification_tracker: None,
            hook_runner: None,
            swarm_ctx: None,
            tools_config: None,
            preactivated_groups: Vec::new(),
        })
        .await;

        let (status, summary) = match loop_res {
            Ok(NodeOutcome::Finished { final_text, .. }) => {
                if budget.is_exceeded() || cancel.is_cancelled() {
                    (SwarmWorkerStatus::Cancelled, "Cancelled by swarm.".into())
                } else {
                    (SwarmWorkerStatus::Succeeded, final_text)
                }
            }
            Ok(NodeOutcome::BudgetExceeded { summary }) => {
                budget.record_cost_delta(ctx.config.max_swarm_cost_usd);
                (SwarmWorkerStatus::Failed, summary)
            }
            Ok(NodeOutcome::StepLimitReached { last_text, .. }) => (
                SwarmWorkerStatus::Failed,
                format!("Step limit reached: {last_text}"),
            ),
            Ok(NodeOutcome::Cancelled) => (SwarmWorkerStatus::Cancelled, "Cancelled.".into()),
            Err(e) => (SwarmWorkerStatus::Failed, e.to_string()),
        };

        let unified_diff = if let Some(ref sb_id) = maybe_sb_id {
            SandboxManager::new(&ctx.workspace_root)
                .diff(sb_id)
                .unwrap_or_default()
        } else {
            String::new()
        };

        worker_sink.emit_status(status).await;
        (
            WorkerOutcome {
                worker_id: spec.id.clone(),
                status,
                summary,
                unified_diff,
                usage,
                elapsed_ms: started.elapsed().as_millis() as u64,
            },
            maybe_sb_id,
        )
    })
}

fn apply_patch_in_dir(dir: &Path, patch: &str, worker_id: &str) -> Result<(), String> {
    let patch_path = dir.join(format!(".athena-merge-{worker_id}.patch"));
    std::fs::write(&patch_path, patch).map_err(|e| e.to_string())?;
    let patch_str = patch_path.display().to_string();

    let check = Command::new("git")
        .args(["apply", "--check", &patch_str])
        .current_dir(dir)
        .output()
        .map_err(|e| e.to_string())?;
    if !check.status.success() {
        let _ = std::fs::remove_file(&patch_path);
        return Err(String::from_utf8_lossy(&check.stderr).trim().to_string());
    }
    let apply = Command::new("git")
        .args(["apply", &patch_str])
        .current_dir(dir)
        .output()
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&patch_path);
    if !apply.status.success() {
        return Err(String::from_utf8_lossy(&apply.stderr).trim().to_string());
    }
    Ok(())
}

fn parse_review_report(raw: &str) -> ReviewReport {
    let trimmed = raw.trim();
    let candidate = if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end >= start
    {
        &trimmed[start..=end]
    } else {
        trimmed
    };
    if let Ok(parsed) = serde_json::from_str::<ReviewReport>(candidate) {
        return parsed;
    }
    ReviewReport {
        verdict: if trimmed.to_lowercase().contains("actionable") {
            ReviewVerdict::ActionableIssues
        } else {
            ReviewVerdict::Pass
        },
        summary: trimmed.to_string(),
        findings: Vec::new(),
    }
}
