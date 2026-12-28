use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::sync::{Arc, Mutex};

use athena_core::{
    AutoPolicyHandler, AutoVerifierHook, ChannelEventSink, CheckpointMetadata, ExecutionBackend,
    InteractionHandler, SessionStore, TurnControl, WorkflowEngine, compact_session_history,
};
use athena_tools::{FileHashMap, ToolRegistry};
use athena_types::{
    AthenaConfig, Message, ModelConfig, ModelRole, ProviderKind, SecretResolver, SessionUsage,
    UserInput,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::env_secrets::DotEnvSecretResolver;
use crate::hitl::CliInteractionHandler;
use crate::readline::{ChatEditor, PromptOutcome};
use crate::renderer::{EventRenderer, RenderMode, format_tokens, short_model_name};
use crate::resume::{
    ResumeItem, extract_replay_turns, format_resumed_history_preview, parse_resume_args,
    pick_session_interactive,
};
use crate::stdin_broker::StdinBroker;
use crate::ui::Ui;
use crate::wizard::{print_config_dashboard, run_setup_wizard};

pub fn new_chat_session_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("chat-{millis}")
}

#[allow(clippy::too_many_arguments)]
pub async fn run_chat(
    mut config: AthenaConfig,
    backend: Arc<dyn ExecutionBackend>,
    store: &SessionStore,
    resume_id: Option<String>,
    verbose: bool,
    show_thinking: bool,
    yes: bool,
    mut plan_mode: bool,
) -> Result<(), String> {
    let mut active_session = resume_id.clone().unwrap_or_else(new_chat_session_id);
    let mut last_snapshot: Option<String> = None;
    let mut session_usage = SessionUsage::default();
    let mut conversation_history: Vec<Message> = Vec::new();
    let mut files_seen: FileHashMap = Arc::new(Mutex::new(HashMap::new()));
    let is_tty = io::stdin().is_terminal();
    let chat_editor = if is_tty { ChatEditor::new().ok() } else { None };

    if let Some(ref sid) = resume_id {
        if let Some(summary) = store.get_session(sid).map_err(|e| e.to_string())? {
            last_snapshot = summary.snapshot_id;
            session_usage = summary.usage;
            let raw_with_nodes = store
                .get_session_messages_with_nodes(sid)
                .unwrap_or_default();
            let (hist, user_prompts) = split_active_history(&raw_with_nodes);
            conversation_history = hist;
            if let Some(ref editor) = chat_editor {
                editor.push_history_entries(&user_prompts);
            }
            let est_tokens = athena_core::estimate_messages_tokens(&conversation_history);
            let turns = extract_replay_turns(&raw_with_nodes);
            let ansi = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
            print!(
                "{}",
                format_resumed_history_preview(
                    sid,
                    &turns,
                    conversation_history.len(),
                    est_tokens,
                    Some(6),
                    ansi
                )
            );
        } else {
            return Err(format!("session `{sid}` not found"));
        }
    }

    let ui = Ui::detect();
    ui.clear_screen();
    ui.print_banner(env!("CARGO_PKG_VERSION"));
    let secrets = DotEnvSecretResolver::load(backend.root());
    ui.print_kv_panel(
        "Interactive Session",
        &[
            ("Session", active_session.clone()),
            ("Workspace", backend.root().display().to_string()),
            (
                "Coder",
                format!(
                    "{}/{}",
                    config.models.coder.provider.as_str(),
                    config.models.coder.model
                ),
            ),
            (
                "Plan Mode",
                if plan_mode {
                    "ON (toggle with /plan)".to_string()
                } else {
                    "OFF (toggle with /plan)".to_string()
                },
            ),
            (
                "Commands",
                "/steer  /steer!  /btw  /plan  /compact  /reload  /diff\n/undo  /cost  /model  /resume  /clear  /help  /exit"
                    .to_string(),
            ),
        ],
    );
    let required_missing: Vec<String> = crate::wizard::collect_required_api_keys(&config)
        .into_iter()
        .filter(|k| secrets.resolve(k).is_none())
        .collect();
    if !required_missing.is_empty() {
        ui.print_warn(&format!(
            "Missing API key(s): {} — type /setup to configure.",
            required_missing.join(", ")
        ));
    }

    let mut pending_prompt: Option<String> = None;
    let mut idle_ctrl_c_count = 0u8;
    let lsp_manager =
        athena_lsp::LspManagerHandle::new(backend.root().to_path_buf(), config.lsp.clone());

    loop {
        let input = if let Some(queued) = pending_prompt.take() {
            idle_ctrl_c_count = 0;
            queued
        } else {
            let prompt_prefix = if plan_mode {
                "athena[plan]> "
            } else {
                "athena> "
            };
            if let Some(ref editor) = chat_editor {
                if let Ok(list) = store.list_sessions(25) {
                    editor.set_session_ids(list.into_iter().map(|s| s.id).collect());
                }
                println!();
                match editor.readline(prompt_prefix).await? {
                    PromptOutcome::Line(line) => {
                        idle_ctrl_c_count = 0;
                        let trimmed = line.trim().to_string();
                        if trimmed.is_empty() {
                            continue;
                        }
                        trimmed
                    }
                    PromptOutcome::Interrupted => {
                        idle_ctrl_c_count = idle_ctrl_c_count.saturating_add(1);
                        if idle_ctrl_c_count >= 2 {
                            println!("Goodbye.");
                            break;
                        }
                        println!("  (press Ctrl+C again or Ctrl+D to exit)");
                        continue;
                    }
                    PromptOutcome::Eof => {
                        println!("Goodbye.");
                        break;
                    }
                }
            } else {
                print!("\n{prompt_prefix}");
                use std::io::Write;
                let _ = io::stdout().flush();
                let mut buf = String::new();
                let n = io::stdin().read_line(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                let trimmed = buf.trim().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                trimmed
            }
        };
        let input = input.as_str();

        if input.starts_with('/') {
            let mut parts = input.split_whitespace();
            let cmd = parts.next().unwrap_or("");
            match cmd {
                "/exit" | "/quit" => break,
                "/setup" => {
                    match run_setup_wizard(&ui, backend.root(), false, Some(config.clone())) {
                        Ok(res) => {
                            config = res.config;
                            ui.print_ok("Reloaded active chat configuration.");
                        }
                        Err(e) => ui.print_err(&format!("Setup cancelled: {e}")),
                    }
                }
                "/config" => {
                    let secrets = DotEnvSecretResolver::load(backend.root());
                    let count = store.list_sessions(100).ok().map(|s| s.len());
                    print_config_dashboard(&ui, backend.root(), &config, &secrets, count);
                }
                "/clear" => {
                    active_session = new_chat_session_id();
                    conversation_history.clear();
                    files_seen = Arc::new(Mutex::new(HashMap::new()));
                    last_snapshot = None;
                    session_usage = SessionUsage::default();
                    ui.clear_screen();
                    ui.print_banner(env!("CARGO_PKG_VERSION"));
                    ui.print_ok(&format!("Started fresh session `{active_session}`."));
                }
                "/help" => {
                    ui.print_kv_panel(
                        "Slash Commands",
                        &[
                            (
                                "/steer <msg>",
                                "Queue mid-run guidance (alias: ! <msg>)".to_string(),
                            ),
                            (
                                "/steer! <msg>",
                                "Interrupt active step & redirect now (alias: !! <msg>)"
                                    .to_string(),
                            ),
                            (
                                "/btw <q>",
                                "Ask ephemeral side-question (zero context pollution)".to_string(),
                            ),
                            (
                                "/compact",
                                "Compact older chat turns into checkpoint.md".to_string(),
                            ),
                            (
                                "/plan",
                                "Toggle plan-review mode before file mutations".to_string(),
                            ),
                            (
                                "/clear",
                                "Start a fresh session and clear memory".to_string(),
                            ),
                            ("/diff", "Show diffs for active session".to_string()),
                            ("/undo", "Roll back latest snapshot".to_string()),
                            ("/cost", "Show cumulative cost & cache hit %".to_string()),
                            (
                                "/model",
                                "Inspect or switch role model ([role] [prov/model])".to_string(),
                            ),
                            (
                                "/reload",
                                "Hot-reload athena.toml without losing session memory".to_string(),
                            ),
                            (
                                "/resume",
                                "List recent sessions or switch ([id])".to_string(),
                            ),
                            (
                                "/setup",
                                "Open step-by-step setup wizard and reload".to_string(),
                            ),
                            (
                                "/config",
                                "Show active environment, models & API keys".to_string(),
                            ),
                            ("/exit", "Quit chat".to_string()),
                        ],
                    );
                }
                "/btw" => {
                    let question = input.strip_prefix("/btw").unwrap_or("").trim();
                    if question.is_empty() {
                        println!("Usage: /btw <question>");
                        continue;
                    }
                    let secrets = DotEnvSecretResolver::load(backend.root());
                    let tools = Arc::new(ToolRegistry::with_defaults());
                    let verifier = Arc::new(AutoVerifierHook::new(
                        config.verifiers.clone(),
                        config.context.max_tool_output_chars,
                    ));
                    let engine = match WorkflowEngine::from_config(
                        config.clone(),
                        &secrets,
                        tools,
                        verifier,
                    ) {
                        Ok(e) => e,
                        Err(e) => {
                            eprintln!("athena: {e}");
                            continue;
                        }
                    };
                    let (tx, rx) = mpsc::channel(32);
                    let sink = Arc::new(ChannelEventSink::new(tx));
                    let renderer = EventRenderer::new(
                        RenderMode::detect(false),
                        &config.workspace.baseline_model,
                    );
                    let render_task = tokio::spawn(renderer.run(rx));
                    match engine
                        .run_btw(
                            Arc::clone(&backend),
                            &active_session,
                            question,
                            &conversation_history,
                            sink,
                            CancellationToken::new(),
                        )
                        .await
                    {
                        Ok(res) => {
                            let base = engine.pricing.baseline_cost(
                                &config.workspace.baseline_model,
                                res.usage.total_input(),
                                res.usage.output,
                            );
                            session_usage.record(res.role, &res.usage, base);
                        }
                        Err(e) => eprintln!("athena btw: {}", e.format_clean()),
                    }
                    let _ = render_task.await;
                }
                "/reload" => match reload_chat_config(backend.root()) {
                    Ok(new_cfg) => {
                        config = new_cfg;
                        let fb = config
                            .models
                            .coder
                            .fallback_config()
                            .map(|f| format!("{}/{}", f.provider.as_str(), f.model))
                            .unwrap_or_else(|| "none".to_string());
                        ui.print_ok(&format!(
                            "Reloaded athena.toml — coder: {}/{} (fallback: {fb})",
                            config.models.coder.provider.as_str(),
                            config.models.coder.model
                        ));
                    }
                    Err(e) => ui.print_err(&format!("Reload failed: {e}")),
                },
                "/memory" => {
                    let sub = parts.next().unwrap_or("list");
                    let rest = input
                        .strip_prefix("/memory")
                        .unwrap_or("")
                        .trim()
                        .strip_prefix(sub)
                        .unwrap_or("")
                        .trim();
                    match sub {
                        "list" => {
                            let all = athena_core::LessonStore::load_all(backend.root());
                            if all.is_empty() {
                                println!("No learned lessons recorded yet.");
                            } else {
                                for l in all {
                                    let scope = match l.scope {
                                        athena_types::LessonScope::Project => "proj",
                                        athena_types::LessonScope::Global => "glob",
                                    };
                                    println!(
                                        "  {} [{scope}] ({:.0}% conf, {}x) — {}",
                                        l.id,
                                        l.confidence * 100.0,
                                        l.times_applied,
                                        l.rule
                                    );
                                }
                            }
                        }
                        "add" => {
                            if rest.is_empty() {
                                ui.print_warn("Usage: /memory add <rule>");
                            } else {
                                match athena_core::LessonStore::add_lesson(
                                    backend.root(),
                                    athena_types::LessonScope::Project,
                                    rest,
                                    Vec::new(),
                                    "user-added",
                                ) {
                                    Ok(entry) => ui.print_ok(&format!(
                                        "Added lesson `{}`: {}",
                                        entry.id, entry.rule
                                    )),
                                    Err(e) => ui.print_err(&format!("Error: {e}")),
                                }
                            }
                        }
                        "delete" => {
                            if rest.is_empty() {
                                ui.print_warn("Usage: /memory delete <id>");
                            } else {
                                match athena_core::LessonStore::delete_lesson(backend.root(), rest)
                                {
                                    Ok(true) => ui.print_ok(&format!("Deleted lesson `{rest}`.")),
                                    Ok(false) => ui.print_warn(&format!("Lesson `{rest}` not found.")),
                                    Err(e) => ui.print_err(&format!("Error: {e}")),
                                }
                            }
                        }
                        "clear" => match athena_core::LessonStore::clear_project(backend.root()) {
                            Ok(n) => ui.print_ok(&format!("Cleared {n} project lesson(s).")),
                            Err(e) => ui.print_err(&format!("Error: {e}")),
                        },
                        "promote" => {
                            if rest.is_empty() {
                                ui.print_warn("Usage: /memory promote <id>");
                            } else {
                                match athena_core::LessonStore::promote_to_global(
                                    backend.root(),
                                    rest,
                                ) {
                                    Ok(Some(entry)) => ui.print_ok(&format!(
                                        "Promoted `{}` to global memory.",
                                        entry.id
                                    )),
                                    Ok(None) => ui.print_warn(&format!(
                                        "Project lesson `{rest}` not found."
                                    )),
                                    Err(e) => ui.print_err(&format!("Error: {e}")),
                                }
                            }
                        }
                        other => ui.print_warn(&format!(
                            "Unknown /memory subcommand `{other}`. Use list | add | delete | clear | promote."
                        )),
                    }
                }
                "/remember" => {
                    let slug = parts.next().unwrap_or("");
                    let body = input
                        .strip_prefix("/remember")
                        .unwrap_or("")
                        .trim()
                        .strip_prefix(slug)
                        .unwrap_or("")
                        .trim();
                    if slug.is_empty() || body.is_empty() {
                        ui.print_warn("Usage: /remember <slug> <instructions>");
                    } else {
                        match athena_core::crystallize_learned_skill(backend.root(), slug, body) {
                            Ok(path) => ui
                                .print_ok(&format!("Saved procedural skill at {}", path.display())),
                            Err(e) => ui.print_err(&format!("Error: {e}")),
                        }
                    }
                }
                "/lsp" => match parts.next().unwrap_or("status") {
                    "status" => {
                        let statuses = lsp_manager.status_all().await;
                        if statuses.is_empty() {
                            println!(
                                "LSP: enabled={} inline={} timeout={}ms idle={}s — 0 servers spawned (lazy).",
                                config.lsp.enabled,
                                config.lsp.inline_diagnostics,
                                config.lsp.diagnostic_timeout_ms,
                                config.lsp.idle_shutdown_secs
                            );
                        } else {
                            for s in statuses {
                                let pid =
                                    s.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
                                println!(
                                    "  {}  [{}]  pid={pid}  files={}  idle={}s  ({})",
                                    s.language, s.status, s.open_files, s.idle_secs, s.command
                                );
                            }
                        }
                    }
                    "restart" => {
                        lsp_manager.restart_all().await;
                        ui.print_ok("Restarted LSP manager (will respawn lazily).");
                    }
                    "stop" => {
                        lsp_manager.shutdown_all().await;
                        ui.print_ok("Stopped all active LSP servers.");
                    }
                    other => ui.print_warn(&format!(
                        "Unknown /lsp subcommand `{other}`. Use status | restart | stop."
                    )),
                },
                "/sandbox" => {
                    let mgr = athena_sandbox::SandboxManager::new(backend.root());
                    match parts.next().unwrap_or("list") {
                        "list" => {
                            let list = mgr.list();
                            println!(
                                "Sandbox: provider={} network={} timeout={}s mem={}MB",
                                config.sandbox.provider.as_str(),
                                config.sandbox.default_network,
                                config.sandbox.timeout_secs,
                                config.sandbox.memory_mb
                            );
                            if list.is_empty() {
                                println!("No active worktree sandboxes.");
                            } else {
                                for sb in list {
                                    let lbl = sb.label.as_deref().unwrap_or("-");
                                    let sha = sb
                                        .base_commit
                                        .as_deref()
                                        .map(|s| &s[..s.len().min(8)])
                                        .unwrap_or("-");
                                    println!("  {}  {lbl}  @{sha}", sb.id);
                                }
                            }
                        }
                        "diff" | "inspect" => {
                            if let Some(id) = parts.next() {
                                match mgr.diff(id) {
                                    Ok(d) if d.trim().is_empty() => {
                                        println!("Sandbox `{id}` has no uncommitted changes.");
                                    }
                                    Ok(d) => print!("{d}"),
                                    Err(e) => ui.print_err(&format!("sandbox diff error: {e}")),
                                }
                            } else {
                                ui.print_warn("Usage: /sandbox diff <id>");
                            }
                        }
                        "discard" => {
                            if let Some(id) = parts.next() {
                                match mgr.discard(id) {
                                    Ok(()) => ui.print_ok(&format!("Discarded sandbox `{id}`.")),
                                    Err(e) => ui.print_err(&format!("sandbox discard error: {e}")),
                                }
                            } else {
                                ui.print_warn("Usage: /sandbox discard <id>");
                            }
                        }
                        "clean" => {
                            let n = mgr.clean_all();
                            ui.print_ok(&format!("Cleaned {n} active sandbox(es)."));
                        }
                        other => ui.print_warn(&format!(
                            "Unknown /sandbox subcommand `{other}`. Use list | diff <id> | discard <id> | clean."
                        )),
                    }
                }
                "/plan" => {
                    plan_mode = !plan_mode;
                    ui.print_ok(&format!(
                        "Plan mode is now {}.",
                        if plan_mode { "ON" } else { "OFF" }
                    ));
                }
                "/compact" => {
                    if conversation_history.is_empty() {
                        println!("No conversation history to compact yet.");
                    } else {
                        let goal = store
                            .get_session(&active_session)
                            .ok()
                            .flatten()
                            .map(|s| s.task)
                            .filter(|t| !t.trim().is_empty())
                            .unwrap_or_else(|| {
                                conversation_history
                                    .first()
                                    .map(|m| m.text_concat())
                                    .unwrap_or_default()
                            });
                        let mut meta = CheckpointMetadata {
                            original_goal: goal,
                            ..Default::default()
                        };
                        if let Ok(diffs) = store.get_session_diffs(&active_session) {
                            for d in diffs {
                                meta.modified_files.insert(d.path.clone());
                                meta.file_summaries
                                    .insert(d.path, format!("+{} / -{} lines", d.added, d.removed));
                            }
                        }
                        match compact_session_history(
                            backend.root(),
                            &active_session,
                            &conversation_history,
                            &meta,
                            config.context.keep_recent_turns,
                            None,
                        ) {
                            Ok(outcome) => {
                                conversation_history = outcome.compacted_history;
                                ui.print_ok(&format!(
                                    "Compacted history {} -> {} tokens ({})",
                                    format_tokens(outcome.before_tokens),
                                    format_tokens(outcome.after_tokens),
                                    outcome.checkpoint_path.display()
                                ));
                            }
                            Err(e) => ui.print_err(&format!("Compaction failed: {e}")),
                        }
                    }
                }
                "/diff" => {
                    let target = Some(active_session.clone());
                    if let Some(sid) = target {
                        let diffs = store.get_session_diffs(&sid).unwrap_or_default();
                        if diffs.is_empty() {
                            let git_diff = backend.export_diff().await.unwrap_or_default();
                            if git_diff.trim().is_empty() {
                                println!("No diffs recorded for session `{sid}`.");
                            } else {
                                print!("{git_diff}");
                            }
                        } else {
                            for d in diffs {
                                println!(
                                    "--- {} (+{} / -{}) ---\n{}",
                                    d.path, d.added, d.removed, d.unified_diff
                                );
                            }
                        }
                    } else {
                        println!("No sessions yet.");
                    }
                }
                "/undo" => {
                    let snap = last_snapshot.clone().or_else(|| {
                        store
                            .get_latest_session()
                            .ok()
                            .flatten()
                            .and_then(|s| s.snapshot_id)
                    });
                    if let Some(snap_id) = snap {
                        match backend.rollback(&snap_id).await {
                            Ok(()) => println!("Rolled back to snapshot `{snap_id}`."),
                            Err(e) => println!("Rollback failed: {e}"),
                        }
                    } else {
                        println!("No snapshot available to roll back.");
                    }
                }
                "/cost" => {
                    let total_tokens =
                        session_usage.total.total_input() + session_usage.total.output;
                    let mut schema_note = String::new();
                    if config.tools.lazy_loading {
                        let mut defs = ToolRegistry::with_defaults().definitions();
                        defs.push(athena_core::load_tools_tool_def());
                        let mut gs = athena_core::ToolGroupState::new(defs, &config.tools, false);
                        if let Ok(saved) = store.get_enabled_tool_groups(&active_session) {
                            let _ = gs.activate_by_names(&saved);
                        }
                        let (active_tok, full_tok) = gs.schema_token_stats();
                        let saved_tok = full_tok.saturating_sub(active_tok);
                        schema_note = format!(
                            " | tool schemas: ~{active_tok} / ~{full_tok} tok (~{saved_tok} saved/step)"
                        );
                    }
                    println!(
                        "tokens: {} ({:.0}% cached) | cost: ${:.4} | saved: ~{:.0}% vs {}{schema_note}",
                        format_tokens(total_tokens),
                        session_usage.cache_hit_pct(),
                        session_usage.total.cost_usd,
                        session_usage.est_saved_pct(),
                        short_model_name(&config.workspace.baseline_model)
                    );
                }
                "/model" => {
                    let role_arg = parts.next();
                    let spec_arg = parts.next();
                    if let (Some(role_name), Some(spec)) = (role_arg, spec_arg) {
                        if let Some((prov, model)) = parse_model_spec(spec) {
                            apply_role_model(&mut config, role_name, prov.clone(), model.clone());
                            println!("Updated `{role_name}` -> {}/{model}", prov.as_str());
                        } else {
                            println!("Invalid model spec `{spec}` (expected provider/model)");
                        }
                    } else {
                        print_models(&config);
                    }
                }
                "/resume" => {
                    let rest = input.strip_prefix("/resume").unwrap_or("").trim();
                    let args = parse_resume_args(rest);
                    let target_id = if let Some(id) = args.session_id {
                        Some(id)
                    } else if is_tty {
                        match store.list_sessions(30) {
                            Ok(list) if list.is_empty() => {
                                println!("No saved sessions.");
                                None
                            }
                            Ok(list) => {
                                let items: Vec<ResumeItem> = list
                                    .into_iter()
                                    .map(|summary| {
                                        let (active_msgs, total_msgs) = store
                                            .count_session_message_stats(&summary.id)
                                            .unwrap_or((0, 0));
                                        ResumeItem {
                                            summary,
                                            active_msgs,
                                            total_msgs,
                                        }
                                    })
                                    .collect();
                                let ansi = ui.ansi;
                                match tokio::task::spawn_blocking(move || {
                                    pick_session_interactive(&items, ansi)
                                })
                                .await
                                {
                                    Ok(Ok(selected)) => selected,
                                    Ok(Err(e)) => {
                                        println!("Picker error: {e}");
                                        None
                                    }
                                    Err(e) => {
                                        println!("Picker task failed: {e}");
                                        None
                                    }
                                }
                            }
                            Err(e) => {
                                println!("Error: {e}");
                                None
                            }
                        }
                    } else {
                        match store.list_sessions(10) {
                            Ok(list) if list.is_empty() => println!("No saved sessions."),
                            Ok(list) => {
                                for s in list {
                                    let (active, total) =
                                        store.count_session_message_stats(&s.id).unwrap_or((0, 0));
                                    println!("  {}", format_resume_session_row(&s, active, total));
                                }
                            }
                            Err(e) => println!("Error: {e}"),
                        }
                        None
                    };

                    if let Some(id) = target_id {
                        match store.get_session(&id) {
                            Ok(Some(s)) => {
                                active_session = s.id.clone();
                                last_snapshot = s.snapshot_id;
                                session_usage = s.usage;
                                let raw_with_nodes = store
                                    .get_session_messages_with_nodes(&s.id)
                                    .unwrap_or_default();
                                let (hist, user_prompts) = split_active_history(&raw_with_nodes);
                                conversation_history = hist;
                                if let Some(ref editor) = chat_editor {
                                    editor.push_history_entries(&user_prompts);
                                }
                                let est_tokens =
                                    athena_core::estimate_messages_tokens(&conversation_history);
                                let turns = extract_replay_turns(&raw_with_nodes);
                                print!(
                                    "{}",
                                    format_resumed_history_preview(
                                        &s.id,
                                        &turns,
                                        conversation_history.len(),
                                        est_tokens,
                                        args.tail,
                                        ui.ansi
                                    )
                                );
                            }
                            Ok(None) => println!("Session `{id}` not found."),
                            Err(e) => println!("Error: {e}"),
                        }
                    }
                }
                other => println!("Unknown command `{other}`. Type /help for options."),
            }
            continue;
        }

        let secrets = DotEnvSecretResolver::load(backend.root());
        let turn_broker = is_tty.then(|| Arc::new(StdinBroker::start_for_turn()));
        let interaction: Arc<dyn InteractionHandler> = if yes {
            Arc::new(AutoPolicyHandler::allow_all_safe())
        } else if let Some(ref b) = turn_broker {
            Arc::new(CliInteractionHandler::with_broker(Arc::clone(b)))
        } else {
            Arc::new(AutoPolicyHandler::strict_non_tty(
                config.hitl.auto_allow_tier1(config.workspace.backend),
            ))
        };
        let mut tools_reg = ToolRegistry::with_defaults();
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
        let engine = match WorkflowEngine::from_config(config.clone(), &secrets, tools, verifier) {
            Ok(e) => Arc::new(
                e.with_interaction(interaction)
                    .with_plan_mode(plan_mode)
                    .with_files_seen(Arc::clone(&files_seen)),
            ),
            Err(e) => {
                if let Some(ref b) = turn_broker {
                    b.stop().await;
                }
                eprintln!("athena: {}", e.format_clean());
                continue;
            }
        };

        let (tx, rx) = mpsc::channel(128);
        let (flush_tx, flush_rx) = mpsc::channel(8);
        let sink = Arc::new(ChannelEventSink::new_with_flush(tx, flush_tx));
        let prior_session_tokens = session_usage.total.total_input() + session_usage.total.output;
        let renderer =
            EventRenderer::new(RenderMode::detect(false), &config.workspace.baseline_model)
                .with_verbose(verbose)
                .with_show_thinking(show_thinking || config.cli.show_thinking)
                .with_prior_session_tokens(prior_session_tokens);
        let render_task = tokio::spawn(renderer.run_with_flush(rx, flush_rx));
        let cancel = CancellationToken::new();
        let (turn_handle, turn_control) = TurnControl::pair(cancel.clone());
        let cancel_sig = cancel.clone();
        let sig_task = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel_sig.cancel();
            }
        });

        // Live mid-turn input listener supporting /steer, /steer!, !, !!, and /btw.
        let steer_task = turn_broker.as_ref().map(|b| {
            let b_clone = Arc::clone(b);
            let th = turn_handle.clone();
            let eng = Arc::clone(&engine);
            let be = Arc::clone(&backend);
            let sid = active_session.clone();
            let snap = conversation_history.clone();
            let btw_sink = Arc::clone(&sink);
            let cancel_listen = cancel.clone();
            tokio::spawn(async move {
                loop {
                    let maybe_line = tokio::select! {
                        _ = cancel_listen.cancelled() => break,
                        res = b_clone.read_background_line() => res,
                    };
                    let Some(raw) = maybe_line else {
                        break;
                    };
                    let line = raw.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Some(msg) = line
                        .strip_prefix("/steer! ")
                        .or_else(|| line.strip_prefix("!! "))
                    {
                        let m = msg.trim();
                        if !m.is_empty() {
                            println!("  ↳ interrupting immediately to redirect...");
                            th.steer_hard(m);
                        }
                    } else if let Some(msg) = line
                        .strip_prefix("/steer ")
                        .or_else(|| line.strip_prefix("! "))
                    {
                        let m = msg.trim();
                        if !m.is_empty() {
                            println!("  ↳ queued guidance (applying at next step)...");
                            th.steer_soft(m);
                        }
                    } else if let Some(q) = line.strip_prefix("/btw ") {
                        let question = q.trim().to_string();
                        if !question.is_empty() {
                            let eng_b = Arc::clone(&eng);
                            let be_b = Arc::clone(&be);
                            let sid_b = sid.clone();
                            let snap_b = snap.clone();
                            let sink_b = Arc::clone(&btw_sink);
                            tokio::spawn(async move {
                                let _ = eng_b
                                    .run_btw(
                                        be_b,
                                        &sid_b,
                                        &question,
                                        &snap_b,
                                        sink_b,
                                        CancellationToken::new(),
                                    )
                                    .await;
                            });
                        }
                    }
                }
            })
        });

        let turn_result = engine
            .run_with_control_and_lsp(
                Arc::clone(&backend),
                UserInput::text_only(input),
                Some(active_session.clone()),
                Some(&mut conversation_history),
                sink,
                Some(store),
                turn_control,
                Some(lsp_manager.clone()),
            )
            .await;
        sig_task.abort();
        if let Some(st) = steer_task {
            st.abort();
        }
        if let Some(ref b) = turn_broker {
            b.stop().await;
        }
        let _ = render_task.await;

        let was_interrupted = cancel.is_cancelled();
        match turn_result {
            Ok(res) => {
                active_session = res.session_id;
                last_snapshot = res.snapshot_id;
                for (role, u) in &res.usage.by_role {
                    let base = engine.pricing.baseline_cost(
                        &config.workspace.baseline_model,
                        u.total_input(),
                        u.output,
                    );
                    session_usage.record(*role, u, base);
                }
            }
            Err(e) => eprintln!("athena: {}", e.format_clean()),
        }

        if was_interrupted {
            let prompt =
                "⏸ Interrupted. Enter guidance to redirect (or /btw <q>, or Enter to pause): ";
            if let Some(ref editor) = chat_editor {
                println!();
                if let Ok(PromptOutcome::Line(raw)) = editor.readline(prompt).await {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        pending_prompt = Some(trimmed.to_string());
                    }
                }
            }
        }
    }

    lsp_manager.shutdown_all().await;
    Ok(())
}

