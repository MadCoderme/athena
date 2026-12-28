use serde::{Deserialize, Serialize};

/// Explicit classification of every tool into a cache-friendly loading group.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolGroup {
    Core,
    Git,
    Ast,
    Lsp,
    Web,
    Browser,
    Sandbox,
    Swarm,
    Skills,
    Ext(String),
    Mcp(String),
}

impl ToolGroup {
    pub fn as_str(&self) -> String {
        match self {
            Self::Core => "core".to_string(),
            Self::Git => "git".to_string(),
            Self::Ast => "ast".to_string(),
            Self::Lsp => "lsp".to_string(),
            Self::Web => "web".to_string(),
            Self::Browser => "browser".to_string(),
            Self::Sandbox => "sandbox".to_string(),
            Self::Swarm => "swarm".to_string(),
            Self::Skills => "skills".to_string(),
            Self::Ext(id) => format!("ext:{id}"),
            Self::Mcp(srv) => format!("mcp:{srv}"),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(id) = trimmed.strip_prefix("ext:") {
            return (!id.is_empty()).then(|| Self::Ext(id.to_string()));
        }
        if let Some(srv) = trimmed.strip_prefix("mcp:") {
            return (!srv.is_empty()).then(|| Self::Mcp(srv.to_string()));
        }
        match trimmed.as_str() {
            "core" => Some(Self::Core),
            "git" => Some(Self::Git),
            "ast" => Some(Self::Ast),
            "lsp" => Some(Self::Lsp),
            "web" => Some(Self::Web),
            "browser" => Some(Self::Browser),
            "sandbox" => Some(Self::Sandbox),
            "swarm" => Some(Self::Swarm),
            "skills" => Some(Self::Skills),
            _ => None,
        }
    }

    pub fn summary_hint(&self) -> &'static str {
        match self {
            Self::Core => "core file, search, bash, scout & ask tools",
            Self::Git => "git_status, git_diff",
            Self::Ast => "ast_repo_map, ast_outline, read_symbol (syntax outlines)",
            Self::Lsp => {
                "lsp_diagnostics, lsp_definition, lsp_references, lsp_hover (types & refs)"
            }
            Self::Web => "web_search, web_fetch (docs search & fetch)",
            Self::Browser => {
                "browser_open, browser_snapshot, browser_act, browser_screenshot, browser_logs, browser_eval, browser_close"
            }
            Self::Sandbox => {
                "sandbox_run, sandbox_fork, sandbox_diff, sandbox_promote, sandbox_discard"
            }
            Self::Swarm => "spawn_subagent, swarm_map, swarm_race, review_diff",
            Self::Skills => "activate_skill, search_skills, install_skill",
            Self::Ext(_) => "dynamically registered extension tool(s)",
            Self::Mcp(_) => "dynamically registered MCP server tool(s)",
        }
    }

    /// All built-in deferred (lazy) tool groups in deterministic display order.
    pub fn all_builtin_lazy() -> &'static [ToolGroup] {
        const GROUPS: &[ToolGroup] = &[
            ToolGroup::Ast,
            ToolGroup::Lsp,
            ToolGroup::Web,
            ToolGroup::Browser,
            ToolGroup::Sandbox,
            ToolGroup::Swarm,
            ToolGroup::Skills,
            ToolGroup::Git,
        ];
        GROUPS
    }
}

/// Maps every tool name to its exact [`ToolGroup`].
/// `Core` is strictly capped at 10 lean tools.
pub fn tool_group_for_name(name: &str) -> ToolGroup {
    match name {
        // Core (always loaded, exact 10 tools)
        "read_file" | "edit_file" | "write_file" | "list_dir" | "search" | "bash" | "read_blob"
        | "delegate_scout" | "ask_user" | "load_tools" => ToolGroup::Core,

        // Built-in lazy groups
        "git_status" | "git_diff" => ToolGroup::Git,
        "ast_repo_map" | "ast_outline" | "read_symbol" => ToolGroup::Ast,
        "lsp_diagnostics" | "lsp_definition" | "lsp_references" | "lsp_hover" => ToolGroup::Lsp,
        "web_search" | "web_fetch" => ToolGroup::Web,
        "browser_open" | "browser_snapshot" | "browser_act" | "browser_screenshot"
        | "browser_logs" | "browser_eval" | "browser_close" => ToolGroup::Browser,
        "sandbox_run" | "sandbox_fork" | "sandbox_diff" | "sandbox_promote" | "sandbox_discard" => {
            ToolGroup::Sandbox
        }
        "spawn_subagent" | "swarm_map" | "swarm_race" | "review_diff" => ToolGroup::Swarm,
        "activate_skill" | "search_skills" | "install_skill" => ToolGroup::Skills,
        "delegate_acp" => ToolGroup::Ext("acp".to_string()),
        other => {
            if let Some(rest) = other.strip_prefix("mcp__") {
                let server = rest.split("__").next().unwrap_or("server");
                ToolGroup::Mcp(server.to_string())
            } else if let Some(rest) = other.strip_prefix("ext__") {
                let id = rest.split("__").next().unwrap_or("custom");
                ToolGroup::Ext(id.to_string())
            } else {
                ToolGroup::Ext("custom".to_string())
            }
        }
    }
}

/// Configuration for lazy/deferred tool-group loading under `[tools]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ToolsConfig {
    pub lazy_loading: bool,
    #[serde(default)]
    pub preload: Vec<String>,
    pub prune_unused_on_compact: bool,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            lazy_loading: true,
            preload: Vec::new(),
            prune_unused_on_compact: true,
        }
    }
}
