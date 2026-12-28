use std::sync::Arc;

use athena_core::{LessonStore, estimate_messages_tokens};
use athena_lsp::LspServerStatus;
use athena_sandbox::SandboxManager;
use athena_tools::validate_blob_id;
use athena_types::{LessonEntry, RoutingStatRow, SessionUsage};
use serde::Serialize;
use tauri::State;

use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub session_usage: SessionUsage,
    pub routing_stats: Vec<RoutingStatRow>,
    pub recommendations: Vec<String>,
    pub enabled_tool_groups: Vec<String>,
    pub active_tokens_est: u64,
    pub compaction_max_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlobSummary {
    pub id: String,
    pub size_bytes: u64,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SandboxSummary {
    pub id: String,
    pub path: String,
    pub branch: String,
    pub base_commit: String,
}

#[tauri::command]
pub async fn get_telemetry(state: State<'_, Arc<AppState>>) -> Result<TelemetrySnapshot, String> {
    let ctx = state.workspace.read().await;
    let store = ctx.open_store()?;
    let routing_stats = store.aggregate_routing_stats().unwrap_or_default();
    let recommendations = store.recommend_routing().unwrap_or_default();
    let enabled_tool_groups = store
        .get_enabled_tool_groups(&ctx.session_id)
        .unwrap_or_default();
    let active_tokens_est = estimate_messages_tokens(&ctx.history);
    let compaction_max_tokens = ctx.config.context.compaction_max_tokens;
    Ok(TelemetrySnapshot {
        session_usage: ctx.session_usage.clone(),
        routing_stats,
        recommendations,
        enabled_tool_groups,
        active_tokens_est,
        compaction_max_tokens,
    })
}

#[tauri::command]
pub async fn list_sandboxes(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<SandboxSummary>, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let mgr = SandboxManager::new(root);
    Ok(mgr
        .list()
        .into_iter()
        .map(|s| SandboxSummary {
            id: s.id,
            path: s.path.display().to_string(),
            branch: s.label.unwrap_or_default(),
            base_commit: s.base_commit.unwrap_or_default(),
        })
        .collect())
}

#[tauri::command]
pub async fn sandbox_diff(state: State<'_, Arc<AppState>>, id: String) -> Result<String, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    SandboxManager::new(root)
        .diff(&id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn promote_sandbox(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<String, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let res = SandboxManager::new(root)
        .promote(&id)
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "Promoted sandbox `{}` ({} file diff(s))",
        res.sandbox_id,
        res.diffs.len()
    ))
}

#[tauri::command]
pub async fn discard_sandbox(state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    SandboxManager::new(root)
        .discard(&id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn lsp_status(state: State<'_, Arc<AppState>>) -> Result<Vec<LspServerStatus>, String> {
    let lsp = {
        let ctx = state.workspace.read().await;
        ctx.lsp.clone()
    };
    Ok(lsp.status_all().await)
}

#[tauri::command]
pub async fn lsp_restart(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let lsp = {
        let ctx = state.workspace.read().await;
        ctx.lsp.clone()
    };
    lsp.restart_all().await;
    Ok(())
}

#[tauri::command]
pub async fn list_memory_lessons(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<LessonEntry>, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    Ok(LessonStore::load_all(&root))
}

#[tauri::command]
pub async fn add_memory_lesson(
    state: State<'_, Arc<AppState>>,
    rule: String,
    triggers: Vec<String>,
    evidence: String,
) -> Result<LessonEntry, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    LessonStore::add_lesson(
        &root,
        athena_types::LessonScope::Project,
        rule,
        triggers,
        evidence,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_memory_lesson(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<bool, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    LessonStore::delete_lesson(&root, &id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn promote_memory_lesson(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<bool, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let promoted = LessonStore::promote_to_global(&root, &id).map_err(|e| e.to_string())?;
    Ok(promoted.is_some())
}

const MAX_BLOB_READ_BYTES: usize = 32 * 1024;

#[tauri::command]
pub async fn list_session_blobs(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<BlobSummary>, String> {
    let (root, session_id) = {
        let ctx = state.workspace.read().await;
        (ctx.root.clone(), ctx.session_id.clone())
    };
    let dir = root
        .join(".athena")
        .join("sessions")
        .join(&session_id)
        .join("blobs");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("txt") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_blob_id(stem).is_err() {
            continue;
        }
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let preview = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.lines().next().map(|l| l.chars().take(80).collect()))
            .unwrap_or_default();
        out.push(BlobSummary {
            id: stem.to_string(),
            size_bytes,
            preview,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

#[tauri::command]
pub async fn read_session_blob(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<String, String> {
    let clean_id = validate_blob_id(&id).map_err(|e| e.to_string())?;
    let (root, session_id) = {
        let ctx = state.workspace.read().await;
        (ctx.root.clone(), ctx.session_id.clone())
    };
    let path = root
        .join(".athena")
        .join("sessions")
        .join(&session_id)
        .join("blobs")
        .join(format!("{clean_id}.txt"));
    let bytes = std::fs::read(&path).map_err(|e| format!("blob `{clean_id}` unavailable: {e}"))?;
    let capped = if bytes.len() > MAX_BLOB_READ_BYTES {
        &bytes[..MAX_BLOB_READ_BYTES]
    } else {
        &bytes[..]
    };
    let mut text = String::from_utf8_lossy(capped).to_string();
    if bytes.len() > MAX_BLOB_READ_BYTES {
        text.push_str("\n\n… (truncated at 32 KB)");
    }
    Ok(text)
}
