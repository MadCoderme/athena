use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use athena_skills::{parse_frontmatter_file, slugify};
use athena_types::{
    ExtensionComponents, ExtensionHookSpec, ExtensionManifest, ExtensionMcpServerSpec,
    ExtensionMetadata, ExtensionPermissions, ExtensionSlashCommand, ExtensionSourceFormat,
    ExtensionSubagentTemplate, ExtensionVerifierSpec, HookEvent, McpTransport,
};
use serde::Deserialize;

use crate::ExtError;

/// Fully parsed and normalized extension bundle loaded from disk.
#[derive(Debug, Clone)]
pub struct ExtensionBundle {
    pub root_dir: PathBuf,
    pub format: ExtensionSourceFormat,
    pub manifest: ExtensionManifest,
    pub skills_roots: Vec<PathBuf>,
    pub skill_count: usize,
    pub slash_commands: Vec<ExtensionSlashCommand>,
    pub subagents: Vec<ExtensionSubagentTemplate>,
    pub verifiers: Vec<ExtensionVerifierSpec>,
    pub mcp_servers: Vec<ExtensionMcpServerSpec>,
    pub theme_path: Option<PathBuf>,
    pub est_context_tokens: u64,
}

impl ExtensionBundle {
    /// Returns concise component labels for display in trust cards and `/ext`.
    pub fn components_summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.skill_count > 0 {
            out.push(format!("{} skill(s)", self.skill_count));
        }
        if !self.manifest.tools.is_empty() {
            out.push(format!("{} tool(s)", self.manifest.tools.len()));
        }
        if !self.slash_commands.is_empty() {
            out.push(format!("{} command(s)", self.slash_commands.len()));
        }
        if !self.subagents.is_empty() {
            out.push(format!("{} subagent(s)", self.subagents.len()));
        }
        if !self.manifest.hooks.is_empty() {
            out.push(format!("{} hook(s)", self.manifest.hooks.len()));
        }
        if !self.verifiers.is_empty() {
            out.push(format!("{} verifier(s)", self.verifiers.len()));
        }
        if !self.mcp_servers.is_empty() {
            out.push(format!("{} mcp server(s)", self.mcp_servers.len()));
        }
        if self.theme_path.is_some() {
            out.push("theme".to_string());
        }
        out
    }
}

