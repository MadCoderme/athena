use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use athena_core::{
    AutoVerifierHook, CheckpointMetadata, EventSink, TurnControl, WorkflowEngine,
    clear_session_read_cache, compact_session_history, estimate_messages_tokens,
};
use athena_tools::ToolRegistry;
use athena_types::{
    AgentEvent, Attachment, ContextRef, Message, ModelRole, RunStatus, SecretResolver,
    SessionSummary, SessionUsage, TokenUsage, UserInput,
};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tokio_util::sync::CancellationToken;

use crate::hitl::{GuiInteractionHandler, HitlResponse};
use crate::state::{AppState, KeychainSecretResolver, WorkspaceContext, new_session_id};

/// Forwards every `AgentEvent` immediately through a Tauri v2 `Channel<AgentEvent>`.
struct TauriChannelEventSink {
    channel: Channel<AgentEvent>,
}

#[async_trait]
impl EventSink for TauriChannelEventSink {
    async fn emit(&self, event: AgentEvent) {
        let _ = self.channel.send(event);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CustomColorsDto {
    pub accent: Option<String>,
    pub cream: Option<String>,
    pub bg: Option<String>,
    pub surface: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceInfo {
    pub root: String,
    pub name: String,
    pub git_branch: Option<String>,
    pub session_id: String,
    pub coder_label: String,
    pub baseline_model: String,
    pub lazy_loading: bool,
    pub tools_summary: String,
    pub theme: String,
    pub custom_colors: CustomColorsDto,
    pub missing_api_key: Option<String>,
    pub deep_link: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurnResultDto {
    pub session_id: String,
    pub status: RunStatus,
    pub summary: String,
    pub usage: SessionUsage,
    pub snapshot_id: Option<String>,
    pub active_duration_ms: u64,
    pub hitl_wait_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BtwResultDto {
    pub answer: String,
    pub usage: TokenUsage,
    pub role: ModelRole,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactResultDto {
    pub before_tokens: u64,
    pub after_tokens: u64,
    pub checkpoint_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffDto {
    pub path: String,
    pub unified_diff: String,
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionDetailDto {
    pub summary: SessionSummary,
    pub message_count: usize,
    pub active_tokens_est: u64,
    pub messages_json: Vec<serde_json::Value>,
    pub diffs: Vec<DiffDto>,
}

fn normalize_gui_theme(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "odyssey-dark" | "odyssey_dark" | "dark" => "odyssey-dark",
        _ => "odyssey-light",
    }
}

pub fn build_workspace_info(ctx: &WorkspaceContext, deep_link: Option<String>) -> WorkspaceInfo {
    let name = ctx
        .root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| ctx.root.display().to_string());
    let coder_label = format!(
        "{}/{}",
        ctx.config.models.coder.provider.as_str(),
        ctx.config.models.coder.model
    );
    let tools_summary = if ctx.config.tools.lazy_loading {
        "lazy (10 core)".to_string()
    } else {
        "all tools".to_string()
    };
    let resolver = KeychainSecretResolver::load(&ctx.root);
    let missing_api_key = ctx
        .config
        .models
        .coder
        .api_key_env
        .as_deref()
        .or_else(|| ctx.config.models.coder.provider.default_api_key_env())
        .filter(|env_var| resolver.resolve(env_var).is_none())
        .map(|env_var| format!("Missing {env_var}"));

    WorkspaceInfo {
        root: ctx.root.display().to_string(),
        name,
        git_branch: ctx.git_branch.clone(),
        session_id: ctx.session_id.clone(),
        coder_label,
        baseline_model: ctx.config.workspace.baseline_model.clone(),
        lazy_loading: ctx.config.tools.lazy_loading,
        tools_summary,
        theme: normalize_gui_theme(&ctx.config.cli.theme).to_string(),
        custom_colors: CustomColorsDto {
            accent: ctx.config.cli.colors.accent.clone(),
            cream: ctx.config.cli.colors.cream.clone(),
            bg: ctx.config.cli.colors.bg.clone(),
            surface: ctx.config.cli.colors.surface.clone(),
        },
        missing_api_key,
        deep_link,
    }
}

#[tauri::command]
pub async fn get_workspace_info(state: State<'_, Arc<AppState>>) -> Result<WorkspaceInfo, String> {
    let ctx = state.workspace.read().await;
    Ok(build_workspace_info(&ctx, state.deep_link.clone()))
}

#[tauri::command]
pub async fn set_workspace(
    path: String,
    state: State<'_, Arc<AppState>>,
) -> Result<WorkspaceInfo, String> {
    let target = PathBuf::from(&path);
    if !target.is_dir() {
        return Err(format!("workspace directory does not exist: {path}"));
    }
    let old_lsp = {
        let ctx = state.workspace.read().await;
        ctx.lsp.clone()
    };
    old_lsp.shutdown_all().await;

    let new_ctx = WorkspaceContext::open(target, None)?;
    let info = build_workspace_info(&new_ctx, state.deep_link.clone());
    *state.workspace.write().await = new_ctx;
    Ok(info)
}

#[tauri::command]
pub async fn new_session(state: State<'_, Arc<AppState>>) -> Result<WorkspaceInfo, String> {
    let mut ctx = state.workspace.write().await;
    clear_session_read_cache(&ctx.session_id);
    ctx.session_id = new_session_id();
    ctx.history.clear();
    ctx.last_snapshot = None;
    ctx.session_usage = SessionUsage::default();
    if let Ok(mut seen) = ctx.files_seen.lock() {
        seen.clear();
    }
    Ok(build_workspace_info(&ctx, state.deep_link.clone()))
}

#[tauri::command]
pub async fn start_turn(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    prompt: String,
    references: Vec<ContextRef>,
    attachments: Vec<super::context::AttachmentInput>,
    plan_mode: bool,
    on_event: Channel<AgentEvent>,
) -> Result<TurnResultDto, String> {
    let (config, backend, lsp, files_seen, last_verifier_errors, session_id, mut history, store) = {
        let ctx = state.workspace.read().await;
        let store = ctx.open_store()?;
        (
            ctx.config.clone(),
            Arc::clone(&ctx.backend),
            ctx.lsp.clone(),
            Arc::clone(&ctx.files_seen),
            Arc::clone(&ctx.last_verifier_errors),
            ctx.session_id.clone(),
            ctx.history.clone(),
            store,
        )
    };

    let resolved_attachments: Vec<Attachment> =
        super::context::decode_core_attachments(backend.root(), &attachments)?;

    let secrets = KeychainSecretResolver::load(backend.root());
    let tools = Arc::new(ToolRegistry::with_defaults());
    let verifier = Arc::new(AutoVerifierHook::new(
        config.verifiers.clone(),
        config.context.max_tool_output_chars,
    ));
    let handler = Arc::new(GuiInteractionHandler::new(app, Arc::clone(&state)));

    let engine = WorkflowEngine::from_config(config, &secrets, tools, verifier)
        .map_err(|e| e.format_clean())?
        .with_interaction(handler)
        .with_plan_mode(plan_mode)
        .with_files_seen(files_seen)
        .with_last_verifier_errors(last_verifier_errors);

    let (handle, turn_control) = TurnControl::pair(CancellationToken::new());
    {
        let mut active = state.active_turn.lock().await;
        *active = Some(handle);
    }

    let sink: Arc<dyn EventSink> = Arc::new(TauriChannelEventSink { channel: on_event });
    let input = UserInput {
        text: prompt,
        attachments: resolved_attachments,
        references,
    };

    let result = engine
        .run_with_control_and_lsp(
            backend,
            input,
            Some(session_id.clone()),
            Some(&mut history),
            sink,
            Some(&store),
            turn_control,
            Some(lsp),
        )
        .await;

    {
        let mut active = state.active_turn.lock().await;
        *active = None;
    }

    let run = result.map_err(|e| e.format_clean())?;
    {
        let mut ctx = state.workspace.write().await;
        ctx.session_id = run.session_id.clone();
        ctx.history = history;
        ctx.last_snapshot = run.snapshot_id.clone();
        ctx.session_usage = run.usage.clone();
    }

    Ok(TurnResultDto {
        session_id: run.session_id,
        status: run.status,
        summary: run.summary,
        usage: run.usage,
        snapshot_id: run.snapshot_id,
        active_duration_ms: run.active_duration_ms,
        hitl_wait_ms: run.hitl_wait_ms,
    })
}

#[tauri::command]
pub async fn steer_turn(
    state: State<'_, Arc<AppState>>,
    message: String,
    hard: bool,
) -> Result<bool, String> {
    let active = state.active_turn.lock().await;
    let Some(handle) = active.as_ref() else {
        return Ok(false);
    };
    let ok = if hard {
        handle.steer_hard(message)
    } else {
        handle.steer_soft(message)
    };
    Ok(ok)
}

#[tauri::command]
pub async fn cancel_turn(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let active = state.active_turn.lock().await;
    if let Some(handle) = active.as_ref() {
        handle.cancel();
    }
    Ok(())
}

#[tauri::command]
pub async fn run_btw(
    state: State<'_, Arc<AppState>>,
    question: String,
) -> Result<BtwResultDto, String> {
    let (config, backend, session_id, history) = {
        let ctx = state.workspace.read().await;
        (
            ctx.config.clone(),
            Arc::clone(&ctx.backend),
            ctx.session_id.clone(),
            ctx.history.clone(),
        )
    };
    let secrets = KeychainSecretResolver::load(backend.root());
    let tools = Arc::new(ToolRegistry::with_defaults());
    let verifier = Arc::new(AutoVerifierHook::new(
        config.verifiers.clone(),
        config.context.max_tool_output_chars,
    ));
    let engine = WorkflowEngine::from_config(config, &secrets, tools, verifier)
        .map_err(|e| e.format_clean())?;
    let sink: Arc<dyn EventSink> = Arc::new(athena_core::NullEventSink);
    let res = engine
        .run_btw(
            backend,
            &session_id,
            &question,
            &history,
            sink,
            CancellationToken::new(),
        )
        .await
        .map_err(|e| e.format_clean())?;

    Ok(BtwResultDto {
        answer: res.answer,
        usage: res.usage,
        role: res.role,
    })
}

#[tauri::command]
pub async fn respond_hitl(
    state: State<'_, Arc<AppState>>,
    request_id: String,
    response: HitlResponse,
) -> Result<(), String> {
    let sender = {
        let mut map = state
            .pending_hitl
            .lock()
            .map_err(|_| "HITL map poisoned".to_string())?;
        map.remove(&request_id)
    };
    if let Some(tx) = sender {
        let _ = tx.send(response);
    }
    Ok(())
}

#[tauri::command]
pub async fn list_sessions(
    state: State<'_, Arc<AppState>>,
    limit: Option<usize>,
) -> Result<Vec<SessionSummary>, String> {
    let ctx = state.workspace.read().await;
    let store = ctx.open_store()?;
    store
        .list_sessions(limit.unwrap_or(50))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn resume_session(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<SessionDetailDto, String> {
    let mut ctx = state.workspace.write().await;
    let store = ctx.open_store()?;
    let summary = store
        .get_session(&session_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("session `{session_id}` not found"))?;
    let raw_msgs = store
        .get_session_messages_with_nodes(&session_id)
        .map_err(|e| e.to_string())?;
    let history: Vec<Message> = raw_msgs.iter().map(|(_, m)| m.clone()).collect();
    let diffs = store
        .get_session_diffs(&session_id)
        .unwrap_or_default()
        .into_iter()
        .map(|d| DiffDto {
            path: d.path,
            unified_diff: d.unified_diff,
            added: d.added,
            removed: d.removed,
        })
        .collect();
    let active_tokens_est = estimate_messages_tokens(&history);
    let messages_json = raw_msgs
        .into_iter()
        .filter_map(|(node, m)| {
            serde_json::to_value(m).ok().map(|mut v| {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("node".into(), serde_json::Value::String(node));
                }
                v
            })
        })
        .collect();

    ctx.session_id = session_id;
    ctx.last_snapshot = summary.snapshot_id.clone();
    ctx.session_usage = summary.usage.clone();
    ctx.history = history;

    Ok(SessionDetailDto {
        summary,
        message_count: ctx.history.len(),
        active_tokens_est,
        messages_json,
        diffs,
    })
}

#[tauri::command]
pub async fn compact_session(state: State<'_, Arc<AppState>>) -> Result<CompactResultDto, String> {
    let mut ctx = state.workspace.write().await;
    if ctx.history.is_empty() {
        return Err("no conversation history to compact".to_string());
    }
    let store = ctx.open_store()?;
    let goal = store
        .get_session(&ctx.session_id)
        .ok()
        .flatten()
        .map(|s| s.task)
        .unwrap_or_default();
    let mut meta = CheckpointMetadata {
        original_goal: goal,
        ..Default::default()
    };
    if let Ok(diffs) = store.get_session_diffs(&ctx.session_id) {
        for d in diffs {
            meta.modified_files.insert(d.path.clone());
            meta.file_summaries
                .insert(d.path, format!("+{} / -{} lines", d.added, d.removed));
        }
    }
    let outcome = compact_session_history(
        &ctx.root,
        &ctx.session_id,
        &ctx.history,
        &meta,
        ctx.config.context.keep_recent_turns,
        None,
    )
    .map_err(|e| e.to_string())?;
    clear_session_read_cache(&ctx.session_id);
    ctx.history = outcome.compacted_history;

    Ok(CompactResultDto {
        before_tokens: outcome.before_tokens,
        after_tokens: outcome.after_tokens,
        checkpoint_path: outcome.checkpoint_path.display().to_string(),
    })
}

#[tauri::command]
pub async fn export_session(
    state: State<'_, Arc<AppState>>,
    target_path: Option<String>,
) -> Result<String, String> {
    let ctx = state.workspace.read().await;
    let out_path = match target_path {
        Some(raw) if !raw.trim().is_empty() => {
            let candidate = PathBuf::from(raw.trim());
            let resolved = if candidate.is_absolute() {
                candidate
            } else {
                ctx.root.join(candidate)
            };
            if athena_tools::is_sensitive_path(&resolved) {
                return Err("blocked: refusing to write to a sensitive path".to_string());
            }
            resolved
        }
        _ => ctx
            .root
            .join(".athena")
            .join("sessions")
            .join(&ctx.session_id)
            .join("transcript.md"),
    };
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut md = format!("# Athena Session `{}`\n\n", ctx.session_id);
    for msg in &ctx.history {
        let heading = match msg.role {
            athena_types::MessageRole::User => "## You",
            athena_types::MessageRole::Assistant => "## Athena",
            _ => continue,
        };
        let text = msg.text_concat();
        if text.trim().is_empty() {
            continue;
        }
        md.push_str(&format!("{heading}\n\n{}\n\n", text.trim_end()));
    }
    std::fs::write(&out_path, md).map_err(|e| e.to_string())?;
    Ok(out_path.display().to_string())
}

#[tauri::command]
pub async fn rollback_session(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let (backend, snap) = {
        let ctx = state.workspace.read().await;
        (Arc::clone(&ctx.backend), ctx.last_snapshot.clone())
    };
    let snap_id = snap.ok_or_else(|| "no snapshot available to roll back".to_string())?;
    backend
        .rollback(&snap_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(snap_id)
}
