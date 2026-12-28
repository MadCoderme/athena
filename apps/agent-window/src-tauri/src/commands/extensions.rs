use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use athena_ext::{
    ExtensionManager, ExtensionSource, StagedExtension, parse_extension_source, remove_extension,
    set_extension_enabled,
};
use athena_skills::{SkillManager, default_user_skill_roots, remove_installed_skill};
use athena_tools::{is_sensitive_path, resolve_safe_path};
use athena_types::{ExtensionInstallScope, ExtensionTrustCard};
use serde::Serialize;
use tauri::State;

use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct ExtensionOrSkillCard {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub format: String,
    pub scope: &'static str,
    pub description: String,
    pub enabled: bool,
    pub source: String,
    pub commit_sha: Option<String>,
    pub est_context_tokens: u64,
}

#[tauri::command]
pub async fn list_extensions_and_skills(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<ExtensionOrSkillCard>, String> {
    let (root, skills_cfg) = {
        let ctx = state.workspace.read().await;
        (ctx.root.clone(), ctx.config.skills.clone())
    };
    let mut cards = Vec::new();
    let ext_mgr = ExtensionManager::discover(&root);
    let project_ext_dir = root.join(".athena").join("extensions");
    for ext in &ext_mgr.extensions {
        let is_project = ext.bundle.root_dir.starts_with(&project_ext_dir);
        cards.push(ExtensionOrSkillCard {
            id: ext.record.id.clone(),
            name: ext.bundle.manifest.extension.name.clone(),
            kind: "extension",
            format: ext.bundle.format.as_str().to_string(),
            scope: if is_project { "project" } else { "global" },
            description: ext.bundle.manifest.extension.description.clone(),
            enabled: ext.record.enabled,
            source: ext.record.source.clone(),
            commit_sha: ext.record.commit_sha.clone(),
            est_context_tokens: ext.bundle.est_context_tokens,
        });
    }

    let skill_mgr = SkillManager::discover(&root, &skills_cfg);
    for sk in &skill_mgr.skills {
        let is_project = sk.root_dir.starts_with(&root);
        cards.push(ExtensionOrSkillCard {
            id: sk.id.clone(),
            name: sk.name.clone(),
            kind: "skill",
            format: format!("{:?}", sk.format),
            scope: if is_project { "project" } else { "global" },
            description: sk.description.clone(),
            enabled: true,
            source: sk.source_repo.clone().unwrap_or_else(|| "local".into()),
            commit_sha: sk.commit_sha.clone(),
            est_context_tokens: 60,
        });
    }
    Ok(cards)
}

#[tauri::command]
pub async fn stage_extension(source: String) -> Result<ExtensionTrustCard, String> {
    let parsed = parse_extension_source(&source).map_err(|e| e.to_string())?;
    let staged = match parsed {
        ExtensionSource::Local { path } => {
            StagedExtension::stage_local(&path, &source, None, false, false)
                .map_err(|e| e.to_string())?
        }
        ExtensionSource::GitHub { repo, sha, subpath } => {
            StagedExtension::stage_github(&repo, sha.as_deref(), subpath.as_deref(), &[])
                .await
                .map_err(|e| e.to_string())?
        }
        ExtensionSource::RegistryName { name } => {
            return Err(format!(
                "registry slug `{name}` requires a GitHub repo or local path"
            ));
        }
    };
    let card = staged.trust_card.clone();
    staged.discard();
    Ok(card)
}

#[tauri::command]
pub async fn install_extension(
    state: State<'_, Arc<AppState>>,
    source: String,
    scope: String,
) -> Result<String, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let target_scope = if scope.eq_ignore_ascii_case("global") {
        ExtensionInstallScope::Global
    } else {
        ExtensionInstallScope::Project
    };
    let mgr = ExtensionManager::discover(&root);
    let target_dir = mgr.target_dir(target_scope).map_err(|e| e.to_string())?;
    let parsed = parse_extension_source(&source).map_err(|e| e.to_string())?;
    let trusted_orgs = {
        let ctx = state.workspace.read().await;
        ctx.config.skills.trusted_orgs.clone()
    };
    let staged = match parsed {
        ExtensionSource::Local { path } => {
            StagedExtension::stage_local(&path, &source, None, false, false)
                .map_err(|e| e.to_string())?
        }
        ExtensionSource::GitHub { repo, sha, subpath } => {
            StagedExtension::stage_github(&repo, sha.as_deref(), subpath.as_deref(), &trusted_orgs)
                .await
                .map_err(|e| e.to_string())?
        }
        ExtensionSource::RegistryName { name } => {
            return Err(format!(
                "registry slug `{name}` requires a GitHub repo or local path"
            ));
        }
    };
    let rec = staged
        .commit(&target_dir, false)
        .map_err(|e| e.to_string())?;
    Ok(rec.id)
}

#[tauri::command]
pub async fn toggle_extension(
    state: State<'_, Arc<AppState>>,
    id: String,
    enabled: bool,
) -> Result<bool, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let mut roots = vec![root.join(".athena").join("extensions")];
    if let Ok(global) = ExtensionManager::discover(&root).target_dir(ExtensionInstallScope::Global)
    {
        roots.push(global);
    }
    set_extension_enabled(&id, enabled, &roots).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remove_extension_or_skill(
    state: State<'_, Arc<AppState>>,
    id: String,
    kind: String,
) -> Result<bool, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    if kind == "skill" {
        let mut roots = vec![root.join(".athena").join("skills")];
        roots.extend(default_user_skill_roots());
        let removed = remove_installed_skill(&id, &roots).map_err(|e| e.to_string())?;
        return Ok(removed.is_some());
    }
    let mut roots = vec![root.join(".athena").join("extensions")];
    if let Ok(global) = ExtensionManager::discover(&root).target_dir(ExtensionInstallScope::Global)
    {
        roots.push(global);
    }
    let removed = remove_extension(&id, &roots).map_err(|e| e.to_string())?;
    Ok(removed.is_some())
}

#[tauri::command]
pub async fn open_in_editor(
    state: State<'_, Arc<AppState>>,
    path: String,
    line: Option<usize>,
) -> Result<String, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let safe = resolve_safe_path(&root, &path).map_err(|e| e.to_string())?;
    if is_sensitive_path(&safe) {
        return Err("blocked: refusing to open sensitive secret file".to_string());
    }
    let target = match line {
        Some(ln) if ln > 0 => format!("{}:{ln}", safe.display()),
        _ => safe.display().to_string(),
    };
    for bin in ["code", "cursor", "zed", "nvim"] {
        let exists = Command::new("sh")
            .args(["-c", &format!("command -v {bin} >/dev/null 2>&1")])
            .status()
            .is_ok_and(|s| s.success());
        if exists {
            let mut cmd = Command::new(bin);
            if matches!(bin, "code" | "cursor") && line.is_some() {
                cmd.args(["--goto", &target]);
            } else {
                cmd.arg(PathBuf::from(&safe));
            }
            cmd.spawn()
                .map_err(|e| format!("failed to launch `{bin}`: {e}"))?;
            return Ok(bin.to_string());
        }
    }
    Err("no supported editor found on PATH (code, cursor, zed, nvim)".to_string())
}
