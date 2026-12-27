pub mod hooks;
pub mod importer;
pub mod installer;
pub mod native_rpc;
pub mod scanner;
pub mod wasm_host;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use athena_tools::ToolPlugin;
use athena_types::{
    ExtensionInstallScope, ExtensionMcpServerSpec, ExtensionSlashCommand,
    ExtensionSubagentTemplate, ExtensionToolKind, ExtensionVerifierSpec, InstalledExtensionRecord,
};
use thiserror::Error;

pub use hooks::{HookOutcome, HookRunner, RegisteredHook};
pub use importer::{ExtensionBundle, load_extension_bundle};
pub use installer::{
    EXT_META_FILENAME, ExtensionSource, StagedExtension, create_extension_scaffold,
    parse_extension_source, remove_extension, set_extension_enabled,
};
pub use native_rpc::NativeRpcToolPlugin;
pub use scanner::{build_trust_card, scan_extension_bundle};
pub use wasm_host::{WasmToolPlugin, is_wasm_engine_initialized};

#[derive(Debug, Error)]
pub enum ExtError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("TOML error: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("invalid extension source: {0}")]
    InvalidSource(String),
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("extension not found: {0}")]
    NotFound(String),
    #[error("install failed: {0}")]
    Install(String),
}

/// Discovered installed extension pairing its metadata record and parsed bundle.
#[derive(Debug, Clone)]
pub struct LoadedExtension {
    pub record: InstalledExtensionRecord,
    pub bundle: ExtensionBundle,
}

/// Entry in the offline curated extension catalog shown in `/ext`.
#[derive(Debug, Clone)]
pub struct CatalogExtension {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub source: &'static str,
    pub trusted: bool,
}

/// Manages locally installed extensions without initializing `wasmtime` or performing
/// any network requests during discovery.
#[derive(Debug, Clone, Default)]
pub struct ExtensionManager {
    pub workspace_root: PathBuf,
    pub extensions: Vec<LoadedExtension>,
}

impl ExtensionManager {
    /// Discovers project-local (`.athena/extensions/`) and user-global
    /// (`~/.config/athena/extensions/`) extensions offline.
    pub fn discover(workspace_root: &Path) -> Self {
        let global_roots = default_global_extension_roots();
        Self::discover_with_roots(workspace_root, &global_roots)
    }

    pub fn discover_with_roots(workspace_root: &Path, global_roots: &[PathBuf]) -> Self {
        let mut extensions = Vec::new();
        let mut seen_ids = BTreeSet::new();

        let project_root = workspace_root.join(".athena").join("extensions");
        scan_extensions_root(&project_root, &mut extensions, &mut seen_ids);
        for root in global_roots {
            scan_extensions_root(root, &mut extensions, &mut seen_ids);
        }

        Self {
            workspace_root: workspace_root.to_path_buf(),
            extensions,
        }
    }

    pub fn target_dir(&self, scope: ExtensionInstallScope) -> Result<PathBuf, ExtError> {
        match scope {
            ExtensionInstallScope::Project => {
                Ok(self.workspace_root.join(".athena").join("extensions"))
            }
            ExtensionInstallScope::Global => default_global_extension_roots()
                .into_iter()
                .next()
                .ok_or_else(|| ExtError::InvalidPath("cannot resolve HOME directory".into())),
        }
    }