pub fn parse_model_spec(spec: &str) -> Option<(ProviderKind, String)> {
    let (prov_str, model) = spec.split_once('/')?;
    if model.trim().is_empty() {
        return None;
    }
    let provider = ProviderKind::from_name(prov_str).ok()?;
    Some((provider, model.to_string()))
}

pub fn apply_role_model(
    config: &mut AthenaConfig,
    role: &str,
    provider: ProviderKind,
    model: String,
) {
    let make_cfg = |p: ProviderKind, m: String| {
        let api_key_env = p.default_api_key_env().map(String::from);
        ModelConfig {
            provider: p,
            model: m,
            base_url: None,
            api_key_env,
            supports_vision: false,
            max_tokens: Some(4096),
            temperature: Some(0.0),
            extra_headers: std::collections::BTreeMap::new(),
            fallback_provider: None,
            fallback_model: None,
            context_window: None,
            max_request_tokens: None,
        }
    };
    match role.to_lowercase().as_str() {
        "scout" => config.models.scout = Some(make_cfg(provider, model)),
        "coder" => config.models.coder = make_cfg(provider, model),
        "escalate" => config.models.escalate = Some(make_cfg(provider, model)),
        "verify" => config.models.verify = Some(make_cfg(provider, model)),
        "vision" => config.models.vision = Some(make_cfg(provider, model)),
        _ => {}
    }
}

