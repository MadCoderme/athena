use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use athena_types::{
    AthenaConfig, BackendKind, ModelConfig, ProviderKind, SecretResolver, VerifierPreset,
};

use crate::env_secrets::{DotEnvSecretResolver, save_dotenv_keys};
use crate::ui::{AltScreenGuard, Ui};

pub struct WizardResult {
    pub config: AthenaConfig,
    pub launch_chat: bool,
}

/// Renders a crisp, GUI-like dashboard card summarizing environment, models, guardrails, and keys.
pub fn print_config_dashboard(
    ui: &Ui,
    workspace_root: &Path,
    config: &AthenaConfig,
    secrets: &dyn SecretResolver,
    session_count: Option<usize>,
) {
    let mut env_rows = vec![
        ("Workspace", workspace_root.display().to_string()),
        (
            "Backend",
            match config.workspace.backend {
                BackendKind::Local => "local (path-jailed)".to_string(),
                BackendKind::GitWorktree => "git_worktree (isolated)".to_string(),
            },
        ),
        (
            "Budget",
            format!(
                "${:.2}/task · {} repair cycles · {} steps/node",
                config.workspace.max_task_cost_usd,
                config.workspace.max_repair_cycles,
                config.workspace.max_steps_per_node
            ),
        ),
        (
            "Verifier",
            if config.verifiers.custom_commands.is_empty() {
                format!("{:?}", config.verifiers.preset).to_lowercase()
            } else {
                config.verifiers.custom_commands.join(" && ")
            },
        ),
    ];
    if let Some(n) = session_count {
        env_rows.push(("Sessions", format!("{n} saved in .athena/sessions.db")));
    }
    ui.print_kv_panel("Environment", &env_rows);

    let mut model_rows: Vec<(&str, String)> = Vec::new();
    let fmt_role = |opt: Option<&ModelConfig>| -> String {
        match opt {
            Some(m) => {
                let fb = m
                    .fallback_model
                    .as_deref()
                    .map(|f| {
                        let fb_prov = m.fallback_provider.as_ref().unwrap_or(&m.provider).as_str();
                        format!("  (fallback: {fb_prov}/{f})")
                    })
                    .unwrap_or_default();
                format!("{}/{}{}", m.provider.as_str(), m.model, ui.dim(&fb))
            }
            None => ui.dim("(disabled)"),
        }
    };
    model_rows.push(("coder", fmt_role(Some(&config.models.coder))));
    model_rows.push(("scout", fmt_role(config.models.scout.as_ref())));
    model_rows.push(("verify", fmt_role(config.models.verify.as_ref())));
    model_rows.push(("escalate", fmt_role(config.models.escalate.as_ref())));
    model_rows.push(("vision", fmt_role(config.models.vision.as_ref())));
    ui.print_kv_panel("Models", &model_rows);

    let keys = collect_required_api_keys(config);
    if !keys.is_empty() {
        let key_rows: Vec<(&str, String)> = keys
            .iter()
            .map(|k| (k.as_str(), ui.status_badge(secrets.resolve(k).is_some())))
            .collect();
        ui.print_kv_panel("API Keys", &key_rows);
    }
}

/// Runs the 5-step interactive configuration wizard directly in the CLI.
pub fn run_setup_wizard(
    ui: &Ui,
    workspace_root: &Path,
    global_target: bool,
    existing: Option<AthenaConfig>,
) -> Result<WizardResult, String> {
    let _screen = AltScreenGuard::enter_if_tty(ui);
    run_setup_wizard_in_place(ui, workspace_root, global_target, existing)
}

