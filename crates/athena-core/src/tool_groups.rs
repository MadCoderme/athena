use std::collections::{BTreeMap, BTreeSet};

use athena_types::{
    ContextRef, ToolDefinition, ToolGroup, ToolsConfig, UserInput, tool_group_for_name,
};
use serde_json::json;

pub const LOAD_TOOLS_TOOL_NAME: &str = "load_tools";

/// Static meta-tool definition kept inside `core` so its bytes never mutate
/// when deferred tool groups activate (100% prompt-cache safe).
pub fn load_tools_tool_def() -> ToolDefinition {
    ToolDefinition {
        name: LOAD_TOOLS_TOOL_NAME.to_string(),
        description: "\
Load deferred tool groups for this session when needed (pass [] or [\"list\"] to inspect). Available lazy groups:
- ast: ast_repo_map, ast_outline, read_symbol (syntax outlines)
- lsp: lsp_diagnostics, lsp_definition, lsp_references, lsp_hover (types & refs)
- web: web_search, web_fetch (docs search & fetch)
- browser: browser_open, browser_snapshot, browser_act, browser_screenshot, browser_logs, browser_eval, browser_close
- sandbox: sandbox_run, sandbox_fork, sandbox_diff, sandbox_promote, sandbox_discard
- swarm: spawn_subagent, swarm_map, swarm_race, review_diff
- skills: activate_skill, search_skills, install_skill
- git: git_status, git_diff"
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "groups": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Deferred group names to activate (e.g. [\"browser\", \"web\"] or [\"lsp\"]). Pass [] or [\"list\"] to inspect."
                }
            }
        }),
    }
}

/// Estimates JSON schema token cost (`chars / 4`).
pub fn estimate_tool_schema_tokens(defs: &[ToolDefinition]) -> usize {
    let chars: usize = defs
        .iter()
        .map(|d| serde_json::to_string(d).map(|s| s.len()).unwrap_or(0))
        .sum();
    chars.div_ceil(4)
}

/// Cache-preserving lazy tool-group state for one session.
/// Always emits `core` tools sorted alphabetically first, followed by activated
/// groups in exact activation order (sorted alphabetically within each group).
#[derive(Debug, Clone)]
pub struct ToolGroupState {
    lazy_loading: bool,
    preload_groups: BTreeSet<ToolGroup>,
    by_group: BTreeMap<ToolGroup, Vec<ToolDefinition>>,
    name_to_group: BTreeMap<String, ToolGroup>,
    activation_order: Vec<ToolGroup>,
    used_since_compact: BTreeSet<ToolGroup>,
}

impl ToolGroupState {
    pub fn new(all_defs: Vec<ToolDefinition>, config: &ToolsConfig, force_eager: bool) -> Self {
        let mut by_group: BTreeMap<ToolGroup, Vec<ToolDefinition>> = BTreeMap::new();
        let mut name_to_group: BTreeMap<String, ToolGroup> = BTreeMap::new();

        for def in all_defs {
            let group = tool_group_for_name(&def.name);
            name_to_group.insert(def.name.clone(), group.clone());
            by_group.entry(group).or_default().push(def);
        }
        for defs in by_group.values_mut() {
            defs.sort_by(|a, b| a.name.cmp(&b.name));
        }

        let lazy_loading = config.lazy_loading && !force_eager;
        let mut activation_order = vec![ToolGroup::Core];
        let mut preload_groups = BTreeSet::new();
        if lazy_loading {
            for raw in &config.preload {
                if let Some(grp) = ToolGroup::parse(raw)
                    && grp != ToolGroup::Core
                {
                    preload_groups.insert(grp.clone());
                    if !activation_order.contains(&grp) {
                        activation_order.push(grp);
                    }
                }
            }
        }

        Self {
            lazy_loading,
            preload_groups,
            by_group,
            name_to_group,
            activation_order,
            used_since_compact: BTreeSet::new(),
        }
    }

    pub fn is_lazy(&self) -> bool {
        self.lazy_loading
    }

    pub fn enabled_group_names(&self) -> Vec<String> {
        self.activation_order
            .iter()
            .filter(|g| **g != ToolGroup::Core)
            .map(ToolGroup::as_str)
            .collect()
    }

    /// Activates requested groups, preserving existing `activation_order` for cache stability.
    /// Returns `(newly_added_groups, newly_added_tool_count, schema_tokens_added)`.
    pub fn activate_groups(&mut self, groups: &[ToolGroup]) -> (Vec<ToolGroup>, usize, usize) {
        let mut added = Vec::new();
        let mut tool_count = 0usize;
        let mut tokens_added = 0usize;
        for grp in groups {
            if *grp == ToolGroup::Core || self.activation_order.contains(grp) {
                continue;
            }
            if let Some(defs) = self.by_group.get(grp)
                && !defs.is_empty()
            {
                tool_count += defs.len();
                tokens_added += estimate_tool_schema_tokens(defs);
                self.activation_order.push(grp.clone());
                added.push(grp.clone());
            }
        }
        (added, tool_count, tokens_added)
    }