    /// Skill root directories exposed by all enabled extensions.
    pub fn enabled_skill_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        for ext in self.extensions.iter().filter(|e| e.record.enabled) {
            roots.extend(ext.bundle.skills_roots.clone());
        }
        roots
    }

    /// Builds `ToolPlugin` adapters for all enabled extensions WITHOUT initializing `wasmtime`.
    pub fn build_tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
        let mut out: Vec<Arc<dyn ToolPlugin>> = Vec::new();
        for ext in self.extensions.iter().filter(|e| e.record.enabled) {
            for spec in &ext.bundle.manifest.tools {
                match spec.kind {
                    ExtensionToolKind::NativeRpc => {
                        if let Ok(plugin) = NativeRpcToolPlugin::new(
                            &ext.bundle.root_dir,
                            spec,
                            ext.bundle.manifest.permissions.clone(),
                        ) {
                            out.push(Arc::new(plugin));
                        }
                    }
                    ExtensionToolKind::Wasm => {
                        if let Ok(plugin) = WasmToolPlugin::new(
                            &ext.bundle.root_dir,
                            spec,
                            ext.bundle.manifest.permissions.clone(),
                        ) {
                            out.push(Arc::new(plugin));
                        }
                    }
                }
            }
        }
        out
    }

    pub fn build_hook_runner(&self) -> HookRunner {
        let mut hooks = Vec::new();
        for ext in self.extensions.iter().filter(|e| e.record.enabled) {
            for spec in &ext.bundle.manifest.hooks {
                hooks.push(RegisteredHook {
                    ext_id: ext.record.id.clone(),
                    ext_root: ext.bundle.root_dir.clone(),
                    spec: spec.clone(),
                    permissions: ext.bundle.manifest.permissions.clone(),
                });
            }
        }
        HookRunner::new(hooks)
    }

    pub fn slash_commands(&self) -> Vec<ExtensionSlashCommand> {
        self.extensions
            .iter()
            .filter(|e| e.record.enabled)
            .flat_map(|e| e.bundle.slash_commands.clone())
            .collect()
    }

    pub fn subagents(&self) -> Vec<ExtensionSubagentTemplate> {
        self.extensions
            .iter()
            .filter(|e| e.record.enabled)
            .flat_map(|e| e.bundle.subagents.clone())
            .collect()
    }

    pub fn verifiers(&self) -> Vec<ExtensionVerifierSpec> {
        self.extensions
            .iter()
            .filter(|e| e.record.enabled)
            .flat_map(|e| e.bundle.verifiers.clone())
            .collect()
    }

    pub fn mcp_servers(&self) -> Vec<ExtensionMcpServerSpec> {
        self.extensions
            .iter()
            .filter(|e| e.record.enabled)
            .flat_map(|e| e.bundle.mcp_servers.clone())
            .collect()
    }

    pub fn total_est_context_tokens(&self) -> u64 {
        self.extensions
            .iter()
            .filter(|e| e.record.enabled)
            .map(|e| e.bundle.est_context_tokens)
            .sum()
    }

    /// Offline curated catalog displayed in `/ext` alongside installed extensions.
    pub fn curated_catalog() -> &'static [CatalogExtension] {
        &[
            CatalogExtension {
                id: "anthropic-skills",
                name: "Anthropic Skills",
                description: "Official AAIF SKILL.md pack (PDF, DOCX, MCP, frontend design)",
                source: "github:anthropics/skills",
                trusted: true,
            },
            CatalogExtension {
                id: "openai-skills",
                name: "OpenAI Skills",
                description: "Curated Codex / AAIF engineering skills collection",
                source: "github:openai/skills",
                trusted: true,
            },
            CatalogExtension {
                id: "google-skills",
                name: "Google Skills",
                description: "Curated Google / Android / Cloud skills pack",
                source: "github:google/skills",
                trusted: true,
            },
        ]
    }
}

pub fn default_global_extension_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        roots.push(PathBuf::from(xdg).join("athena").join("extensions"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        roots.push(
            PathBuf::from(home)
                .join(".config")
                .join("athena")
                .join("extensions"),
        );
    }
    roots
}

fn scan_extensions_root(
    root: &Path,
    out: &mut Vec<LoadedExtension>,
    seen_ids: &mut BTreeSet<String>,
) {
    if !root.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                || p.symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink())
        })
        .collect();
    dirs.sort();

    for dir in dirs {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        let Ok(bundle) = load_extension_bundle(&dir) else {
            continue;
        };
        let id = bundle.manifest.extension.id.clone();
        if !seen_ids.insert(id.clone()) {
            continue;
        }

        let sidecar = root.join(format!("{name}.meta.json"));
        let inner = dir.join(EXT_META_FILENAME);
        let record = read_record(&sidecar)
            .or_else(|| read_record(&inner))
            .unwrap_or_else(|| InstalledExtensionRecord {
                id: id.clone(),
                name: bundle.manifest.extension.name.clone(),
                version: bundle.manifest.extension.version.clone(),
                source: dir.display().to_string(),
                format: bundle.format,
                commit_sha: None,
                enabled: true,
                linked: dir
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink()),
                trusted: false,
                installed_at: chrono::Utc::now(),
            });

        out.push(LoadedExtension { record, bundle });
    }
}

fn read_record(path: &Path) -> Option<InstalledExtensionRecord> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}