/// Runs the 5-step wizard in the current screen buffer (for callers that already hold `AltScreenGuard`).
pub fn run_setup_wizard_in_place(
    ui: &Ui,
    workspace_root: &Path,
    global_target: bool,
    existing: Option<AthenaConfig>,
) -> Result<WizardResult, String> {
    const TOTAL: usize = 5;
    let mut config = existing.unwrap_or_default();
    let secrets = DotEnvSecretResolver::load(workspace_root);

    // ── Step 1: Environment & Execution Backend ─────────────────────────────
    ui.clear_screen();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    ui.print_step_header(
        1,
        TOTAL,
        "Environment & Safety",
        "Auto-detecting workspace tools and choosing how Athena runs edits.",
    );
    show_detected_tools(ui, workspace_root);
    println!();

    let backend_idx = ui.prompt_select(
        "Execution Backend",
        &[
            (
                "local",
                "Edit files directly inside this repo (path-jailed)",
            ),
            (
                "git_worktree",
                "Run inside an isolated temporary git worktree",
            ),
        ],
        if config.workspace.backend == BackendKind::GitWorktree {
            1
        } else {
            0
        },
    )?;
    config.workspace.backend = if backend_idx == 1 {
        BackendKind::GitWorktree
    } else {
        BackendKind::Local
    };

    let verifier_idx = ui.prompt_select(
        "Verifier Preset",
        &[
            ("auto", "Auto-detect Cargo, Python, TypeScript/Node, or Go"),
            ("rust", "cargo check + cargo test"),
            ("python", "ruff / pytest / python3 unittest"),
            ("web-ts", "tsc --noEmit + npm test"),
            ("go", "go test ./..."),
            ("none", "Disable automatic post-edit verification"),
            ("custom", "Specify custom verification command(s)"),
        ],
        0,
    )?;
    config.verifiers.custom_commands.clear();
    config.verifiers.preset = match verifier_idx {
        0 => VerifierPreset::Auto,
        1 => VerifierPreset::Rust,
        2 => VerifierPreset::Python,
        3 => VerifierPreset::WebTs,
        4 => VerifierPreset::Go,
        5 => VerifierPreset::None,
        _ => {
            let cmd = ui.prompt_input("Custom verifier command", None)?;
            if !cmd.trim().is_empty() {
                config.verifiers.custom_commands.push(cmd);
            }
            VerifierPreset::Auto
        }
    };

    // ── Step 2: Budget & Context Guardrails ─────────────────────────────────
    ui.clear_screen();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    ui.print_step_header(
        2,
        TOTAL,
        "Budget & Context Guardrails",
        "Hard code-enforced limits to protect tokens and prevent runaway loops.",
    );
    config.workspace.max_task_cost_usd = ui.prompt_f64(
        "Max task cost ceiling (USD)",
        config.workspace.max_task_cost_usd,
    )?;
    config.workspace.max_repair_cycles = ui.prompt_usize(
        "Max repair cycles before escalating",
        config.workspace.max_repair_cycles,
    )?;
    config.workspace.max_steps_per_node = ui.prompt_usize(
        "Max tool steps per node",
        config.workspace.max_steps_per_node,
    )?;
    config.context.prompt_cache_align = ui.prompt_confirm(
        "Pin prompt-cache prefix breakpoints?",
        config.context.prompt_cache_align,
    )?;
    config.context.rtk_log_minify = ui.prompt_confirm(
        "Minify noisy test/build logs (RTK filter)?",
        config.context.rtk_log_minify,
    )?;
    config.context.block_duplicate_calls = ui.prompt_confirm(
        "Block duplicate identical read/search calls?",
        config.context.block_duplicate_calls,
    )?;

    // ── Step 3: Primary Model (`coder`) ─────────────────────────────────────
    ui.clear_screen();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    ui.print_step_header(
        3,
        TOTAL,
        "Primary Model (coder)",
        "Choose a preset or configure your primary coding provider and model.",
    );
    let preset_idx = ui.prompt_select(
        "Quick Preset",
        &[
            (
                "free",
                "OpenRouter free + Groq (cross-provider 429 fallbacks)",
            ),
            ("google", "Google Gemini (Pro / Flash with fallbacks)"),
            (
                "anthropic",
                "Anthropic Claude (Sonnet / Opus / Haiku + fallbacks)",
            ),
            ("openai", "OpenAI (GPT-5 / GPT-5-mini + fallbacks)"),
            ("ollama", "100% local Ollama (zero API cost + fallbacks)"),
            (
                "hybrid",
                "Ollama scout + Anthropic coder + OpenAI verify + Gemini",
            ),
            ("custom", "Configure provider, model & fallbacks manually"),
        ],
        0,
    )?;

    let preset_name = match preset_idx {
        0 => Some("free"),
        1 => Some("google"),
        2 => Some("anthropic"),
        3 => Some("openai"),
        4 => Some("ollama"),
        5 => Some("hybrid"),
        _ => None,
    };

    if let Some(name) = preset_name
        && let Ok(mut tpl) = toml::from_str::<AthenaConfig>(&AthenaConfig::default_template(name))
    {
        tpl.workspace = config.workspace.clone();
        tpl.context = config.context.clone();
        tpl.verifiers = config.verifiers.clone();
        config = tpl;
        ui.print_ok(&format!("Loaded `{name}` model preset (with fallbacks)."));
    }

    if preset_idx == 6
        || ui.prompt_confirm("Customize the primary `coder` model?", preset_idx == 6)?
    {
        config.models.coder = prompt_model_config(ui, "coder", Some(&config.models.coder))?;
    } else if ui.prompt_confirm("Change or disable `coder` fallback model?", false)? {
        let (fb_provider, fb_model) = prompt_fallback_config(ui, "coder", &config.models.coder)?;
        config.models.coder.fallback_provider = fb_provider;
        config.models.coder.fallback_model = fb_model;
    }

    // ── Step 4: Specialist Roles ────────────────────────────────────────────
    ui.clear_screen();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    ui.print_step_header(
        4,
        TOTAL,
        "Specialist Roles (optional)",
        "Assign cheap/fast models for `delegate_scout`, triage, escalation, and vision.",
    );
    if ui.prompt_confirm(
        "Customize optional roles (scout / verify / escalate / vision)?",
        false,
    )? {
        config.models.scout = prompt_optional_role(
            ui,
            "scout",
            config.models.scout.as_ref(),
            &config.models.coder,
        )?;
        config.models.verify = prompt_optional_role(
            ui,
            "verify",
            config.models.verify.as_ref(),
            &config.models.coder,
        )?;
        config.models.escalate = prompt_optional_role(
            ui,
            "escalate",
            config.models.escalate.as_ref(),
            &config.models.coder,
        )?;
        config.models.vision = prompt_optional_role(
            ui,
            "vision",
            config.models.vision.as_ref(),
            &config.models.coder,
        )?;
    } else {
        ui.print_info("Keeping preset specialist roles.");
    }

    // ── Step 5: API Keys & Save ─────────────────────────────────────────────
    ui.clear_screen();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    ui.print_step_header(
        5,
        TOTAL,
        "API Keys & Save",
        "Keys are never written inside athena.toml — only referenced via env var name.",
    );
    let required_keys = collect_required_api_keys(&config);
    let mut new_keys: BTreeMap<String, String> = BTreeMap::new();

    if required_keys.is_empty() {
        ui.print_ok("No API keys required (local/keyless configuration).");
    } else {
        for key in &required_keys {
            let is_set = secrets.resolve(key).is_some();
            println!("    {key:<22} {}", ui.status_badge(is_set));
        }
        println!();
        for key in &required_keys {
            let is_set = secrets.resolve(key).is_some();
            if let Some(val) = ui.prompt_secret(&format!("Enter {key}"), is_set)? {
                new_keys.insert(key.clone(), val);
            }
        }
    }

    if !new_keys.is_empty() {
        let storage_idx = ui.prompt_select(
            "Where should these API keys be saved?",
            &[
                (
                    "Save to ./.env",
                    "chmod 0600 and auto-added to .gitignore (works immediately)",
                ),
                (
                    "Print export commands",
                    "Copy into ~/.bashrc or ~/.zshrc manually",
                ),
                ("Skip", "Configure keys later"),
            ],
            0,
        )?;
        match storage_idx {
            0 => {
                save_dotenv_keys(workspace_root, &new_keys)?;
                ui.print_ok("Saved API keys to ./.env (mode 0600, gitignored).");
            }
            1 => {
                println!();
                for k in new_keys.keys() {
                    println!("    export {k}=\"<your-key>\"");
                }
                ui.print_info("Paste the export lines above into your shell profile.");
            }
            _ => ui.print_info("Skipped writing API keys."),
        }
    }

    // Review & persist config file
    println!();
    let updated_secrets = DotEnvSecretResolver::load(workspace_root);
    print_config_dashboard(ui, workspace_root, &config, &updated_secrets, None);
    println!();

    let saved_path = if global_target {
        AthenaConfig::default_user_config_path()
            .ok_or_else(|| "could not determine user config path (~/.config/athena)".to_string())?
    } else {
        workspace_root.join("athena.toml")
    };

    if let Some(parent) = saved_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    if ui.prompt_confirm(
        &format!("Save configuration to {}?", saved_path.display()),
        true,
    )? {
        let toml_text = format!(
            "# Generated by `athena setup`\n# API keys are resolved from env vars or ./.env (never stored here).\n\n{}",
            toml::to_string_pretty(&config).map_err(|e| e.to_string())?
        );
        std::fs::write(&saved_path, toml_text)
            .map_err(|e| format!("failed to write {}: {e}", saved_path.display()))?;
        ui.print_ok(&format!("Saved {}", saved_path.display()));
    } else {
        ui.print_warn("Configuration was not written to disk.");
    }

    let launch_chat = ui.prompt_confirm("Launch interactive Athena chat now?", true)?;
    Ok(WizardResult {
        config,
        launch_chat,
    })
}

