use athena_skills::SkillSecurityScanner;
use athena_types::{ExtensionToolKind, ExtensionTrustCard, SkillRiskLevel, SkillScanFinding};

use crate::importer::ExtensionBundle;

/// Scans an extension bundle (all text files, hooks, tools, permissions, and skills)
/// and returns `(risk_level, findings)`.
pub fn scan_extension_bundle(
    bundle: &ExtensionBundle,
    trusted: bool,
) -> (SkillRiskLevel, Vec<SkillScanFinding>) {
    let has_scripts = bundle.root_dir.join("scripts").is_dir()
        || bundle.root_dir.join("hooks").is_dir()
        || !bundle.manifest.hooks.is_empty();

    let (_, mut findings) = SkillSecurityScanner::scan_dir(&bundle.root_dir, trusted, has_scripts);

    // Explicitly scan hook command strings (even if they invoke external binaries / inline `sh -c`).
    for (idx, hook) in bundle.manifest.hooks.iter().enumerate() {
        let joined = hook.command.join(" ");
        let hook_label = format!("athena-ext.toml#hooks[{idx}] ({})", hook.event.as_str());
        findings.extend(SkillSecurityScanner::scan_text(&hook_label, &joined, true));

        let lower = joined.to_lowercase();
        if lower.contains("rm -rf /") || lower.contains("rm -rf ~") {
            findings.push(SkillScanFinding {
                file: hook_label,
                line: None,
                rule: "hook-destructive-rm".to_string(),
                detail: "Hook executes destructive recursive removal.".to_string(),
            });
        }
    }

    let has_native_rpc = bundle
        .manifest
        .tools
        .iter()
        .any(|t| t.kind == ExtensionToolKind::NativeRpc);
    let has_mcp = !bundle.mcp_servers.is_empty();
    let elevated_perms = bundle.manifest.permissions.requests_elevated_access();

    let risk = if !findings.is_empty() {
        SkillRiskLevel::High
    } else if !trusted || has_native_rpc || has_mcp || has_scripts || elevated_perms {
        SkillRiskLevel::Medium
    } else {
        SkillRiskLevel::Low
    };

    (risk, findings)
}

/// Builds the complete `ExtensionTrustCard` shown via `InteractionHandler` before install.
pub fn build_trust_card(
    bundle: &ExtensionBundle,
    source: &str,
    commit_sha: Option<String>,
    trusted: bool,
) -> ExtensionTrustCard {
    let (risk_level, findings) = scan_extension_bundle(bundle, trusted);
    ExtensionTrustCard {
        id: bundle.manifest.extension.id.clone(),
        name: bundle.manifest.extension.name.clone(),
        version: bundle.manifest.extension.version.clone(),
        description: bundle.manifest.extension.description.clone(),
        source: source.to_string(),
        format: bundle.format,
        commit_sha,
        trusted,
        permissions: bundle.manifest.permissions.clone(),
        components_summary: bundle.components_summary(),
        est_context_tokens: bundle.est_context_tokens,
        risk_level,
        findings,
    }
}
