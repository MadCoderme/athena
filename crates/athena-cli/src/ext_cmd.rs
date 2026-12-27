use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use athena_core::{AutoPolicyHandler, InteractionHandler};
use athena_ext::{
    ExtensionManager, ExtensionSource, StagedExtension, create_extension_scaffold,
    default_global_extension_roots, parse_extension_source, remove_extension,
};
use athena_types::{AthenaConfig, ExtensionInstallScope, PermissionDecision};

use crate::hitl::CliInteractionHandler;

pub async fn cmd_ext_install(
    raw_source: &str,
    scope: &str,
    link: bool,
    yes: bool,
    config: &AthenaConfig,
) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let install_scope = match scope.to_lowercase().as_str() {
        "project" => ExtensionInstallScope::Project,
        "global" => ExtensionInstallScope::Global,
        other => {
            return Err(format!(
                "invalid --scope `{other}` (expected `project` or `global`)"
            ));
        }
    };

    let source = parse_extension_source(raw_source).map_err(|e| e.to_string())?;
    let staged = match source {
        ExtensionSource::Local { path } => {
            let abs = if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            };
            let label = abs.display().to_string();
            StagedExtension::stage_local(&abs, &label, None, false, link)
                .map_err(|e| e.to_string())?
        }
        ExtensionSource::GitHub { repo, sha, subpath } => {
            if link {
                return Err("--link is only supported for local extension directories".into());
            }
            println!(
                "Fetching `{repo}`{}…",
                sha.as_deref().map(|s| format!("@{s}")).unwrap_or_default()
            );
            StagedExtension::stage_github(
                &repo,
                sha.as_deref(),
                subpath.as_deref(),
                &config.skills.trusted_orgs,
            )
            .await
            .map_err(|e| e.to_string())?
        }
        ExtensionSource::RegistryName { name } => {
            if link {
                return Err("--link is only supported for local extension directories".into());
            }
            let Some(entry) = ExtensionManager::curated_catalog()
                .iter()
                .find(|c| c.id.eq_ignore_ascii_case(&name))
            else {
                return Err(format!(
                    "extension `{name}` not found in offline catalog (use github:owner/repo, athena://ext/install?repo=..., or ./local/path)"
                ));
            };
            let parsed = parse_extension_source(entry.source).map_err(|e| e.to_string())?;
            let ExtensionSource::GitHub { repo, sha, subpath } = parsed else {
                return Err(format!("invalid catalog source `{}`", entry.source));
            };
            println!("Fetching `{repo}`…");
            StagedExtension::stage_github(
                &repo,
                sha.as_deref(),
                subpath.as_deref(),
                &config.skills.trusted_orgs,
            )
            .await
            .map_err(|e| e.to_string())?
        }
    };

    let handler: Box<dyn InteractionHandler> = if yes {
        Box::new(AutoPolicyHandler::allow_all_safe())
    } else if !std::io::stdin().is_terminal() {
        Box::new(AutoPolicyHandler::strict_non_tty(false))
    } else {
        Box::new(CliInteractionHandler::default())
    };

    let decision = handler
        .confirm_extension_install(staged.trust_card.clone())
        .await
        .map_err(|e| e.to_string())?;

    match decision {
        PermissionDecision::AllowOnce | PermissionDecision::AllowSessionPattern(_) => {
            let mgr = ExtensionManager::discover(&cwd);
            let target_dir = mgr.target_dir(install_scope).map_err(|e| e.to_string())?;
            let rec = staged
                .commit(&target_dir, link)
                .map_err(|e| e.to_string())?;
            let link_tag = if rec.linked { " (linked)" } else { "" };
            println!(
                "Installed extension `{}` v{} [{}]{link_tag} into `{}`.",
                rec.id,
                rec.version,
                rec.format.as_str(),
                target_dir.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        PermissionDecision::Deny => {
            staged.discard();
            println!("Extension install denied; staging directory discarded.");
            Ok(ExitCode::FAILURE)
        }
        PermissionDecision::DenyWithReason(reason) => {
            staged.discard();
            println!("Extension install denied ({reason}); staging directory discarded.");
            Ok(ExitCode::FAILURE)
        }
    }
}

pub fn cmd_ext_list() -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mgr = ExtensionManager::discover(&cwd);
    if mgr.extensions.is_empty() {
        println!("No extensions installed.");
        println!(
            "Install with: athena ext install <github:owner/repo|./local|athena://ext/install?repo=...>"
        );
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "{:<22} {:<8} {:<18} {:<8} {:<10} COMPONENTS",
        "ID", "STATE", "FORMAT", "TOKENS", "MODE"
    );
    for ext in &mgr.extensions {
        let state = if ext.record.enabled { "on" } else { "off" };
        let mode = if ext.record.linked { "link" } else { "copy" };
        let comps = ext.bundle.components_summary().join(", ");
        println!(
            "{:<22} {:<8} {:<18} {:<8} {:<10} {comps}",
            ext.record.id,
            state,
            ext.record.format.as_str(),
            format!("~{}t", ext.bundle.est_context_tokens),
            mode
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub fn cmd_ext_remove(id: &str) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut roots = vec![cwd.join(".athena").join("extensions")];
    roots.extend(default_global_extension_roots());
    match remove_extension(id, &roots).map_err(|e| e.to_string())? {
        Some(path) => {
            println!("Removed extension `{id}` ({})", path.display());
            Ok(ExitCode::SUCCESS)
        }
        None => Err(format!("installed extension `{id}` not found")),
    }
}

pub async fn cmd_ext_update(
    id: &str,
    yes: bool,
    config: &AthenaConfig,
) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mgr = ExtensionManager::discover(&cwd);
    let Some(ext) = mgr.extensions.iter().find(|e| e.record.id == id) else {
        return Err(format!("installed extension `{id}` not found"));
    };
    if ext.record.linked {
        println!(
            "Extension `{id}` is symlinked to `{}` — no update needed.",
            ext.bundle.root_dir.display()
        );
        return Ok(ExitCode::SUCCESS);
    }
    let source = ext.record.source.clone();
    let scope = if ext.bundle.root_dir.starts_with(cwd.join(".athena")) {
        "project"
    } else {
        "global"
    };
    cmd_ext_install(&source, scope, false, yes, config).await
}

pub fn cmd_ext_create(name: &str, dir: Option<PathBuf>) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let slug = athena_skills::slugify(name);
    let target = dir.unwrap_or_else(|| cwd.join(&slug));
    let out = create_extension_scaffold(&target, name).map_err(|e| e.to_string())?;
    println!(
        "Scaffolded Athena extension `{name}` at `{}`.",
        out.display()
    );
    println!("Next steps:");
    println!("  1. cd {} && cargo build --release", out.display());
    println!("  2. athena ext install {} --link", out.display());
    Ok(ExitCode::SUCCESS)
}

#[allow(dead_code)]
pub fn extension_roots_for_workspace(ws: &Path) -> Vec<PathBuf> {
    let mut roots = vec![ws.join(".athena").join("extensions")];
    roots.extend(default_global_extension_roots());
    roots
}