fn show_detected_tools(ui: &Ui, root: &Path) {
    let checks = [
        ("git", cmd_exists("git")),
        ("cargo", cmd_exists("cargo")),
        ("python3", cmd_exists("python3")),
        ("pytest", cmd_exists("pytest")),
        ("ruff", cmd_exists("ruff")),
        ("node", cmd_exists("node")),
        ("npx", cmd_exists("npx")),
        ("go", cmd_exists("go")),
    ];
    let mut found = Vec::new();
    for (name, ok) in checks {
        if ok {
            found.push(ui.green(name));
        }
    }
    let has_git_repo = root.join(".git").exists();
    ui.print_info(&format!(
        "Workspace: {} ({})",
        root.display(),
        if has_git_repo {
            "git repo detected"
        } else {
            "not a git repo"
        }
    ));
    if !found.is_empty() {
        ui.print_ok(&format!("Detected tools: {}", found.join(", ")));
    }
}

fn prompt_optional_role(
    ui: &Ui,
    role: &str,
    current: Option<&ModelConfig>,
    coder: &ModelConfig,
) -> Result<Option<ModelConfig>, String> {
    let choice = ui.prompt_select(
        &format!("Role: {role}"),
        &[
            ("Keep current", ""),
            ("Use same as coder", "Reuse primary provider/model"),
            ("Configure custom model", "Pick provider, model & fallback"),
            (
                "Configure fallback only",
                "Keep model, update/clear its 429 fallback",
            ),
            ("Disable this role", "Skip configuring this role"),
        ],
        0,
    )?;
    match choice {
        0 => Ok(current.cloned()),
        1 => Ok(Some(coder.clone())),
        2 => Ok(Some(prompt_model_config(ui, role, current)?)),
        3 => {
            if let Some(mut cfg) = current.cloned() {
                let (fb_provider, fb_model) = prompt_fallback_config(ui, role, &cfg)?;
                cfg.fallback_provider = fb_provider;
                cfg.fallback_model = fb_model;
                Ok(Some(cfg))
            } else {
                Ok(Some(prompt_model_config(ui, role, None)?))
            }
        }
        _ => Ok(None),
    }
}