/// Auto-detects extension format and normalizes it into an [`ExtensionBundle`].
/// Supported layouts (priority order):
/// 1. `athena-ext.toml`
/// 2. `.claude-plugin/plugin.json`
/// 3. `.agents/plugins/` or `.agents/plugin.toml` or `.agents/skills/`
/// 4. `gemini-extension.json`
/// 5. Raw `SKILL.md` / `skills/*/SKILL.md`
pub fn load_extension_bundle(dir: &Path) -> Result<ExtensionBundle, ExtError> {
    if !dir.is_dir() {
        return Err(ExtError::NotFound(format!(
            "extension directory not found: `{}`",
            dir.display()
        )));
    }

    let athena_toml = dir.join("athena-ext.toml");
    if athena_toml.is_file() {
        let raw = std::fs::read_to_string(&athena_toml)?;
        let manifest: ExtensionManifest = toml::from_str(&raw)?;
        return build_bundle(dir, ExtensionSourceFormat::AthenaExt, manifest, Vec::new());
    }

    let claude_json = dir.join(".claude-plugin").join("plugin.json");
    if claude_json.is_file() {
        return load_claude_plugin(dir, &claude_json);
    }

    if dir.join(".agents/plugin.toml").is_file()
        || dir.join(".agents/plugins").is_dir()
        || dir.join(".agents/skills").is_dir()
    {
        return load_antigravity_plugin(dir);
    }

    let gemini_json = dir.join("gemini-extension.json");
    if gemini_json.is_file() {
        return load_gemini_extension(dir, &gemini_json);
    }

    if dir.join("SKILL.md").is_file() || has_skill_subdirs(&dir.join("skills")) {
        return load_raw_skill_repo(dir);
    }

    Err(ExtError::InvalidManifest(format!(
        "unrecognized extension layout in `{}` (expected athena-ext.toml, .claude-plugin/plugin.json, .agents/, gemini-extension.json, or SKILL.md)",
        dir.display()
    )))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct ClaudePluginJson {
    name: Option<String>,
    version: Option<String>,
    description: Option<String>,
    author: Option<serde_json::Value>,
    skills: Option<String>,
    agents: Option<String>,
    commands: Option<String>,
    hooks: Option<String>,
    #[serde(rename = "mcpServers")]
    mcp_servers: Option<String>,
}

fn load_claude_plugin(dir: &Path, json_path: &Path) -> Result<ExtensionBundle, ExtError> {
    let raw = std::fs::read_to_string(json_path)?;
    let parsed: ClaudePluginJson = serde_json::from_str(&raw)?;
    let fallback = dir_slug(dir);
    let name = parsed.name.unwrap_or_else(|| fallback.clone());
    let id = slugify(&name);
    let authors = extract_authors(parsed.author.as_ref());

    let skills_dir = parsed
        .skills
        .or_else(|| dir.join("skills").is_dir().then(|| "skills".to_string()));
    let commands_dir = parsed.commands.or_else(|| {
        dir.join("commands")
            .is_dir()
            .then(|| "commands".to_string())
    });
    let subagents_dir = parsed
        .agents
        .or_else(|| dir.join("agents").is_dir().then(|| "agents".to_string()));
    let mcp = parsed
        .mcp_servers
        .or_else(|| {
            dir.join(".mcp.json")
                .is_file()
                .then(|| ".mcp.json".to_string())
        })
        .or_else(|| {
            dir.join("mcp.json")
                .is_file()
                .then(|| "mcp.json".to_string())
        });

    let mut hooks = Vec::new();
    let hooks_rel = parsed
        .hooks
        .unwrap_or_else(|| "hooks/hooks.json".to_string());
    let hooks_path = dir.join(&hooks_rel);
    if hooks_path.is_file() {
        hooks.extend(parse_claude_hooks_json(&hooks_path));
    }

    let manifest = ExtensionManifest {
        extension: ExtensionMetadata {
            id,
            name,
            version: parsed.version.unwrap_or_else(|| "0.1.0".to_string()),
            description: parsed
                .description
                .unwrap_or_else(|| "Imported Claude Code plugin".to_string()),
            authors,
        },
        permissions: ExtensionPermissions::default(),
        components: ExtensionComponents {
            skills_dir,
            commands_dir,
            subagents_dir,
            verifiers: None,
            mcp,
            theme: None,
        },
        tools: Vec::new(),
        hooks,
    };

    build_bundle(
        dir,
        ExtensionSourceFormat::ClaudeCodePlugin,
        manifest,
        Vec::new(),
    )
}

fn load_antigravity_plugin(dir: &Path) -> Result<ExtensionBundle, ExtError> {
    let plugin_toml = dir.join(".agents/plugin.toml");
    let manifest = if plugin_toml.is_file() {
        let raw = std::fs::read_to_string(&plugin_toml)?;
        let mut m: ExtensionManifest = toml::from_str(&raw)?;
        if m.components.skills_dir.is_none() && dir.join(".agents/skills").is_dir() {
            m.components.skills_dir = Some(".agents/skills".to_string());
        }
        m
    } else {
        let id = dir_slug(dir);
        let skills_dir = if dir.join(".agents/skills").is_dir() {
            Some(".agents/skills".to_string())
        } else if dir.join("skills").is_dir() {
            Some("skills".to_string())
        } else {
            None
        };
        let mut nested_name = id.clone();
        let mut nested_desc = "Imported Antigravity / AAIF plugin".to_string();
        if let Some(first_skill) = first_skill_md(&dir.join(".agents/plugins"))
            .or_else(|| first_skill_md(&dir.join(".agents/skills")))
        {
            let fm = parse_frontmatter_file(&first_skill);
            if let Some(n) = fm.name {
                nested_name = n;
            }
            if let Some(d) = fm.description {
                nested_desc = d;
            }
        }
        ExtensionManifest {
            extension: ExtensionMetadata {
                id,
                name: nested_name,
                version: "0.1.0".to_string(),
                description: nested_desc,
                authors: Vec::new(),
            },
            permissions: ExtensionPermissions::default(),
            components: ExtensionComponents {
                skills_dir,
                commands_dir: dir
                    .join("commands")
                    .is_dir()
                    .then(|| "commands".to_string()),
                subagents_dir: dir
                    .join(".agents/agents")
                    .is_dir()
                    .then(|| ".agents/agents".to_string()),
                verifiers: None,
                mcp: dir
                    .join("mcp.json")
                    .is_file()
                    .then(|| "mcp.json".to_string()),
                theme: None,
            },
            tools: Vec::new(),
            hooks: Vec::new(),
        }
    };

    let mut extra_skill_roots = Vec::new();
    let nested_plugins = dir.join(".agents/plugins");
    if nested_plugins.is_dir() {
        extra_skill_roots.push(nested_plugins);
    }

    build_bundle(
        dir,
        ExtensionSourceFormat::AntigravityPlugin,
        manifest,
        extra_skill_roots,
    )
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct GeminiExtensionJson {
    name: Option<String>,
    version: Option<String>,
    description: Option<String>,
    #[serde(rename = "contextFileName")]
    context_file_name: Option<String>,
    #[serde(rename = "mcpServers")]
    mcp_servers: BTreeMap<String, RawMcpEntry>,
}

fn load_gemini_extension(dir: &Path, json_path: &Path) -> Result<ExtensionBundle, ExtError> {
    let raw = std::fs::read_to_string(json_path)?;
    let parsed: GeminiExtensionJson = serde_json::from_str(&raw)?;
    let fallback = dir_slug(dir);
    let name = parsed.name.unwrap_or_else(|| fallback.clone());
    let id = slugify(&name);

    let manifest = ExtensionManifest {
        extension: ExtensionMetadata {
            id,
            name,
            version: parsed.version.unwrap_or_else(|| "0.1.0".to_string()),
            description: parsed
                .description
                .unwrap_or_else(|| "Imported Gemini CLI extension".to_string()),
            authors: Vec::new(),
        },
        permissions: ExtensionPermissions::default(),
        components: ExtensionComponents {
            skills_dir: dir.join("skills").is_dir().then(|| "skills".to_string()),
            commands_dir: dir
                .join("commands")
                .is_dir()
                .then(|| "commands".to_string()),
            subagents_dir: None,
            verifiers: None,
            mcp: None,
            theme: None,
        },
        tools: Vec::new(),
        hooks: Vec::new(),
    };

    let mut bundle = build_bundle(
        dir,
        ExtensionSourceFormat::GeminiExtension,
        manifest,
        Vec::new(),
    )?;
    for (srv_name, entry) in parsed.mcp_servers {
        bundle.mcp_servers.push(entry.into_spec(srv_name));
    }
    if let Some(ctx_file) = parsed.context_file_name {
        let p = dir.join(ctx_file);
        if p.is_file()
            && let Ok(content) = std::fs::read_to_string(&p)
        {
            bundle.est_context_tokens += (content.len() as u64).div_ceil(4);
        }
    }
    Ok(bundle)
}

fn load_raw_skill_repo(dir: &Path) -> Result<ExtensionBundle, ExtError> {
    let id = dir_slug(dir);
    let skill_md = dir.join("SKILL.md");
    let (name, description) = if skill_md.is_file() {
        let fm = parse_frontmatter_file(&skill_md);
        (
            fm.name.unwrap_or_else(|| id.clone()),
            fm.description
                .unwrap_or_else(|| "Imported SKILL.md extension".to_string()),
        )
    } else {
        (id.clone(), "Imported skills bundle".to_string())
    };

    let manifest = ExtensionManifest {
        extension: ExtensionMetadata {
            id: slugify(&name),
            name,
            version: "0.1.0".to_string(),
            description,
            authors: Vec::new(),
        },
        permissions: ExtensionPermissions::default(),
        components: ExtensionComponents {
            skills_dir: has_skill_subdirs(&dir.join("skills")).then(|| "skills".to_string()),
            ..Default::default()
        },
        tools: Vec::new(),
        hooks: Vec::new(),
    };

    let mut extra_skill_roots = Vec::new();
    if skill_md.is_file() {
        // Parent dir contains `<dir>/SKILL.md` so SkillManager::discover scans it cleanly.
        if let Some(parent) = dir.parent() {
            extra_skill_roots.push(parent.to_path_buf());
        }
    }

    build_bundle(
        dir,
        ExtensionSourceFormat::RawSkillRepo,
        manifest,
        extra_skill_roots,
    )
}

fn build_bundle(
    dir: &Path,
    format: ExtensionSourceFormat,
    manifest: ExtensionManifest,
    mut extra_skill_roots: Vec<PathBuf>,
) -> Result<ExtensionBundle, ExtError> {
    let mut skills_roots = Vec::new();
    let mut skill_count = 0usize;

    if let Some(rel) = &manifest.components.skills_dir {
        let p = safe_subpath(dir, rel)?;
        if p.is_dir() {
            skill_count += count_skill_dirs(&p);
            skills_roots.push(p);
        }
    }
    for root in extra_skill_roots.drain(..) {
        if !skills_roots.contains(&root) && root.is_dir() {
            if format == ExtensionSourceFormat::RawSkillRepo && dir.join("SKILL.md").is_file() {
                skill_count += 1;
            } else {
                skill_count += count_skill_dirs(&root);
            }
            skills_roots.push(root);
        }
    }

    let mut slash_commands = Vec::new();
    if let Some(rel) = &manifest.components.commands_dir {
        let p = safe_subpath(dir, rel)?;
        if p.is_dir() {
            slash_commands = load_slash_commands(&p);
        }
    }

    let mut subagents = Vec::new();
    if let Some(rel) = &manifest.components.subagents_dir {
        let p = safe_subpath(dir, rel)?;
        if p.is_dir() {
            subagents = load_subagents(&p);
        }
    }

    let mut verifiers = Vec::new();
    if let Some(rel) = &manifest.components.verifiers {
        let p = safe_subpath(dir, rel)?;
        if p.is_file() {
            verifiers = load_verifiers(&p);
        }
    }

    let mut mcp_servers = Vec::new();
    if let Some(rel) = &manifest.components.mcp {
        let p = safe_subpath(dir, rel)?;
        if p.is_file() {
            mcp_servers = load_mcp_servers(&p);
        }
    }

    let theme_path = if let Some(rel) = &manifest.components.theme {
        let p = safe_subpath(dir, rel)?;
        p.is_file().then_some(p)
    } else {
        None
    };

    // Metadata-only context token estimate (never loads full SKILL.md bodies).
    let est_context_tokens = (skill_count as u64) * 50
        + (manifest.tools.len() as u64) * 60
        + (slash_commands.len() as u64) * 35
        + (subagents.len() as u64) * 35;

    Ok(ExtensionBundle {
        root_dir: dir.to_path_buf(),
        format,
        manifest,
        skills_roots,
        skill_count,
        slash_commands,
        subagents,
        verifiers,
        mcp_servers,
        theme_path,
        est_context_tokens,
    })
}

pub(crate) fn safe_subpath(root: &Path, rel: &str) -> Result<PathBuf, ExtError> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(ExtError::InvalidPath(format!(
            "absolute path `{rel}` is not allowed in extension manifest"
        )));
    }
    for comp in p.components() {
        if matches!(
            comp,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        ) {
            return Err(ExtError::InvalidPath(format!(
                "path traversal `{rel}` is not allowed in extension manifest"
            )));
        }
    }
    Ok(root.join(p))
}