    pub fn activate_by_names(
        &mut self,
        names: &[String],
    ) -> (Vec<ToolGroup>, usize, usize, Vec<String>) {
        let mut parsed = Vec::new();
        let mut unknown = Vec::new();
        for raw in names {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(grp) = ToolGroup::parse(trimmed) {
                parsed.push(grp);
            } else {
                unknown.push(trimmed.to_string());
            }
        }
        let (added, count, tok) = self.activate_groups(&parsed);
        (added, count, tok, unknown)
    }

    pub fn mark_tool_used(&mut self, tool_name: &str) {
        if let Some(grp) = self.name_to_group.get(tool_name)
            && *grp != ToolGroup::Core
        {
            self.used_since_compact.insert(grp.clone());
        }
    }

    /// Drops lazy groups that have not been called since the last compaction
    /// (always preserving `core` and configured `preload` groups).
    pub fn prune_unused(&mut self) -> Vec<ToolGroup> {
        if !self.lazy_loading {
            return Vec::new();
        }
        let mut pruned = Vec::new();
        self.activation_order.retain(|grp| {
            let keep = *grp == ToolGroup::Core
                || self.preload_groups.contains(grp)
                || self.used_since_compact.contains(grp);
            if !keep {
                pruned.push(grp.clone());
            }
            keep
        });
        self.used_since_compact.clear();
        pruned
    }

    pub fn is_tool_loaded(&self, tool_name: &str) -> bool {
        if !self.lazy_loading {
            return self.name_to_group.contains_key(tool_name);
        }
        self.name_to_group
            .get(tool_name)
            .is_some_and(|grp| self.activation_order.contains(grp))
    }

    /// Returns `Some(group)` if `tool_name` is registered in a lazy group that is NOT yet loaded.
    pub fn unloaded_group_for_tool(&self, tool_name: &str) -> Option<ToolGroup> {
        if !self.lazy_loading {
            return None;
        }
        let grp = self.name_to_group.get(tool_name)?;
        if self.activation_order.contains(grp) {
            None
        } else {
            Some(grp.clone())
        }
    }

    /// Builds the ordered `tools` array: `core` (sorted alphabetically, immutable prefix),
    /// followed by each activated group in exact activation order.
    pub fn build_active_tool_defs(&self) -> Vec<ToolDefinition> {
        let mut out = Vec::new();
        if let Some(core_defs) = self.by_group.get(&ToolGroup::Core) {
            out.extend(core_defs.iter().cloned());
        }
        if !self.lazy_loading {
            for (grp, defs) in &self.by_group {
                if *grp != ToolGroup::Core {
                    out.extend(defs.iter().cloned());
                }
            }
            return out;
        }
        for grp in &self.activation_order {
            if *grp == ToolGroup::Core {
                continue;
            }
            if let Some(defs) = self.by_group.get(grp) {
                out.extend(defs.iter().cloned());
            }
        }
        out
    }

    pub fn tool_names_in_group(&self, grp: &ToolGroup) -> Vec<String> {
        self.by_group
            .get(grp)
            .map(|defs| defs.iter().map(|d| d.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Returns `(active_schema_tokens, full_schema_tokens)`.
    pub fn schema_token_stats(&self) -> (usize, usize) {
        let active = estimate_tool_schema_tokens(&self.build_active_tool_defs());
        let all: usize = self
            .by_group
            .values()
            .map(|defs| estimate_tool_schema_tokens(defs))
            .sum();
        (active, all)
    }

    pub fn describe_status(&self) -> String {
        let mut loaded = Vec::new();
        let mut unloaded = Vec::new();
        for (grp, defs) in &self.by_group {
            let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
            let line = format!("- {}: {}", grp.as_str(), names.join(", "));
            if !self.lazy_loading || self.activation_order.contains(grp) {
                loaded.push(line);
            } else {
                unloaded.push(line);
            }
        }
        let (active_tok, full_tok) = self.schema_token_stats();
        let mut out = format!(
            "Loaded tool groups (~{active_tok} / ~{full_tok} schema tok):\n{}",
            loaded.join("\n")
        );
        if !unloaded.is_empty() {
            out.push_str("\n\nAvailable unloaded groups (call load_tools):\n");
            out.push_str(&unloaded.join("\n"));
        }
        out
    }
}

/// Zero-turn, 0ms deterministic pre-activation for unambiguous user intent.
/// Plain coding prompts return an empty vec (keeping `core` only).
pub fn preactivate_groups_for_input(
    input: &UserInput,
    skill_trigger_fired: bool,
) -> Vec<ToolGroup> {
    let mut out = Vec::new();
    let mut push_unique = |grp: ToolGroup| {
        if !out.contains(&grp) {
            out.push(grp);
        }
    };

    for r in &input.references {
        match r {
            ContextRef::Symbol { .. } => push_unique(ToolGroup::Ast),
            ContextRef::GitDiff { .. } | ContextRef::GitLog { .. } => push_unique(ToolGroup::Git),
            _ => {}
        }
    }

    let lower = input.text.to_ascii_lowercase();
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("screenshot")
        || lower.contains("click in browser")
        || lower.contains("check console errors")
        || lower.contains("open in browser")
    {
        push_unique(ToolGroup::Browser);
        push_unique(ToolGroup::Web);
    }

    if skill_trigger_fired {
        push_unique(ToolGroup::Skills);
    }

    out
}