fn prompt_model_config(
    ui: &Ui,
    role: &str,
    current: Option<&ModelConfig>,
) -> Result<ModelConfig, String> {
    let default_provider = current
        .map(|m| m.provider.clone())
        .unwrap_or(ProviderKind::OpenRouter);
    let provider = prompt_provider(ui, &format!("{role} provider"), &default_provider)?;
    let default_model = current.map(|m| m.model.as_str());
    let model = prompt_model_id(ui, &provider, default_model)?;

    let default_url = match provider {
        ProviderKind::Custom(_) => current.and_then(|m| m.base_url.as_deref()),
        _ => current
            .and_then(|m| m.base_url.as_deref())
            .or(match provider {
                ProviderKind::OpenAiCompat => Some("https://api.openai.com/v1"),
                ProviderKind::OpenRouter => Some("https://openrouter.ai/api/v1"),
                ProviderKind::Groq => Some("https://api.groq.com/openai/v1"),
                ProviderKind::Ollama => Some("http://localhost:11434/v1"),
                _ => None,
            }),
    };
    let base_url = match provider {
        ProviderKind::Custom(_) => Some(ui.prompt_input("Base URL (required)", default_url)?),
        ProviderKind::OpenAiCompat | ProviderKind::Ollama => {
            let v = ui.prompt_input("Base URL (Enter for default)", default_url)?;
            if v.is_empty() { None } else { Some(v) }
        }
        _ => None,
    };

    let api_key_env = match provider.default_api_key_env() {
        Some(default_env) => {
            let entered = ui.prompt_input("API key env var", Some(default_env))?;
            if entered.is_empty() {
                None
            } else {
                Some(entered)
            }
        }
        None if provider == ProviderKind::Ollama => None,
        None => {
            let entered = ui.prompt_input("API key env var (optional)", None)?;
            if entered.is_empty() {
                None
            } else {
                Some(entered)
            }
        }
    };

    let supports_vision = ui.prompt_confirm(
        "Does this model support image/PDF vision?",
        current.is_some_and(|m| m.supports_vision),
    )?;

    let mut cfg = ModelConfig {
        provider,
        model,
        base_url,
        api_key_env,
        supports_vision,
        max_tokens: current.and_then(|m| m.max_tokens).or(Some(4096)),
        temperature: current.and_then(|m| m.temperature).or(Some(0.0)),
        extra_headers: BTreeMap::new(),
        fallback_provider: current.and_then(|m| m.fallback_provider.clone()),
        fallback_model: current.and_then(|m| m.fallback_model.clone()),
        context_window: current.and_then(|m| m.context_window),
        max_request_tokens: current.and_then(|m| m.max_request_tokens),
    };
    let (fb_provider, fb_model) = prompt_fallback_config(ui, role, &cfg)?;
    cfg.fallback_provider = fb_provider;
    cfg.fallback_model = fb_model;
    Ok(cfg)
}

