use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::skills::{SkillRiskLevel, SkillScanFinding};

/// Top-level `athena-ext.toml` manifest for a modular Athena extension bundle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionManifest {
    pub extension: ExtensionMetadata,
    #[serde(default)]
    pub permissions: ExtensionPermissions,
    #[serde(default)]
    pub components: ExtensionComponents,
    #[serde(default)]
    pub tools: Vec<ExtensionToolSpec>,
    #[serde(default)]
    pub hooks: Vec<ExtensionHookSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub authors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExtensionPermissions {
    pub filesystem: Vec<String>,
    pub network: Vec<String>,
    pub env: Vec<String>,
}

impl ExtensionPermissions {
    pub fn is_empty(&self) -> bool {
        self.filesystem.is_empty() && self.network.is_empty() && self.env.is_empty()
    }

    /// Returns true if the extension requests network egress, env vars, or write FS access.
    pub fn requests_elevated_access(&self) -> bool {
        !self.network.is_empty()
            || !self.env.is_empty()
            || self.filesystem.iter().any(|p| p.starts_with("write:"))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExtensionComponents {
    pub skills_dir: Option<String>,
    pub commands_dir: Option<String>,
    pub subagents_dir: Option<String>,
    pub verifiers: Option<String>,
    pub mcp: Option<String>,
    pub theme: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionToolKind {
    Wasm,
    NativeRpc,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionToolSpec {
    pub name: String,
    pub kind: ExtensionToolKind,
    pub entry: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub schema: Option<Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreTool,
    PostTool,
    PostEdit,
    PostVerify,
    OnCompact,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreTool => "pre_tool",
            Self::PostTool => "post_tool",
            Self::PostEdit => "post_edit",
            Self::PostVerify => "post_verify",
            Self::OnCompact => "on_compact",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionHookSpec {
    pub event: HookEvent,
    pub command: Vec<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionSourceFormat {
    AthenaExt,
    ClaudeCodePlugin,
    AntigravityPlugin,
    GeminiExtension,
    RawSkillRepo,
}

impl ExtensionSourceFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AthenaExt => "athena-ext.toml",
            Self::ClaudeCodePlugin => "claude-plugin",
            Self::AntigravityPlugin => "antigravity-plugin",
            Self::GeminiExtension => "gemini-extension",
            Self::RawSkillRepo => "skill-md",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionInstallScope {
    #[default]
    Project,
    Global,
}

impl ExtensionInstallScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Global => "global",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionSlashCommand {
    pub name: String,
    pub description: String,
    pub prompt: String,
    #[serde(default)]
    pub args_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionSubagentTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub role: Option<String>,
    pub system_prompt: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionVerifierSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub when_files: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    #[default]
    Stdio,
    StreamableHttp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionMcpServerSpec {
    pub name: String,
    #[serde(default)]
    pub transport: McpTransport,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Trust card presented via `InteractionHandler` before installing an extension.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionTrustCard {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub source: String,
    pub format: ExtensionSourceFormat,
    pub commit_sha: Option<String>,
    pub trusted: bool,
    pub permissions: ExtensionPermissions,
    pub components_summary: Vec<String>,
    pub est_context_tokens: u64,
    pub risk_level: SkillRiskLevel,
    pub findings: Vec<SkillScanFinding>,
}

/// Metadata persisted in `.athena-ext-meta.json` inside an installed extension directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledExtensionRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub source: String,
    pub format: ExtensionSourceFormat,
    pub commit_sha: Option<String>,
    pub enabled: bool,
    pub linked: bool,
    pub trusted: bool,
    pub installed_at: DateTime<Utc>,
}