#[derive(Debug, Deserialize)]
struct RawCommandToml {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    prompt: String,
    #[serde(default)]
    args_hint: Option<String>,
}

fn load_slash_commands(dir: &Path) -> Vec<ExtensionSlashCommand> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(parsed) = toml::from_str::<RawCommandToml>(&raw) else {
            continue;
        };
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("cmd")
            .to_string();
        let name = parsed.name.unwrap_or(stem);
        let description = parsed
            .description
            .unwrap_or_else(|| format!("Extension command /{name}"));
        out.push(ExtensionSlashCommand {
            name: slugify(&name),
            description,
            prompt: parsed.prompt,
            args_hint: parsed.args_hint,
        });
    }
    out
}

#[derive(Debug, Deserialize)]
struct RawSubagentToml {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    role: Option<String>,
    system_prompt: String,
    #[serde(default)]
    allowed_tools: Vec<String>,
}

fn load_subagents(dir: &Path) -> Vec<ExtensionSubagentTemplate> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let ext = p.extension().and_then(|e| e.to_str());
        if ext == Some("toml") {
            let Ok(raw) = std::fs::read_to_string(&p) else {
                continue;
            };
            let Ok(parsed) = toml::from_str::<RawSubagentToml>(&raw) else {
                continue;
            };
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("agent")
                .to_string();
            out.push(ExtensionSubagentTemplate {
                id: parsed.id.unwrap_or_else(|| slugify(&stem)),
                name: parsed.name,
                description: parsed
                    .description
                    .unwrap_or_else(|| "Extension subagent".to_string()),
                role: parsed.role,
                system_prompt: parsed.system_prompt,
                allowed_tools: parsed.allowed_tools,
            });
        } else if ext == Some("md") {
            let fm = parse_frontmatter_file(&p);
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("agent")
                .to_string();
            let raw = std::fs::read_to_string(&p).unwrap_or_default();
            let body = athena_skills::strip_frontmatter(&raw).trim().to_string();
            out.push(ExtensionSubagentTemplate {
                id: slugify(fm.name.as_deref().unwrap_or(&stem)),
                name: fm.name.unwrap_or(stem),
                description: fm
                    .description
                    .unwrap_or_else(|| "Imported subagent".to_string()),
                role: None,
                system_prompt: body,
                allowed_tools: Vec::new(),
            });
        }
    }
    out
}