fn print_models(config: &AthenaConfig) {
    let fmt = |role: ModelRole, opt: Option<&ModelConfig>| {
        if let Some(m) = opt {
            println!("  {:8}: {}/{}", role.as_str(), m.provider.as_str(), m.model);
        } else {
            println!("  {:8}: (disabled)", role.as_str());
        }
    };
    fmt(ModelRole::Scout, config.models.scout.as_ref());
    fmt(ModelRole::Coder, Some(&config.models.coder));
    fmt(ModelRole::Escalate, config.models.escalate.as_ref());
    fmt(ModelRole::Verify, config.models.verify.as_ref());
    fmt(ModelRole::Vision, config.models.vision.as_ref());
}

/// Splits raw SQLite `(node, Message)` rows into active conversation history
/// and user prompt strings for `rustyline` history replay.
pub fn split_active_history(raw_with_nodes: &[(String, Message)]) -> (Vec<Message>, Vec<String>) {
    let mut history = Vec::new();
    let mut user_prompts = Vec::new();
    for (node, m) in raw_with_nodes {
        let text = m.text_concat();
        if matches!(
            m.role,
            athena_types::MessageRole::User | athena_types::MessageRole::Assistant
        ) && !text.trim().is_empty()
        {
            if m.role == athena_types::MessageRole::User
                && node != "repair"
                && !text.trim().starts_with("[Mid-run user guidance]:")
            {
                user_prompts.push(text.trim().to_string());
            }
            history.push(m.clone());
        }
    }
    (history, user_prompts)
}

