mod chat;
mod clipboard;
mod env_secrets;
mod ext_cmd;
mod hitl;
mod markdown;
mod readline;
mod renderer;
mod resume;
mod stdin_broker;
mod tui;
mod ui;
mod wizard;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use athena_core::{
    AutoVerifierHook, ChannelEventSink, ExecutionBackend, GitWorktreeBackend, LocalBackend,
    SessionStore, WorkflowEngine,
};
use athena_tools::ToolRegistry;
use athena_types::{
    AthenaConfig, Attachment, BackendKind, ConfigOverrides, RunStatus, SecretResolver, UserInput,
};
use clap::{Parser, Subcommand};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::env_secrets::DotEnvSecretResolver;
use crate::renderer::{EventRenderer, RenderMode};
use crate::ui::{AltScreenGuard, Ui};
use crate::wizard::{print_config_dashboard, run_setup_wizard, run_setup_wizard_in_place};

#[derive(Debug, Parser)]
#[command(
    name = "athena",
    version,
    about = "Lightweight, fast, modular BYOK AI coding harness"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Interactive step-by-step setup wizard (environment, models, APIs, guardrails)
    Setup {
        /// Write to user config (~/.config/athena/athena.toml) instead of ./athena.toml
        #[arg(long)]
        global: bool,
    },
    /// Show environment, model roles, and API key health dashboard
    Status,
    /// Scaffold a starter athena.toml in the current directory
    Init {
        /// Config preset: free | google | anthropic | openai | ollama | hybrid | openrouter | groq
        #[arg(long, default_value = "hybrid")]
        preset: String,
        /// Launch the interactive setup wizard instead of writing a preset file
        #[arg(short, long)]
        interactive: bool,
        /// Overwrite existing athena.toml
        #[arg(long)]
        force: bool,
    },
    /// Run a one-shot coding task
    Run {
        /// Task prompt
        task: String,
        /// Attach image, PDF, or text file
        #[arg(long = "attach")]
        attachments: Vec<PathBuf>,
        /// Run in an isolated git worktree
        #[arg(long)]
        worktree: bool,
        /// Override max task cost in USD
        #[arg(long)]
        budget: Option<f64>,
        /// Override coder model (e.g. anthropic/claude-sonnet-4-6)
        #[arg(long)]
        model: Option<String>,
        /// Emit machine-readable NDJSON events to stdout
        #[arg(long)]
        json: bool,
        /// Show per-step latency timings and full tool summaries
        #[arg(short, long)]
        verbose: bool,
        /// Show model thinking/reasoning tokens inline in dim gray
        #[arg(long)]
        show_thinking: bool,
        /// Auto-allow Tier-1/Tier-2 safe actions (still blocks high-risk skills)
        #[arg(short, long)]
        yes: bool,
        /// Run a read-only planning pass and review plan.md before editing
        #[arg(long)]
        plan: bool,
    },
    /// Interactive multi-turn coding REPL
    Chat {
        /// Resume a previous session by ID
        #[arg(long)]
        resume: Option<String>,
        /// Run in an isolated git worktree
        #[arg(long)]
        worktree: bool,
        /// Override max task cost in USD
        #[arg(long)]
        budget: Option<f64>,
        /// Show per-step latency timings and full tool summaries
        #[arg(short, long)]
        verbose: bool,
        /// Show model thinking/reasoning tokens inline in dim gray
        #[arg(long)]
        show_thinking: bool,
        /// Auto-allow Tier-1/Tier-2 safe actions (still blocks high-risk skills)
        #[arg(short, long)]
        yes: bool,
        /// Start with plan mode enabled (toggle anytime with /plan)
        #[arg(long)]
        plan: bool,
        /// Use plain line-by-line REPL instead of the full-screen TUI cockpit
        #[arg(long)]
        plain: bool,
    },
    /// Launch the Athena desktop window detached (zero Tauri linkage in CLI)
    Ui {
        /// Optional session ID to resume in the desktop window
        #[arg(long)]
        session: Option<String>,
    },
    /// Show proposed diff for the latest or specified session
    Diff {
        /// Session ID
        #[arg(long)]
        session: Option<String>,
    },
    /// Roll back changes from the latest or specified session
    Undo {
        /// Session ID
        #[arg(long)]
        session: Option<String>,
    },
    /// Manage installed skills and project rules
    Skills {
        #[command(subcommand)]
        action: SkillsAction,
    },
    /// Manage modular extensions and Rust tool plugins
    Ext {
        #[command(subcommand)]
        action: ExtAction,
    },
    /// Show aggregated telemetry and model routing recommendations
    Stats,
    /// Check local Athena health, tools, sandbox, memory, and ACP subagents
    Doctor,
    /// Run Athena as a bidirectional ACP JSON-RPC 2.0 server over stdio
    Acp {
        /// Run deterministic mock ACP server for loopback testing
        #[arg(long)]
        mock: bool,
    },
    /// Run reproducible hybrid-model benchmarks
    Bench {
        /// Path to benchmark suite directory
        #[arg(long)]
        suite: PathBuf,
        /// Path to matrix TOML file
        #[arg(long)]
        matrix: PathBuf,
        /// Emit JSON benchmark report
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SkillsAction {
    /// List locally discovered skills and project rules
    List,
    /// Search trusted and community skill registries
    Search {
        /// Search query
        query: String,
        /// Max results to show
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Remove an installed skill by slug
    Remove {
        /// Skill ID (slug)
        id: String,
    },
}

#[derive(Debug, Subcommand)]
enum ExtAction {
    /// Install an extension from github:owner/repo, athena:// deep link, ./local, or catalog name
    Install {
        /// Extension source
        source: String,
        /// Target scope: project | global
        #[arg(long, default_value = "project")]
        scope: String,
        /// Symlink local extension directory instead of copying (for dev)
        #[arg(long)]
        link: bool,
        /// Auto-approve safe (low/medium risk) extensions
        #[arg(short, long)]
        yes: bool,
    },
    /// List installed extensions
    List,
    /// Remove an installed extension by ID
    Remove {
        /// Extension ID (slug)
        id: String,
    },
    /// Update an installed extension by ID
    Update {
        /// Extension ID (slug)
        id: String,
        /// Auto-approve safe (low/medium risk) updates
        #[arg(short, long)]
        yes: bool,
    },
    /// Scaffold a new modular extension with a Rust tool template
    Create {
        /// Extension name
        name: String,
        /// Optional target directory (defaults to ./<slug>)
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

/// Keep `main` synchronous so `--help`, `--version`, `init`, `setup`, and `status`
/// never spin up Tokio (<25ms cold startup).
fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        None => cmd_home(),
        Some(Commands::Setup { global }) => cmd_setup(global),
        Some(Commands::Status) => cmd_status(),
        Some(Commands::Init {
            preset,
            interactive,
            force,
        }) => {
            if interactive {
                cmd_setup(false)
            } else {
                cmd_init(&preset, force)
            }
        }
        Some(Commands::Run {
            task,
            attachments,
            worktree,
            budget,
            model,
            json,
            verbose,
            show_thinking,
            yes,
            plan,
        }) => run_async(cmd_run(
            task,
            attachments,
            worktree,
            budget,
            model,
            json,
            verbose,
            show_thinking,
            yes,
            plan,
        )),
        Some(Commands::Chat {
            resume,
            worktree,
            budget,
            verbose,
            show_thinking,
            yes,
            plan,
            plain,
        }) => run_async(cmd_chat(
            resume,
            worktree,
            budget,
            verbose,
            show_thinking,
            yes,
            plan,
            plain,
        )),
        Some(Commands::Ui { session }) => cmd_ui(session),
        Some(Commands::Diff { session }) => run_async(cmd_diff(session)),
        Some(Commands::Undo { session }) => run_async(cmd_undo(session)),
        Some(Commands::Skills { action }) => match action {
            SkillsAction::List => cmd_skills_list(),
            SkillsAction::Search { query, limit } => run_async(cmd_skills_search(query, limit)),
            SkillsAction::Remove { id } => cmd_skills_remove(&id),
        },
        Some(Commands::Ext { action }) => match action {
            ExtAction::Install {
                source,
                scope,
                link,
                yes,
            } => {
                let config = load_config(false, None, None);
                match config {
                    Ok(cfg) => {
                        run_async(ext_cmd::cmd_ext_install(&source, &scope, link, yes, &cfg))
                    }
                    Err(e) => Err(e),
                }
            }
            ExtAction::List => ext_cmd::cmd_ext_list(),
            ExtAction::Remove { id } => ext_cmd::cmd_ext_remove(&id),
            ExtAction::Update { id, yes } => {
                let config = load_config(false, None, None);
                match config {
                    Ok(cfg) => run_async(ext_cmd::cmd_ext_update(&id, yes, &cfg)),
                    Err(e) => Err(e),
                }
            }
            ExtAction::Create { name, dir } => ext_cmd::cmd_ext_create(&name, dir),
        },
        Some(Commands::Stats) => cmd_stats(),
        Some(Commands::Doctor) => cmd_doctor(),
        Some(Commands::Acp { mock }) => run_async(cmd_acp(mock)),
        Some(Commands::Bench {
            suite,
            matrix,
            json,
        }) => run_async(cmd_bench(suite, matrix, json)),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("athena: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_async<F>(fut: F) -> Result<ExitCode, String>
where
    F: std::future::Future<Output = Result<ExitCode, String>>,
{
    let rt = tokio::runtime::Runtime::new().map_err(|e| format!("failed to start runtime: {e}"))?;
    rt.block_on(fut)
}

/// Interactive cockpit launcher shown when running `athena` with no subcommand.
fn cmd_home() -> Result<ExitCode, String> {
    if !std::io::stdin().is_terminal() {
        return cmd_status();
    }

    let ui = Ui::detect();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let has_config = cwd.join("athena.toml").exists()
        || AthenaConfig::default_user_config_path().is_some_and(|p| p.exists());

    let screen = AltScreenGuard::enter_if_tty(&ui);
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    if !has_config {
        println!();
        ui.print_warn("No athena.toml found in this workspace yet.");
        if ui.prompt_confirm("Launch the step-by-step setup wizard now?", true)? {
            drop(screen);
            return cmd_setup(false);
        }
    }

    loop {
        let config = load_config(false, None, None)?;
        let secrets = DotEnvSecretResolver::load(&cwd);
        let session_count = cwd
            .join(".athena")
            .join("sessions.db")
            .exists()
            .then(|| {
                SessionStore::open_in_workspace(&cwd)
                    .ok()
                    .and_then(|s| s.list_sessions(200).ok())
                    .map(|l| l.len())
            })
            .flatten();

        ui.clear_screen();
        ui.print_banner(env!("CARGO_PKG_VERSION"));
        print_config_dashboard(&ui, &cwd, &config, &secrets, session_count);
        println!();

        let choice = ui.prompt_select(
            "Actions",
            &[
                ("Start interactive chat", "Multi-turn REPL with memory"),
                ("Run a one-shot task", "Execute a single prompt"),
                (
                    "Setup / Configure",
                    "Environment, models, APIs & guardrails wizard",
                ),
                ("View latest diff", "Inspect proposed changes"),
                ("Undo latest session", "Roll back last snapshot"),
                ("Exit", "Quit Athena"),
            ],
            0,
        )?;

        match choice {
            0 => {
                drop(screen);
                return run_async(cmd_chat(
                    None, false, None, false, false, false, false, false,
                ));
            }
            1 => {
                let task = ui.prompt_input("Task prompt", None)?;
                if task.trim().is_empty() {
                    ui.print_warn("Task cannot be empty.");
                    continue;
                }
                drop(screen);
                return run_async(cmd_run(
                    task,
                    Vec::new(),
                    false,
                    None,
                    None,
                    false,
                    false,
                    false,
                    false,
                    false,
                ));
            }
            2 => {
                let res = run_setup_wizard_in_place(&ui, &cwd, false, Some(config))?;
                if res.launch_chat {
                    drop(screen);
                    return run_async(cmd_chat(
                        None, false, None, false, false, false, false, false,
                    ));
                }
            }
            3 => {
                ui.clear_screen();
                ui.print_banner(env!("CARGO_PKG_VERSION"));
                let _ = run_async(cmd_diff(None))?;
                let _ = ui.prompt_input("Press Enter to return to menu", None);
            }
            4 => {
                if ui.prompt_confirm("Roll back latest session snapshot?", false)? {
                    let _ = run_async(cmd_undo(None))?;
                    let _ = ui.prompt_input("Press Enter to return to menu", None);
                }
            }
            _ => return Ok(ExitCode::SUCCESS),
        }
    }
}

fn cmd_setup(global: bool) -> Result<ExitCode, String> {
    let ui = Ui::detect();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let existing = load_config(false, None, None).ok();
    let res = run_setup_wizard(&ui, &cwd, global, existing)?;
    if res.launch_chat {
        return run_async(cmd_chat(
            None, false, None, false, false, false, false, false,
        ));
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_status() -> Result<ExitCode, String> {
    let ui = Ui::detect();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let config = load_config(false, None, None)?;
    let secrets = DotEnvSecretResolver::load(&cwd);
    let session_count = cwd
        .join(".athena")
        .join("sessions.db")
        .exists()
        .then(|| {
            SessionStore::open_in_workspace(&cwd)
                .ok()
                .and_then(|s| s.list_sessions(200).ok())
                .map(|l| l.len())
        })
        .flatten();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    print_config_dashboard(&ui, &cwd, &config, &secrets, session_count);
    Ok(ExitCode::SUCCESS)
}

fn cmd_init(preset: &str, force: bool) -> Result<ExitCode, String> {
    let path = PathBuf::from("athena.toml");
    if path.exists() && !force {
        return Err("athena.toml already exists (pass --force to overwrite)".to_string());
    }
    let content = AthenaConfig::default_template(preset);
    std::fs::write(&path, content).map_err(|e| format!("failed to write athena.toml: {e}"))?;
    println!("Created athena.toml (preset: {preset})");
    Ok(ExitCode::SUCCESS)
}

fn load_config(
    worktree: bool,
    budget: Option<f64>,
    model: Option<String>,
) -> Result<AthenaConfig, String> {
    let mut overrides = ConfigOverrides {
        backend: if worktree {
            Some(BackendKind::GitWorktree)
        } else {
            None
        },
        max_task_cost_usd: budget,
        ..Default::default()
    };
    if let Some(spec) = model {
        if let Some((provider, model_name)) = chat::parse_model_spec(&spec) {
            overrides.coder_provider = Some(provider);
            overrides.coder_model = Some(model_name);
        } else {
            overrides.coder_model = Some(spec);
        }
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let user_cfg = AthenaConfig::default_user_config_path();
    AthenaConfig::load(&cwd, user_cfg.as_deref(), &overrides).map_err(|e| e.to_string())
}

fn build_backend(
    cwd: &Path,
    backend_kind: BackendKind,
    session_hint: &str,
) -> Result<Arc<dyn ExecutionBackend>, String> {
    match backend_kind {
        BackendKind::Local => LocalBackend::new(cwd)
            .map(|b| Arc::new(b) as Arc<dyn ExecutionBackend>)
            .map_err(|e| e.to_string()),
        BackendKind::GitWorktree => GitWorktreeBackend::create(cwd, session_hint)
            .map(|b| Arc::new(b) as Arc<dyn ExecutionBackend>)
            .map_err(|e| e.to_string()),
    }
}

fn load_attachments(paths: Vec<PathBuf>) -> Result<Vec<Attachment>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => {
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("failed to read attachment {}: {e}", path.display()))?;
                let mime_type = match ext.as_str() {
                    "png" => "image/png",
                    "jpg" | "jpeg" => "image/jpeg",
                    "webp" => "image/webp",
                    "gif" => "image/gif",
                    _ => "application/octet-stream",
                }
                .to_string();
                out.push(Attachment::Image {
                    path,
                    mime_type,
                    bytes,
                });
            }
            "pdf" => out.push(Attachment::Pdf { path }),
            _ => out.push(Attachment::TextFile { path }),
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn cmd_run(
    task: String,
    attachments: Vec<PathBuf>,
    worktree: bool,
    budget: Option<f64>,
    model: Option<String>,
    json: bool,
    verbose: bool,
    show_thinking: bool,
    yes: bool,
    plan: bool,
) -> Result<ExitCode, String> {
    let config = load_config(worktree, budget, model)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let store = SessionStore::open_in_workspace(&cwd).map_err(|e| e.to_string())?;
    let session_hint = format!(
        "run-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let backend = build_backend(&cwd, config.workspace.backend, &session_hint)?;

    let loaded_attachments = load_attachments(attachments)?;
    let input = UserInput {
        text: task,
        attachments: loaded_attachments,
        references: Vec::new(),
    };

    let secrets = DotEnvSecretResolver::load(&cwd);
    let mut tools_reg = ToolRegistry::with_defaults();
    let interaction: Arc<dyn athena_core::InteractionHandler> = if yes {
        Arc::new(athena_core::AutoPolicyHandler::allow_all_safe())
    } else if json || !std::io::stdin().is_terminal() {
        Arc::new(athena_core::AutoPolicyHandler::strict_non_tty(
            config.hitl.auto_allow_tier1(config.workspace.backend),
        ))
    } else {
        Arc::new(hitl::CliInteractionHandler::default())
    };
    if !config.subagents.is_empty() {
        tools_reg.register(Arc::new(athena_acp::AcpDelegateTool::new(
            config.subagents.clone(),
            Arc::clone(&interaction),
        )));
    }
    let tools = Arc::new(tools_reg);
    let verifier = Arc::new(AutoVerifierHook::new(
        config.verifiers.clone(),
        config.context.max_tool_output_chars,
    ));
    let engine = WorkflowEngine::from_config(config.clone(), &secrets, tools, verifier)
        .map_err(|e| e.to_string())?
        .with_interaction(interaction)
        .with_plan_mode(plan);

    let (tx, rx) = mpsc::channel(128);
    let (flush_tx, flush_rx) = mpsc::channel(8);
    let sink = Arc::new(ChannelEventSink::new_with_flush(tx, flush_tx));
    let renderer = EventRenderer::new(RenderMode::detect(json), &config.workspace.baseline_model)
        .with_verbose(verbose)
        .with_show_thinking(show_thinking || config.cli.show_thinking);
    let render_task = tokio::spawn(renderer.run_with_flush(rx, flush_rx));

    let cancel = CancellationToken::new();
    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_sig.cancel();
        }
    });

    let result = engine
        .run(backend, input, None, sink, Some(&store), cancel)
        .await
        .map_err(|e| e.format_clean())?;
    let _ = render_task.await;

    if result.status == RunStatus::Succeeded {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

#[allow(clippy::too_many_arguments)]
async fn cmd_chat(
    resume: Option<String>,
    worktree: bool,
    budget: Option<f64>,
    verbose: bool,
    show_thinking: bool,
    yes: bool,
    plan: bool,
    plain: bool,
) -> Result<ExitCode, String> {
    let config = load_config(worktree, budget, None)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let store = SessionStore::open_in_workspace(&cwd).map_err(|e| e.to_string())?;
    let backend = build_backend(&cwd, config.workspace.backend, "chat")?;
    if !plain && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        tui::run_tui_chat(
            config,
            backend,
            &store,
            resume,
            verbose,
            show_thinking,
            yes,
            plan,
        )
        .await?;
    } else {
        chat::run_chat(
            config,
            backend,
            &store,
            resume,
            verbose,
            show_thinking,
            yes,
            plan,
        )
        .await?;
    }
    Ok(ExitCode::SUCCESS)
}

async fn cmd_diff(session: Option<String>) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let db_path = cwd.join(".athena").join("sessions.db");
    if !db_path.exists() {
        let backend = LocalBackend::new(&cwd).map_err(|e| e.to_string())?;
        let git_diff = backend.export_diff().await.map_err(|e| e.to_string())?;
        if git_diff.trim().is_empty() {
            println!("No sessions or diffs recorded yet.");
        } else {
            print!("{git_diff}");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let store = SessionStore::open(&db_path).map_err(|e| e.to_string())?;
    let target = match session {
        Some(id) => store.get_session(&id).map_err(|e| e.to_string())?,
        None => store.get_latest_session().map_err(|e| e.to_string())?,
    };
    let Some(summary) = target else {
        println!("No matching session found.");
        return Ok(ExitCode::SUCCESS);
    };

    let diffs = store
        .get_session_diffs(&summary.id)
        .map_err(|e| e.to_string())?;
    if diffs.is_empty() {
        println!("No diffs recorded for session `{}`.", summary.id);
    } else {
        for d in diffs {
            println!(
                "=== {} (+{} / -{}) ===\n{}",
                d.path, d.added, d.removed, d.unified_diff
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn cmd_undo(session: Option<String>) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let store = SessionStore::open_in_workspace(&cwd).map_err(|e| e.to_string())?;
    let target = match session {
        Some(id) => store.get_session(&id).map_err(|e| e.to_string())?,
        None => store.get_latest_session().map_err(|e| e.to_string())?,
    };
    let Some(summary) = target else {
        return Err("no matching session found to undo".to_string());
    };
    let Some(snapshot_id) = summary.snapshot_id else {
        return Err(format!(
            "session `{}` has no snapshot to roll back",
            summary.id
        ));
    };
    let backend = LocalBackend::new(&cwd).map_err(|e| e.to_string())?;
    backend
        .rollback(&snapshot_id)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "Rolled back session `{}` to snapshot `{snapshot_id}`.",
        summary.id
    );
    Ok(ExitCode::SUCCESS)
}

fn cmd_skills_list() -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let config = load_config(false, None, None)?;
    let mgr = athena_skills::SkillManager::discover(&cwd, &config.skills);
    if mgr.skills.is_empty() {
        println!("No skills or project rules discovered.");
        return Ok(ExitCode::SUCCESS);
    }
    println!("{:<24} {:<20} {:<16} SOURCE", "ID", "FORMAT", "SCOPE");
    for s in &mgr.skills {
        let scope = match &s.scope {
            athena_types::SkillScope::Always => "always".to_string(),
            athena_types::SkillScope::OnDemand => "on-demand".to_string(),
            athena_types::SkillScope::NearestDir(d) => format!("dir:{}", d.display()),
            athena_types::SkillScope::Glob(globs) => format!("glob:{}", globs.join(",")),
        };
        let source = match (&s.source_repo, &s.commit_sha) {
            (Some(repo), Some(sha)) => {
                let short = if sha.len() > 8 { &sha[..8] } else { sha };
                format!("{repo}@{short}")
            }
            _ => s.body_path.display().to_string(),
        };
        println!(
            "{:<24} {:<20} {:<16} {source}",
            s.id,
            s.format.as_str(),
            scope
        );
    }
    Ok(ExitCode::SUCCESS)
}

async fn cmd_skills_search(query: String, limit: usize) -> Result<ExitCode, String> {
    use athena_skills::SkillRegistry;
    let config = load_config(false, None, None)?;
    let registry = athena_skills::DefaultSkillRegistry::new();
    let results = registry
        .search(&query, limit, &config.skills)
        .await
        .map_err(|e| e.to_string())?;
    if results.is_empty() {
        println!("No skills found for `{query}`.");
        return Ok(ExitCode::SUCCESS);
    }
    for c in results {
        let badge = if c.trusted {
            "[trusted]"
        } else {
            "[community]"
        };
        println!("{} {} — {}", badge, c.id, c.description);
        println!("    repo: {}  path: {}", c.repo, c.skill_path);
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_skills_remove(id: &str) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut roots = vec![cwd.join(".athena").join("skills")];
    roots.extend(athena_skills::default_user_skill_roots());
    match athena_skills::remove_installed_skill(id, &roots).map_err(|e| e.to_string())? {
        Some(path) => {
            println!("Removed skill `{id}` ({})", path.display());
            Ok(ExitCode::SUCCESS)
        }
        None => Err(format!("installed skill `{id}` not found")),
    }
}

async fn cmd_bench(suite: PathBuf, matrix: PathBuf, json: bool) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let secrets = DotEnvSecretResolver::load(&cwd);
    let report = athena_bench::run_suite(&suite, &matrix, &secrets)
        .await
        .map_err(|e| e.to_string())?;
    if json {
        let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        print!("{}", report.to_markdown());
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_stats() -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let db_path = cwd.join(".athena").join("sessions.db");
    if !db_path.exists() {
        println!("No telemetry recorded yet (missing .athena/sessions.db).");
        return Ok(ExitCode::SUCCESS);
    }
    let store = SessionStore::open(&db_path).map_err(|e| e.to_string())?;
    let stats = store.aggregate_routing_stats().map_err(|e| e.to_string())?;
    if stats.is_empty() {
        println!("No telemetry rows recorded yet.");
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "{:<8} {:<30} {:>5} {:>7} {:>9} {:>9} {:>7}",
        "LANG", "MODEL", "RUNS", "PASS%", "AVG$", "AVG_MS", "CACHE%"
    );
    for row in stats {
        println!(
            "{:<8} {:<30} {:>5} {:>6.0}% ${:>8.4} {:>8}ms {:>6.0}%",
            row.language,
            row.model,
            row.runs,
            row.pass_rate * 100.0,
            row.avg_cost_usd,
            row.avg_duration_ms,
            row.cache_hit_pct
        );
    }
    let recs = store.recommend_routing().map_err(|e| e.to_string())?;
    if !recs.is_empty() {
        println!("\nRouting recommendations:");
        for r in recs {
            println!("  - {r}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_doctor() -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let config = load_config(false, None, None)?;
    let secrets = DotEnvSecretResolver::load(&cwd);

    println!("Athena Doctor v{}", env!("CARGO_PKG_VERSION"));
    println!("Workspace: {}", cwd.display());
    println!(
        "Config: {}",
        if cwd.join("athena.toml").exists() {
            "project ./athena.toml"
        } else {
            "defaults / user config"
        }
    );

    let key_status = |cfg: &athena_types::ModelConfig| -> &'static str {
        match cfg.provider {
            athena_types::ProviderKind::Ollama => "local (no key required)",
            _ => match cfg.api_key_env.as_deref() {
                Some(var) if secrets.resolve(var).is_some() => "key present",
                Some(_) => "key MISSING",
                None => "no api_key_env",
            },
        }
    };
    println!(
        "Coder model: {} ({}) [{}]",
        config.models.coder.model,
        config.models.coder.provider.as_str(),
        key_status(&config.models.coder)
    );

    let bin_check = |bin: &str| -> &'static str {
        if std::process::Command::new("which")
            .arg(bin)
            .output()
            .ok()
            .is_some_and(|o| o.status.success())
        {
            "found"
        } else {
            "missing"
        }
    };
    println!(
        "Tools: git={} bwrap={} docker={} podman={} python3={} node={}",
        bin_check("git"),
        bin_check("bwrap"),
        bin_check("docker"),
        bin_check("podman"),
        bin_check("python3"),
        bin_check("node"),
    );

    let proj_lessons = athena_core::LessonStore::load_project(&cwd).lessons.len();
    let global_lessons = athena_core::LessonStore::load_global().lessons.len();
    println!("Memory: {proj_lessons} project lesson(s), {global_lessons} global lesson(s)");

    let ext_mgr = athena_ext::ExtensionManager::discover(&cwd);
    println!("Extensions: {} discovered", ext_mgr.extensions.len());
    println!("ACP subagents: {} configured", config.subagents.len());
    Ok(ExitCode::SUCCESS)
}

async fn cmd_acp(mock: bool) -> Result<ExitCode, String> {
    if mock {
        athena_acp::AcpServer::serve_stdio(Arc::new(athena_acp::MockEchoAcpBackend::default()))
            .await
            .map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    }

    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let config = load_config(false, None, None)?;
    let secrets = DotEnvSecretResolver::load(&cwd);
    let tools = Arc::new(ToolRegistry::with_defaults());
    let verifier = Arc::new(AutoVerifierHook::new(
        config.verifiers.clone(),
        config.context.max_tool_output_chars,
    ));
    let engine = Arc::new(
        WorkflowEngine::from_config(config.clone(), &secrets, tools, verifier)
            .map_err(|e| e.to_string())?,
    );
    let backend = build_backend(&cwd, config.workspace.backend, "acp")?;
    let store = SessionStore::open_in_workspace(&cwd).ok().map(Arc::new);
    athena_acp::AcpServer::serve_stdio(Arc::new(athena_acp::EngineAcpBackend::new(
        engine, backend, store,
    )))
    .await
    .map_err(|e| e.to_string())?;
    Ok(ExitCode::SUCCESS)
}

fn locate_window_binary(
    exe_dir: Option<&Path>,
    cwd: &Path,
    path_env: Option<&str>,
) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        "athena-window.exe"
    } else {
        "athena-window"
    };

    if let Some(dir) = exe_dir {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }

    for rel in [
        "apps/agent-window/src-tauri/target/release",
        "apps/agent-window/src-tauri/target/debug",
    ] {
        let candidate = cwd.join(rel).join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn cmd_ui(session: Option<String>) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let path_env = std::env::var("PATH").ok();

    let Some(bin) = locate_window_binary(exe_dir.as_deref(), &cwd, path_env.as_deref()) else {
        return Err(
            "athena-window binary not found. Build it with:\n  npm --prefix apps/agent-window run build && cargo build --release --manifest-path apps/agent-window/src-tauri/Cargo.toml"
                .to_string(),
        );
    };

    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("--workspace")
        .arg(&cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(sid) = session {
        cmd.arg("--session").arg(sid);
    }

    cmd.spawn()
        .map_err(|e| format!("failed to launch `{}`: {e}", bin.display()))?;
    println!("Launched Athena Window ({})", bin.display());
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_window_binary_prefers_sibling_then_dev_then_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin_name = if cfg!(windows) {
            "athena-window.exe"
        } else {
            "athena-window"
        };
        let exe_dir = dir.path().join("bin");
        let dev_dir = dir
            .path()
            .join("apps/agent-window/src-tauri/target/release");
        let path_dir = dir.path().join("pathbin");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        let path_bin = path_dir.join(bin_name);
        std::fs::write(&path_bin, b"").unwrap();
        let path_env = path_dir.display().to_string();

        // Only PATH present -> selects PATH.
        assert_eq!(
            locate_window_binary(Some(&exe_dir), dir.path(), Some(&path_env)),
            Some(path_bin.clone())
        );

        // Dev checkout overrides PATH.
        let dev_bin = dev_dir.join(bin_name);
        std::fs::write(&dev_bin, b"").unwrap();
        assert_eq!(
            locate_window_binary(Some(&exe_dir), dir.path(), Some(&path_env)),
            Some(dev_bin.clone())
        );

        // Sibling overrides dev checkout & PATH.
        let sib_bin = exe_dir.join(bin_name);
        std::fs::write(&sib_bin, b"").unwrap();
        assert_eq!(
            locate_window_binary(Some(&exe_dir), dir.path(), Some(&path_env)),
            Some(sib_bin)
        );
    }
}