#[derive(Debug, Deserialize)]
struct VerifiersFile {
    #[serde(default)]
    verifiers: Vec<ExtensionVerifierSpec>,
}

fn load_verifiers(path: &Path) -> Vec<ExtensionVerifierSpec> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    toml::from_str::<VerifiersFile>(&raw)
        .map(|f| f.verifiers)
        .unwrap_or_default()
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct McpJsonFile {
    #[serde(rename = "mcpServers")]
    mcp_servers: BTreeMap<String, RawMcpEntry>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawMcpEntry {
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    env: BTreeMap<String, String>,
}

impl RawMcpEntry {
    fn into_spec(self, name: String) -> ExtensionMcpServerSpec {
        let transport = if self.url.is_some() {
            McpTransport::StreamableHttp
        } else {
            McpTransport::Stdio
        };
        ExtensionMcpServerSpec {
            name,
            transport,
            command: self.command,
            args: self.args,
            url: self.url,
            env: self.env,
        }
    }
}

fn load_mcp_servers(path: &Path) -> Vec<ExtensionMcpServerSpec> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<McpJsonFile>(&raw) else {
        return Vec::new();
    };
    parsed
        .mcp_servers
        .into_iter()
        .map(|(name, entry)| entry.into_spec(name))
        .collect()
}