fn prompt_fallback_config(
    ui: &Ui,
    role: &str,
    model_cfg: &ModelConfig,
) -> Result<(Option<ProviderKind>, Option<String>), String> {
    let has_fb = model_cfg.fallback_model.is_some();
    let current_desc = match (&model_cfg.fallback_provider, &model_cfg.fallback_model) {
        (Some(p), Some(m)) => format!("Keep {}/{}", p.as_str(), m),
        (None, Some(m)) => format!("Keep {}/{}", model_cfg.provider.as_str(), m),
        _ => "Keep disabled".to_string(),
    };
    let choice = ui.prompt_select(
        &format!("Fallback for `{role}` (used on 429 rate limits)"),
        &[
            (current_desc.as_str(), ""),
            ("Configure fallback", "Pick fallback provider & model"),
            ("Disable fallback", "No automatic fallback on 429"),
        ],
        if has_fb { 0 } else { 1 },
    )?;
    match choice {
        0 => Ok((
            model_cfg.fallback_provider.clone(),
            model_cfg.fallback_model.clone(),
        )),
        1 => {
            let fb_provider = prompt_provider(
                ui,
                &format!("{role} fallback provider"),
                model_cfg
                    .fallback_provider
                    .as_ref()
                    .unwrap_or(&model_cfg.provider),
            )?;
            let fb_model = prompt_model_id(ui, &fb_provider, model_cfg.fallback_model.as_deref())?;
            Ok((Some(fb_provider), Some(fb_model)))
        }
        _ => Ok((None, None)),
    }
}