/// Hot-reloads `athena.toml` from disk without resetting active session state.
pub fn reload_chat_config(workspace_root: &std::path::Path) -> Result<AthenaConfig, String> {
    let user_cfg = AthenaConfig::default_user_config_path();
    AthenaConfig::load(
        workspace_root,
        user_cfg.as_deref(),
        &athena_types::ConfigOverrides::default(),
    )
    .map_err(|e| e.to_string())
}

/// Formats one `/resume` session row with clean status badges and truncated task text.
pub fn format_resume_session_row(
    s: &athena_types::SessionSummary,
    active_msgs: usize,
    total_msgs: usize,
) -> String {
    let badge = match s.status {
        Some(athena_types::RunStatus::Succeeded) => "✓ done",
        Some(athena_types::RunStatus::LimitReached) => "▲ limit",
        None | Some(athena_types::RunStatus::Cancelled) => "○ paused",
        Some(
            athena_types::RunStatus::Failed
            | athena_types::RunStatus::BudgetExceeded
            | athena_types::RunStatus::MaxCyclesExceeded,
        ) => "✗ failed",
    };
    let msg_col = if total_msgs > active_msgs {
        format!("{active_msgs} active / {total_msgs} total")
    } else {
        format!("{active_msgs} msgs")
    };
    let clean_task = s.task.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated = if clean_task.chars().count() > 75 {
        format!("{}…", clean_task.chars().take(74).collect::<String>())
    } else {
        clean_task
    };
    format!(
        "{} | {badge} | {msg_col} | ${:.3} | {truncated}",
        s.id, s.usage.total.cost_usd
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use athena_types::{BackendKind, RunStatus, SessionSummary};
    use chrono::Utc;

    #[test]
    fn resume_formatter_uses_clean_badges_and_truncates_tasks() {
        let make = |id: &str, status: Option<RunStatus>, task: &str| SessionSummary {
            id: id.into(),
            workspace: "/tmp".into(),
            backend: BackendKind::Local,
            task: task.into(),
            status,
            snapshot_id: None,
            usage: SessionUsage::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let done =
            format_resume_session_row(&make("s-1", Some(RunStatus::Succeeded), "Fix bug"), 4, 4);
        assert!(done.contains("✓ done"));
        assert!(done.contains("4 msgs"));
        assert!(!done.contains("Some("));

        let long_task = "Create a TypeScript full-stack starter project with Vitest tests, ESLint config, strict tsconfig, and CI workflow";
        let paused = format_resume_session_row(&make("chat-123", None, long_task), 26, 141);
        assert!(paused.contains("○ paused"));
        assert!(paused.contains("26 active / 141 total"));
        assert!(paused.contains('…'));
        assert!(!paused.contains("None"));

        let failed = format_resume_session_row(&make("s-2", Some(RunStatus::Failed), "Oops"), 2, 2);
        assert!(failed.contains("✗ failed"));
    }

    #[test]
    fn reload_chat_config_picks_up_updated_athena_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("athena.toml"),
            "[models.coder]\nprovider = \"groq\"\nmodel = \"llama-3.1-8b-instant\"\nfallback_provider = \"openrouter\"\nfallback_model = \"openrouter/free\"\n",
        )
        .expect("write");
        let cfg1 = reload_chat_config(dir.path()).expect("load 1");
        assert_eq!(cfg1.models.coder.model, "llama-3.1-8b-instant");

        std::fs::write(
            dir.path().join("athena.toml"),
            "[models.coder]\nprovider = \"groq\"\nmodel = \"llama-3.3-70b-versatile\"\nfallback_provider = \"openrouter\"\nfallback_model = \"openrouter/free\"\n",
        )
        .expect("update");
        let cfg2 = reload_chat_config(dir.path()).expect("load 2");
        assert_eq!(cfg2.models.coder.model, "llama-3.3-70b-versatile");
    }
}