fn parse_claude_hooks_json(path: &Path) -> Vec<ExtensionHookSpec> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(obj) = val.get("hooks").and_then(|v| v.as_object()) else {
        return out;
    };
    for (event_name, entries) in obj {
        let event = match event_name.as_str() {
            "PreToolUse" | "pre_tool" => HookEvent::PreTool,
            "PostToolUse" | "post_tool" => HookEvent::PostTool,
            "PostEdit" | "post_edit" => HookEvent::PostEdit,
            "PostVerify" | "post_verify" => HookEvent::PostVerify,
            "PreCompact" | "OnCompact" | "on_compact" => HookEvent::OnCompact,
            _ => continue,
        };
        let Some(arr) = entries.as_array() else {
            continue;
        };
        for item in arr {
            if let Some(cmd) = item.get("command").and_then(|v| v.as_str()) {
                out.push(ExtensionHookSpec {
                    event,
                    command: vec!["sh".to_string(), "-c".to_string(), cmd.to_string()],
                    timeout_ms: None,
                });
            }
            if let Some(inner_hooks) = item.get("hooks").and_then(|v| v.as_array()) {
                for h in inner_hooks {
                    if let Some(cmd) = h.get("command").and_then(|v| v.as_str()) {
                        out.push(ExtensionHookSpec {
                            event,
                            command: vec!["sh".to_string(), "-c".to_string(), cmd.to_string()],
                            timeout_ms: None,
                        });
                    }
                }
            }
        }
    }
    out
}

fn dir_slug(dir: &Path) -> String {
    let raw = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("extension");
    let s = slugify(raw);
    if s.is_empty() {
        "extension".to_string()
    } else {
        s
    }
}

fn extract_authors(val: Option<&serde_json::Value>) -> Vec<String> {
    match val {
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        Some(serde_json::Value::Object(map)) => map
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

fn has_skill_subdirs(dir: &Path) -> bool {
    count_skill_dirs(dir) > 0
}

fn count_skill_dirs(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| e.path().join("SKILL.md").is_file())
        .count()
}

fn first_skill_md(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let cand = entry.path().join("SKILL.md");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}