fn prompt_provider(ui: &Ui, title: &str, default: &ProviderKind) -> Result<ProviderKind, String> {
    let options = [
        ("openrouter", "OpenRouter multi-model gateway"),
        ("groq", "Groq fast inference API"),
        ("anthropic", "Anthropic Claude API"),
        ("openai-compat", "OpenAI / OpenAI-compatible API"),
        ("gemini", "Google Gemini API"),
        ("ollama", "Local Ollama server"),
        ("custom", "Custom registered provider name"),
    ];
    let default_idx = match default {
        ProviderKind::OpenRouter => 0,
        ProviderKind::Groq => 1,
        ProviderKind::Anthropic => 2,
        ProviderKind::OpenAiCompat => 3,
        ProviderKind::Gemini => 4,
        ProviderKind::Ollama => 5,
        ProviderKind::Custom(_) => 6,
    };
    let idx = ui.prompt_select(title, &options, default_idx)?;
    Ok(match idx {
        0 => ProviderKind::OpenRouter,
        1 => ProviderKind::Groq,
        2 => ProviderKind::Anthropic,
        3 => ProviderKind::OpenAiCompat,
        4 => ProviderKind::Gemini,
        5 => ProviderKind::Ollama,
        _ => {
            let name = ui.prompt_input("Custom provider identifier", None)?;
            ProviderKind::from_name(&name)?
        }
    })
}

fn prompt_model_id(
    ui: &Ui,
    provider: &ProviderKind,
    current: Option<&str>,
) -> Result<String, String> {
    let suggestions: &[(&str, &str)] = match provider {
        ProviderKind::OpenRouter => &[
            ("openrouter/free", "Free auto-routed models"),
            ("anthropic/claude-sonnet-4-6", "Strong coding + vision"),
            ("qwen/qwen-2.5-coder-32b-instruct", "Fast coding model"),
            ("Custom model ID...", "Enter any OpenRouter model slug"),
        ],
        ProviderKind::Groq => &[
            ("llama-3.3-70b-versatile", "Strong general & coding"),
            ("llama-3.1-8b-instant", "Ultra-fast scout model"),
            ("meta-llama/llama-4-scout-17b-16e-instruct", "Fast Llama 4"),
            ("Custom model ID...", "Enter any Groq model ID"),
        ],
        ProviderKind::Anthropic => &[
            ("claude-sonnet-4-6", "Recommended coder model"),
            ("claude-opus-4-8", "Highest capability / escalate"),
            ("claude-haiku-4-5", "Fast low-cost model"),
            ("Custom model ID...", "Enter any Anthropic model ID"),
        ],
        ProviderKind::OpenAiCompat => &[
            ("gpt-5-mini", "Fast, low-cost coding & triage"),
            ("gpt-5", "Primary flagship model"),
            ("gpt-4o-mini", "Lightweight fallback"),
            ("Custom model ID...", "Enter any model ID"),
        ],
        ProviderKind::Gemini => &[
            ("gemini-2.5-flash", "Fast multimodal + coding"),
            ("gemini-2.5-pro", "High capability reasoning"),
            ("Custom model ID...", "Enter any Gemini model ID"),
        ],
        ProviderKind::Ollama => &[
            ("qwen2.5-coder:3b", "Fast local scout"),
            ("qwen2.5-coder:7b", "Balanced local coder"),
            ("deepseek-coder-v2:lite", "Alternative local coder"),
            ("Custom model ID...", "Enter any installed Ollama tag"),
        ],
        ProviderKind::Custom(_) => {
            return ui.prompt_input("Model ID", current);
        }
    };

    let idx = ui.prompt_select("Select Model", suggestions, 0)?;
    if idx + 1 == suggestions.len() {
        ui.prompt_input("Model ID", current)
    } else {
        Ok(suggestions[idx].0.to_string())
    }
}

pub fn collect_required_api_keys(config: &AthenaConfig) -> Vec<String> {
    let mut keys = BTreeSet::new();
    let verify_active = config
        .verifiers
        .use_verify_llm_triage
        .then_some(config.models.verify.as_ref())
        .flatten();
    for m in [
        Some(&config.models.coder),
        config.models.scout.as_ref(),
        verify_active,
        config.models.escalate.as_ref(),
        config.models.vision.as_ref(),
        config.models.btw.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(k) = m
            .api_key_env
            .as_deref()
            .or_else(|| m.provider.default_api_key_env())
        {
            keys.insert(k.to_string());
        }
        if let Some(fb) = m.fallback_config()
            && let Some(k) = fb
                .api_key_env
                .as_deref()
                .or_else(|| fb.provider.default_api_key_env())
        {
            keys.insert(k.to_string());
        }
    }
    keys.into_iter().collect()
}

fn cmd_exists(bin: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {bin} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}
