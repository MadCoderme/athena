pub mod app;
pub mod composer;
pub mod ext_overlay;
pub mod markdown;
pub mod popup;
pub mod theme;
pub mod ui;

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use athena_core::{
    AutoVerifierHook, CheckpointMetadata, EventSink, ExecutionBackend, SessionStore, TurnControl,
    TurnHandle, WorkflowEngine, compact_session_history, estimate_messages_tokens,
};
use athena_tools::{FileHashMap, ToolRegistry};
use athena_types::{
    AgentEvent, AthenaConfig, Message, ModelRole, PermissionDecision, PlanDecision, SecretResolver,
    UserAnswer, UserInput,
};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::chat::{new_chat_session_id, reload_chat_config, split_active_history};
use crate::env_secrets::DotEnvSecretResolver;
use crate::resume::{
    PickerAction, ResumeItem, ResumePickerState, extract_replay_turns, status_badge,
};
use crate::tui::app::{
    HitlInputMode, NoticeLevel, PendingHitlRequest, TranscriptEntry, TuiApp, TuiInteractionHandler,
};
use crate::tui::composer::Composer;
use crate::tui::popup::WorkspaceIndex;
use crate::tui::theme::Theme;

/// Unbounded channel adapter implementing `EventSink` so `athena-core` never blocks the TUI.
struct UnboundedEventSink {
    tx: mpsc::UnboundedSender<AgentEvent>,
}

#[async_trait::async_trait]
impl EventSink for UnboundedEventSink {
    async fn emit(&self, event: AgentEvent) {
        let _ = self.tx.send(event);
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Terminal<CrosstermBackend<io::Stdout>>, String> {
        enable_raw_mode().map_err(|e| format!("failed to enable raw mode: {e}"))?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )
        .map_err(|e| {
            let _ = disable_raw_mode();
            format!("failed to enter alternate screen: {e}")
        })?;
        let backend = CrosstermBackend::new(stdout);
        Terminal::new(backend).map_err(|e| {
            restore_terminal_raw();
            format!("failed to create terminal: {e}")
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal_raw();
    }
}

fn restore_terminal_raw() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(
        stdout,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = stdout.flush();
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal_raw();
        prev(info);
    }));
}

fn compute_active_missing_api_key_hint(config: &AthenaConfig, root: &Path) -> Option<String> {
    let env_var = config
        .models
        .coder
        .api_key_env
        .as_deref()
        .or_else(|| config.models.coder.provider.default_api_key_env())?;
    let secrets = DotEnvSecretResolver::load(root);
    if secrets.resolve(env_var).is_none() {
        Some(format!("Missing {env_var} — run /setup"))
    } else {
        None
    }
}

fn tools_summary_label(config: &AthenaConfig) -> String {
    if config.tools.lazy_loading {
        "lazy (10 core)".to_string()
    } else {
        "all tools".to_string()
    }
}

fn detect_git_branch(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!branch.is_empty()).then_some(branch)
}

fn toggle_mouse_capture(app: &mut TuiApp) {
    app.mouse_capture = !app.mouse_capture;
    let mut stdout = io::stdout();
    if app.mouse_capture {
        let _ = execute!(stdout, EnableMouseCapture);
        app.status_toast = Some((
            "Mouse capture ON (wheel scroll · Shift+Drag to select · Alt+M toggle)".into(),
            NoticeLevel::Info,
        ));
    } else {
        let _ = execute!(stdout, DisableMouseCapture);
        app.status_toast = Some((
            "Mouse capture OFF (drag to select text freely · Alt+M to restore scroll)".into(),
            NoticeLevel::Info,
        ));
    }
    let _ = stdout.flush();
}

enum TurnDoneMsg {
    Finished {
        session_id: String,
        snapshot_id: Option<String>,
        history: Vec<Message>,
        usage_by_role: Vec<(ModelRole, athena_types::TokenUsage, f64)>,
        was_cancelled: bool,
    },
    Failed {
        message: String,
        history: Vec<Message>,
    },
}

struct ActiveTurn {
    cancel: CancellationToken,
    handle: TurnHandle,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tui_chat(
    mut config: AthenaConfig,
    backend: Arc<dyn ExecutionBackend>,
    store: &SessionStore,
    resume_id: Option<String>,
    verbose: bool,
    show_thinking: bool,
    yes: bool,
    plan_mode: bool,
) -> Result<(), String> {
    install_panic_hook();
    let _guard = TerminalGuard;
    let mut terminal = TerminalGuard::enter()?;
    let mut theme = Theme::from_config(&config.cli);

    let ws_name = backend
        .root()
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| backend.root().display().to_string());
    let branch = detect_git_branch(backend.root());
    let active_session = resume_id.clone().unwrap_or_else(new_chat_session_id);

    let composer = Composer::new().with_persistent_history();
    let mut app = TuiApp::new(
        env!("CARGO_PKG_VERSION").to_string(),
        ws_name,
        branch,
        active_session.clone(),
        format!(
            "{}/{}",
            config.models.coder.provider.as_str(),
            config.models.coder.model
        ),
        config.workspace.baseline_model.clone(),
        plan_mode,
        show_thinking || config.cli.show_thinking || verbose,
        composer,
    );
    app.expanded_details = verbose;
    app.tools_summary = tools_summary_label(&config);
    app.missing_api_key_hint = compute_active_missing_api_key_hint(&config, backend.root());

    let mut last_snapshot: Option<String> = None;
    let mut conversation_history: Vec<Message> = Vec::new();
    let lsp_manager =
        athena_lsp::LspManagerHandle::new(backend.root().to_path_buf(), config.lsp.clone());
    let mut files_seen: FileHashMap = Arc::new(Mutex::new(HashMap::new()));
    let last_verifier_errors: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    // Refresh recent sessions metadata for `/resume` arg completion.
    app.recent_sessions = load_recent_session_tuples(store);

    // Handle startup `--resume <id>`.
    if let Some(ref sid) = resume_id {
        if let Some((snap, hist, usage)) = load_session_into_tui(store, sid, &mut app)? {
            last_snapshot = snap;
            conversation_history = hist;
            app.session_usage = usage;
        } else {
            return Err(format!("session `{sid}` not found"));
        }
    }

    // Build initial WorkspaceIndex asynchronously so startup feels instantaneous.
    let (index_tx, mut index_rx) = mpsc::unbounded_channel::<WorkspaceIndex>();
    {
        let root_buf = backend.root().to_path_buf();
        let tx = index_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(WorkspaceIndex::scan(&root_buf));
        });
    }

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let (hitl_tx, mut hitl_rx) = mpsc::unbounded_channel::<PendingHitlRequest>();
    let (turn_done_tx, mut turn_done_rx) = mpsc::unbounded_channel::<TurnDoneMsg>();
    let mut active_turn: Option<ActiveTurn> = None;

    let mut reader = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut should_quit = false;
    while !should_quit {
        terminal
            .draw(|f| ui::draw(f, &mut app, &theme))
            .map_err(|e| format!("draw failed: {e}"))?;

        let animate =
            app.is_busy || app.btw_in_flight || app.active_swarm.as_ref().is_some_and(|s| s.active);
        tokio::select! {
            _ = tick.tick(), if animate => {
                app.tick_spinner();
            }

            Some(ev) = event_rx.recv() => {
                app.apply_agent_event(ev);
            }

            Some(hitl) = hitl_rx.recv() => {
                app.hitl_input_mode = HitlInputMode::Shortcuts;
                app.hitl_selected_option = 0;
                app.hitl_plan_scroll = 0;
                app.pending_hitl = Some(hitl);
            }

            Some(idx) = index_rx.recv() => {
                app.workspace_index = idx;
                app.refresh_popup();
            }

            Some(done) = turn_done_rx.recv() => {
                active_turn = None;
                match done {
                    TurnDoneMsg::Finished {
                        session_id,
                        snapshot_id,
                        history,
                        usage_by_role,
                        was_cancelled,
                    } => {
                        app.session_id = session_id;
                        last_snapshot = snapshot_id;
                        conversation_history = history;
                        for (role, u, base) in usage_by_role {
                            app.record_turn_usage_into_session(role, &u, base);
                        }
                        if was_cancelled && app.is_busy {
                            app.push_notice("⏸ Turn cancelled. Type follow-up guidance below.", NoticeLevel::Warn);
                            app.finish_turn();
                        }
                        app.recent_sessions = load_recent_session_tuples(store);
                        // Lightly refresh workspace index after a turn completes.
                        let root_buf = backend.root().to_path_buf();
                        let tx = index_tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let _ = tx.send(WorkspaceIndex::scan(&root_buf));
                        });
                    }
                    TurnDoneMsg::Failed { message, history } => {
                        conversation_history = history;
                        app.push_notice(format!("✗ {message}"), NoticeLevel::Error);
                        app.finish_turn();
                    }
                }
            }

            maybe_term_ev = reader.next() => {
                let Some(Ok(term_ev)) = maybe_term_ev else {
                    break;
                };
                match term_ev {
                    Event::Resize(_, _) => {}
                    Event::Paste(text) => {
                        if app.resume_overlay.is_some() {
                            if let Some(ref mut p) = app.resume_overlay {
                                for c in text.chars().filter(|c| !c.is_control()) {
                                    p.push_char(c);
                                }
                            }
                        } else {
                            app.composer.insert_paste(&text);
                            app.refresh_popup();
                        }
                    }
                    Event::Mouse(me) => match me.kind {
                        MouseEventKind::ScrollUp => {
                            if matches!(app.pending_hitl, Some(PendingHitlRequest::ReviewPlan { .. })) {
                                app.hitl_plan_scroll = app.hitl_plan_scroll.saturating_sub(2);
                            } else {
                                app.scroll_up(3);
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if matches!(app.pending_hitl, Some(PendingHitlRequest::ReviewPlan { .. })) {
                                app.hitl_plan_scroll = app.hitl_plan_scroll.saturating_add(2);
                            } else {
                                app.scroll_down(3);
                            }
                        }
                        _ => {}
                    },
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        app.status_toast = None;

                        // 1) Centered `/resume` or `/ext` overlay pickers take top priority.
                        if app.resume_overlay.is_some() {
                            if let Some(mut picker) = app.resume_overlay.take() {
                                match picker.handle_key(key.code, key.modifiers) {
                                    PickerAction::Continue => app.resume_overlay = Some(picker),
                                    PickerAction::Cancel => {}
                                    PickerAction::Select(sid) => {
                                        if let Ok(Some((snap, hist, usage))) =
                                            load_session_into_tui(store, &sid, &mut app)
                                        {
                                            last_snapshot = snap;
                                            conversation_history = hist;
                                            app.session_usage = usage;
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        if app.ext_overlay.is_some() {
                            if let Some(mut ext_state) = app.ext_overlay.take() {
                                match ext_state.handle_key(key.code, key.modifiers) {
                                    crate::tui::ext_overlay::ExtBrowserAction::Continue => {
                                        app.ext_overlay = Some(ext_state);
                                    }
                                    crate::tui::ext_overlay::ExtBrowserAction::Close => {}
                                    crate::tui::ext_overlay::ExtBrowserAction::ToggleInstalled {
                                        id,
                                        new_enabled,
                                    } => {
                                        let roots = crate::ext_cmd::extension_roots_for_workspace(
                                            backend.root(),
                                        );
                                        match athena_ext::set_extension_enabled(
                                            &id,
                                            new_enabled,
                                            &roots,
                                        ) {
                                            Ok(true) => {
                                                app.push_notice(
                                                    format!(
                                                        "Extension `{id}` {} (reloaded for next turn).",
                                                        if new_enabled {
                                                            "enabled"
                                                        } else {
                                                            "disabled"
                                                        }
                                                    ),
                                                    NoticeLevel::Info,
                                                );
                                                let mgr = athena_ext::ExtensionManager::discover(
                                                    backend.root(),
                                                );
                                                app.ext_overlay = Some(
                                                    crate::tui::ext_overlay::ExtBrowserState::from_manager(&mgr),
                                                );
                                            }
                                            _ => app.push_notice(
                                                format!(
                                                    "Could not toggle `{id}` (missing metadata record)."
                                                ),
                                                NoticeLevel::Warn,
                                            ),
                                        }
                                    }
                                    crate::tui::ext_overlay::ExtBrowserAction::InstallSource {
                                        source,
                                    } => {
                                        app.push_notice(
                                            format!(
                                                "Run `athena ext install {source}` to fetch, security-scan, and install."
                                            ),
                                            NoticeLevel::Info,
                                        );
                                    }
                                }
                            }
                            continue;
                        }

                        // 2) Docked HITL card shortcuts (when not typing freeform/reason/feedback).
                        if app.pending_hitl.is_some()
                            && app.hitl_input_mode == HitlInputMode::Shortcuts
                        {
                            let external_edit = handle_hitl_shortcut_key(&mut app, key);
                            if let Some(plan_path) = external_edit {
                                // Drop EventStream while handing terminal to `$EDITOR`.
                                drop(reader);
                                restore_terminal_raw();
                                let editor = std::env::var("EDITOR")
                                    .ok()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| "vi".to_string());
                                let _ = Command::new(&editor).arg(&plan_path).status();
                                terminal = TerminalGuard::enter()?;
                                reader = EventStream::new();
                                if let Some(PendingHitlRequest::ReviewPlan { reply, .. }) =
                                    app.pending_hitl.take()
                                {
                                    let _ = reply.send(PlanDecision::EditInEditor);
                                }
                            }
                            continue;
                        }

                        // 3) Global shortcuts.
                        if key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            if app.pending_hitl.is_some() {
                                app.hitl_input_mode = HitlInputMode::Shortcuts;
                                app.composer.clear();
                                continue;
                            }
                            if let Some(ref at) = active_turn {
                                at.cancel.cancel();
                                app.push_notice("⏸ Cancelling active turn…", NoticeLevel::Warn);
                                app.idle_ctrl_c_armed = false;
                            } else if app.idle_ctrl_c_armed {
                                should_quit = true;
                            } else {
                                app.idle_ctrl_c_armed = true;
                                app.status_toast = Some((
                                    "Press Ctrl+C again (or Ctrl+D on empty input) to exit".into(),
                                    NoticeLevel::Warn,
                                ));
                            }
                            continue;
                        }
                        app.idle_ctrl_c_armed = false;

                        if key.code == KeyCode::Char('d')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                            && app.composer.is_empty()
                            && active_turn.is_none()
                        {
                            should_quit = true;
                            continue;
                        }

                        if key.code == KeyCode::Char('m')
                            && key.modifiers.contains(KeyModifiers::ALT)
                        {
                            toggle_mouse_capture(&mut app);
                            continue;
                        }

                        if key.code == KeyCode::Char('o')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            app.expanded_details = !app.expanded_details;
                            app.status_toast = Some((
                                if app.expanded_details {
                                    "Details expanded (timings, thinking, full args)".into()
                                } else {
                                    "Details collapsed".into()
                                },
                                NoticeLevel::Info,
                            ));
                            continue;
                        }

                        // Transcript scroll keys.
                        match (key.code, key.modifiers) {
                            (KeyCode::PageUp, _) => {
                                app.scroll_up(app.last_transcript_height.max(5) / 2);
                                continue;
                            }
                            (KeyCode::PageDown, _) => {
                                app.scroll_down(app.last_transcript_height.max(5) / 2);
                                continue;
                            }
                            (KeyCode::Home, m) if m.contains(KeyModifiers::CONTROL) => {
                                app.scroll_to_top();
                                continue;
                            }
                            (KeyCode::End, m) if m.contains(KeyModifiers::CONTROL) => {
                                app.jump_to_bottom();
                                continue;
                            }
                            _ => {}
                        }

                        // 4) Popup navigation when autocomplete popup is visible.
                        if app.popup.is_some() {
                            match key.code {
                                KeyCode::Up => {
                                    if let Some(ref mut p) = app.popup {
                                        p.move_up();
                                    }
                                    continue;
                                }
                                KeyCode::Down => {
                                    if let Some(ref mut p) = app.popup {
                                        p.move_down();
                                    }
                                    continue;
                                }
                                KeyCode::Esc => {
                                    app.popup = None;
                                    continue;
                                }
                                KeyCode::Tab => {
                                    if let Some(p) = app.popup.take()
                                        && let Some(item) = p.selected_item()
                                    {
                                        app.composer.accept_popup_item(item, &p.mode);
                                        app.refresh_popup();
                                    }
                                    continue;
                                }
                                KeyCode::Enter if key.modifiers == KeyModifiers::NONE => {
                                    if let Some(p) = app.popup.take()
                                        && let Some(item) = p.selected_item()
                                    {
                                        let exec_now = app.composer.accept_popup_item(item, &p.mode);
                                        if exec_now {
                                            // Fall through to submit immediately!
                                        } else {
                                            app.refresh_popup();
                                            continue;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }

                        // 5) Composer editing + submit.
                        match (key.code, key.modifiers) {
                            (KeyCode::Esc, _) => {
                                if app.hitl_input_mode != HitlInputMode::Shortcuts {
                                    app.hitl_input_mode = HitlInputMode::Shortcuts;
                                    app.composer.clear();
                                } else if app.queued_steer.is_some() {
                                    app.queued_steer = None;
                                    app.status_toast = Some(("Cleared queued steer".into(), NoticeLevel::Info));
                                }
                            }
                            (KeyCode::Enter, m)
                                if m.contains(KeyModifiers::SHIFT) || m.contains(KeyModifiers::ALT) =>
                            {
                                app.composer.insert_newline();
                                app.refresh_popup();
                            }
                            (KeyCode::Enter, _) => {
                                let (mut text, chips) = app.composer.take_submission();
                                app.popup = None;
                                if text.is_empty() && chips.is_empty() {
                                    continue;
                                }

                                // If HITL card is awaiting typed explanation / feedback / custom answer:
                                if app.hitl_input_mode != HitlInputMode::Shortcuts {
                                    submit_hitl_text(&mut app, text);
                                    continue;
                                }

                                // Check slash / steering commands first.
                                if let Some(cmd_outcome) = handle_submitted_command(
                                    &text,
                                    &mut config,
                                    &mut theme,
                                    &backend,
                                    store,
                                    &mut app,
                                    &mut conversation_history,
                                    &mut last_snapshot,
                                    &mut files_seen,
                                    &active_turn,
                                    &event_tx,
                                    &lsp_manager,
                                )
                                .await
                                {
                                    let mut fallthrough_prompt = false;
                                    match cmd_outcome {
                                        CommandOutcome::Handled => {}
                                        CommandOutcome::RunPrompt(expanded) => {
                                            text = expanded;
                                            fallthrough_prompt = true;
                                        }
                                        CommandOutcome::Quit => should_quit = true,
                                        CommandOutcome::OpenExtBrowser => {
                                            let mgr = athena_ext::ExtensionManager::discover(
                                                backend.root(),
                                            );
                                            app.ext_overlay = Some(
                                                crate::tui::ext_overlay::ExtBrowserState::from_manager(&mgr),
                                            );
                                        }
                                        CommandOutcome::OpenSetup => {
                                            drop(reader);
                                            restore_terminal_raw();
                                            let ui = crate::ui::Ui::detect();
                                            if let Ok(res) = crate::wizard::run_setup_wizard(
                                                &ui,
                                                backend.root(),
                                                false,
                                                Some(config.clone()),
                                            ) {
                                                config = res.config;
                                                theme = Theme::from_config(&config.cli);
                                                app.coder_label = format!(
                                                    "{}/{}",
                                                    config.models.coder.provider.as_str(),
                                                    config.models.coder.model
                                                );
                                                app.tools_summary = tools_summary_label(&config);
                                                app.missing_api_key_hint =
                                                    compute_active_missing_api_key_hint(
                                                        &config,
                                                        backend.root(),
                                                    );
                                                app.push_notice("Reloaded active configuration.", NoticeLevel::Info);
                                            }
                                            terminal = TerminalGuard::enter()?;
                                            reader = EventStream::new();
                                        }
                                        CommandOutcome::OpenResumePicker => {
                                            match store.list_sessions(30) {
                                                Ok(list) if !list.is_empty() => {
                                                    let items = list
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
                                                    app.resume_overlay = Some(ResumePickerState::new(items));
                                                }
                                                _ => app.push_notice("No saved sessions.", NoticeLevel::Info),
                                            }
                                        }
                                    }
                                    if !fallthrough_prompt {
                                        continue;
                                    }
                                }

                                // While busy, normal text queues mid-run steering guidance!
                                if let Some(ref at) = active_turn {
                                    at.handle.steer_soft(&text);
                                    app.queued_steer = Some(text);
                                    continue;
                                }

                                // Idle: launch a brand-new background agent turn with resolved `@` chips.
                                let refs: Vec<athena_types::ContextRef> =
                                    chips.iter().map(|c| c.context_ref.clone()).collect();
                                app.start_turn(&text, &chips);

                                let secrets = DotEnvSecretResolver::load(backend.root());
                                let interaction: Arc<dyn athena_core::InteractionHandler> = if yes {
                                    Arc::new(athena_core::AutoPolicyHandler::allow_all_safe())
                                } else {
                                    Arc::new(TuiInteractionHandler::new(hitl_tx.clone()))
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
                                let engine = match WorkflowEngine::from_config(
                                    config.clone(),
                                    &secrets,
                                    tools,
                                    verifier,
                                ) {
                                    Ok(e) => e
                                        .with_interaction(interaction)
                                        .with_plan_mode(app.plan_mode)
                                        .with_files_seen(Arc::clone(&files_seen))
                                        .with_last_verifier_errors(Arc::clone(&last_verifier_errors)),
                                    Err(e) => {
                                        app.push_notice(
                                            format!("Failed to initialize engine: {}", e.format_clean()),
                                            NoticeLevel::Error,
                                        );
                                        app.finish_turn();
                                        continue;
                                    }
                                };

                                let cancel = CancellationToken::new();
                                let (turn_handle, turn_control) = TurnControl::pair(cancel.clone());
                                active_turn = Some(ActiveTurn {
                                    cancel: cancel.clone(),
                                    handle: turn_handle,
                                });

                                let be_clone = Arc::clone(&backend);
                                let sid = app.session_id.clone();
                                let mut hist_clone = conversation_history.clone();
                                let sink = Arc::new(UnboundedEventSink {
                                    tx: event_tx.clone(),
                                });
                                let done_tx = turn_done_tx.clone();
                                let ws_root = backend.root().to_path_buf();
                                let input = UserInput {
                                    text,
                                    attachments: Vec::new(),
                                    references: refs,
                                };

                                let base_model = config.workspace.baseline_model.clone();
                                let turn_lsp = Some(lsp_manager.clone());
                                tokio::spawn(async move {
                                    let task_store = SessionStore::open_in_workspace(&ws_root).ok();
                                    let res = engine
                                        .run_with_control_and_lsp(
                                            be_clone,
                                            input,
                                            Some(sid),
                                            Some(&mut hist_clone),
                                            sink,
                                            task_store.as_ref(),
                                            turn_control,
                                            turn_lsp,
                                        )
                                        .await;
                                    match res {
                                        Ok(rr) => {
                                            let usage_by_role = rr
                                                .usage
                                                .by_role
                                                .into_iter()
                                                .map(|(role, u)| {
                                                    let base = engine.pricing.baseline_cost(
                                                        &base_model,
                                                        u.total_input(),
                                                        u.output,
                                                    );
                                                    (role, u, base)
                                                })
                                                .collect();
                                            let _ = done_tx.send(TurnDoneMsg::Finished {
                                                session_id: rr.session_id,
                                                snapshot_id: rr.snapshot_id,
                                                history: hist_clone,
                                                usage_by_role,
                                                was_cancelled: cancel.is_cancelled(),
                                            });
                                        }
                                        Err(e) => {
                                            let _ = done_tx.send(TurnDoneMsg::Failed {
                                                message: e.format_clean(),
                                                history: hist_clone,
                                            });
                                        }
                                    }
                                });
                            }
                            (KeyCode::Left, m) if m.contains(KeyModifiers::ALT) || m.contains(KeyModifiers::CONTROL) => {
                                app.composer.move_word_left();
                                app.refresh_popup();
                            }
                            (KeyCode::Right, m) if m.contains(KeyModifiers::ALT) || m.contains(KeyModifiers::CONTROL) => {
                                app.composer.move_word_right();
                                app.refresh_popup();
                            }
                            (KeyCode::Left, _) => {
                                app.composer.move_left();
                                app.refresh_popup();
                            }
                            (KeyCode::Right, _) => {
                                app.composer.move_right();
                                app.refresh_popup();
                            }
                            (KeyCode::Up, _) => {
                                if !app.composer.move_up() {
                                    app.composer.history_up();
                                }
                                app.refresh_popup();
                            }
                            (KeyCode::Down, _) => {
                                if !app.composer.move_down() {
                                    app.composer.history_down();
                                }
                                app.refresh_popup();
                            }
                            (KeyCode::Home, _) => {
                                app.composer.move_home();
                                app.refresh_popup();
                            }
                            (KeyCode::End, _) => {
                                app.composer.move_end();
                                app.refresh_popup();
                            }
                            (KeyCode::Char('a'), m) if m.contains(KeyModifiers::CONTROL) => {
                                app.composer.move_home();
                                app.refresh_popup();
                            }
                            (KeyCode::Char('e'), m) if m.contains(KeyModifiers::CONTROL) => {
                                app.composer.move_end();
                                app.refresh_popup();
                            }
                            (KeyCode::Char('w'), m) if m.contains(KeyModifiers::CONTROL) => {
                                app.composer.delete_word_back();
                                app.refresh_popup();
                            }
                            (KeyCode::Char('u'), m) if m.contains(KeyModifiers::CONTROL) => {
                                app.composer.delete_to_line_start();
                                app.refresh_popup();
                            }
                            (KeyCode::Char('k'), m) if m.contains(KeyModifiers::CONTROL) => {
                                app.composer.delete_to_line_end();
                                app.refresh_popup();
                            }
                            (KeyCode::Backspace, m) if m.contains(KeyModifiers::ALT) => {
                                app.composer.remove_last_chip();
                                app.refresh_popup();
                            }
                            (KeyCode::Backspace, _) => {
                                app.composer.backspace();
                                app.refresh_popup();
                            }
                            (KeyCode::Delete, _) => {
                                app.composer.delete();
                                app.refresh_popup();
                            }
                            (KeyCode::Char(c), m)
                                if !m.contains(KeyModifiers::CONTROL) && !m.contains(KeyModifiers::ALT) =>
                            {
                                app.composer.insert_char(c);
                                app.refresh_popup();
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(at) = active_turn {
        at.cancel.cancel();
    }
    lsp_manager.shutdown_all().await;
    Ok(())
}

/// Returns `Some(plan_path)` when `$EDITOR` must be invoked outside raw TUI mode.
fn handle_hitl_shortcut_key(app: &mut TuiApp, key: KeyEvent) -> Option<String> {
    let pending = app.pending_hitl.take()?;
    match pending {
        PendingHitlRequest::Permission { req, reply } => match key.code {
            KeyCode::Char('y' | 'Y') => {
                let _ = reply.send(PermissionDecision::AllowOnce);
            }
            KeyCode::Char('a' | 'A') => {
                if let Some(pat) = req.session_pattern {
                    let _ = reply.send(PermissionDecision::AllowSessionPattern(pat));
                } else {
                    app.pending_hitl = Some(PendingHitlRequest::Permission {
                        req: PermissionRequestCopy::clone_req(&req),
                        reply,
                    });
                }
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                let _ = reply.send(PermissionDecision::Deny);
            }
            KeyCode::Char('e' | 'E') => {
                app.hitl_input_mode = HitlInputMode::ExplainReason;
                app.pending_hitl = Some(PendingHitlRequest::Permission { req, reply });
            }
            _ => {
                app.pending_hitl = Some(PendingHitlRequest::Permission { req, reply });
            }
        },
        PendingHitlRequest::SkillInstall { card, reply } => match key.code {
            KeyCode::Char('y' | 'Y') => {
                let _ = reply.send(PermissionDecision::AllowOnce);
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                let _ = reply.send(PermissionDecision::Deny);
            }
            KeyCode::Char('e' | 'E') => {
                app.hitl_input_mode = HitlInputMode::ExplainReason;
                app.pending_hitl = Some(PendingHitlRequest::SkillInstall { card, reply });
            }
            _ => {
                app.pending_hitl = Some(PendingHitlRequest::SkillInstall { card, reply });
            }
        },
        PendingHitlRequest::ExtensionInstall { card, reply } => match key.code {
            KeyCode::Char('y' | 'Y') => {
                let _ = reply.send(PermissionDecision::AllowOnce);
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                let _ = reply.send(PermissionDecision::Deny);
            }
            KeyCode::Char('e' | 'E') => {
                app.hitl_input_mode = HitlInputMode::ExplainReason;
                app.pending_hitl = Some(PendingHitlRequest::ExtensionInstall { card, reply });
            }
            _ => {
                app.pending_hitl = Some(PendingHitlRequest::ExtensionInstall { card, reply });
            }
        },
        PendingHitlRequest::AskUser { req, reply } => match key.code {
            KeyCode::Up => {
                if !req.options.is_empty() {
                    app.hitl_selected_option = if app.hitl_selected_option == 0 {
                        req.options.len() - 1
                    } else {
                        app.hitl_selected_option - 1
                    };
                }
                app.pending_hitl = Some(PendingHitlRequest::AskUser { req, reply });
            }
            KeyCode::Down => {
                if !req.options.is_empty() {
                    app.hitl_selected_option = (app.hitl_selected_option + 1) % req.options.len();
                }
                app.pending_hitl = Some(PendingHitlRequest::AskUser { req, reply });
            }
            KeyCode::Char('0') if req.allow_freeform => {
                app.hitl_input_mode = HitlInputMode::FreeformAnswer;
                app.pending_hitl = Some(PendingHitlRequest::AskUser { req, reply });
            }
            KeyCode::Enter => {
                if req.options.is_empty() {
                    app.hitl_input_mode = HitlInputMode::FreeformAnswer;
                    app.pending_hitl = Some(PendingHitlRequest::AskUser { req, reply });
                } else {
                    let idx = app.hitl_selected_option.min(req.options.len() - 1);
                    let _ = reply.send(UserAnswer {
                        selected_index: Some(idx),
                        text: req.options[idx].clone(),
                    });
                }
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                let n = c.to_digit(10).unwrap_or(0) as usize;
                if n >= 1 && n <= req.options.len() {
                    let _ = reply.send(UserAnswer {
                        selected_index: Some(n - 1),
                        text: req.options[n - 1].clone(),
                    });
                } else {
                    app.pending_hitl = Some(PendingHitlRequest::AskUser { req, reply });
                }
            }
            _ => {
                app.pending_hitl = Some(PendingHitlRequest::AskUser { req, reply });
            }
        },
        PendingHitlRequest::ReviewPlan {
            plan_md,
            plan_path,
            reply,
        } => match key.code {
            KeyCode::Char('a' | 'A') => {
                let _ = reply.send(PlanDecision::Approve);
            }
            KeyCode::Char('c' | 'C') | KeyCode::Esc => {
                let _ = reply.send(PlanDecision::Cancel);
            }
            KeyCode::Char('r' | 'R') => {
                app.hitl_input_mode = HitlInputMode::ReviseFeedback;
                app.pending_hitl = Some(PendingHitlRequest::ReviewPlan {
                    plan_md,
                    plan_path,
                    reply,
                });
            }
            KeyCode::Char('e' | 'E') => {
                let edit_path = plan_path.clone();
                app.pending_hitl = Some(PendingHitlRequest::ReviewPlan {
                    plan_md,
                    plan_path,
                    reply,
                });
                return Some(edit_path);
            }
            _ => {
                app.pending_hitl = Some(PendingHitlRequest::ReviewPlan {
                    plan_md,
                    plan_path,
                    reply,
                });
            }
        },
        PendingHitlRequest::ContinueBudget {
            kind,
            current,
            limit,
            reply,
        } => match key.code {
            KeyCode::Char('y' | 'Y' | 'c' | 'C') => {
                let _ = reply.send(true);
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                let _ = reply.send(false);
            }
            _ => {
                app.pending_hitl = Some(PendingHitlRequest::ContinueBudget {
                    kind,
                    current,
                    limit,
                    reply,
                });
            }
        },
    }
    None
}

struct PermissionRequestCopy;
impl PermissionRequestCopy {
    fn clone_req(r: &athena_types::PermissionRequest) -> athena_types::PermissionRequest {
        r.clone()
    }
}

fn submit_hitl_text(app: &mut TuiApp, text: String) {
    let mode = app.hitl_input_mode;
    app.hitl_input_mode = HitlInputMode::Shortcuts;
    let Some(pending) = app.pending_hitl.take() else {
        return;
    };
    match (mode, pending) {
        (HitlInputMode::ExplainReason, PendingHitlRequest::Permission { reply, .. })
        | (HitlInputMode::ExplainReason, PendingHitlRequest::SkillInstall { reply, .. })
        | (HitlInputMode::ExplainReason, PendingHitlRequest::ExtensionInstall { reply, .. }) => {
            if text.is_empty() {
                let _ = reply.send(PermissionDecision::Deny);
            } else {
                let _ = reply.send(PermissionDecision::DenyWithReason(text));
            }
        }
        (HitlInputMode::ReviseFeedback, PendingHitlRequest::ReviewPlan { reply, .. }) => {
            let _ = reply.send(PlanDecision::Revise(text));
        }
        (HitlInputMode::FreeformAnswer, PendingHitlRequest::AskUser { reply, .. }) => {
            let _ = reply.send(UserAnswer {
                selected_index: None,
                text,
            });
        }
        _ => {}
    }
}

enum CommandOutcome {
    Handled,
    RunPrompt(String),
    Quit,
    OpenSetup,
    OpenResumePicker,
    OpenExtBrowser,
}

#[allow(clippy::too_many_arguments)]
async fn handle_submitted_command(
    text: &str,
    config: &mut AthenaConfig,
    theme: &mut Theme,
    backend: &Arc<dyn ExecutionBackend>,
    store: &SessionStore,
    app: &mut TuiApp,
    conversation_history: &mut Vec<Message>,
    last_snapshot: &mut Option<String>,
    files_seen: &mut FileHashMap,
    active_turn: &Option<ActiveTurn>,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    lsp_manager: &athena_lsp::LspManagerHandle,
) -> Option<CommandOutcome> {
    if let Some(msg) = text
        .strip_prefix("/steer! ")
        .or_else(|| text.strip_prefix("!! "))
    {
        if let Some(at) = active_turn {
            at.handle.steer_hard(msg.trim());
            app.queued_steer = None;
            app.push_notice(
                format!("↳ interrupting immediately: \"{}\"", msg.trim()),
                NoticeLevel::Steer,
            );
        } else {
            app.push_notice("No active turn to interrupt.", NoticeLevel::Info);
        }
        return Some(CommandOutcome::Handled);
    }
    if let Some(msg) = text
        .strip_prefix("/steer ")
        .or_else(|| text.strip_prefix("! "))
    {
        if let Some(at) = active_turn {
            at.handle.steer_soft(msg.trim());
            app.queued_steer = Some(msg.trim().to_string());
        } else {
            app.push_notice(
                "No active turn; send as a normal prompt.",
                NoticeLevel::Info,
            );
        }
        return Some(CommandOutcome::Handled);
    }

    if !text.starts_with('/') {
        return None;
    }
    let mut parts = text.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    match cmd {
        "/exit" | "/quit" => Some(CommandOutcome::Quit),
        "/ext" => Some(CommandOutcome::OpenExtBrowser),
        "/memory" => {
            let sub = parts.next().unwrap_or("list");
            let rest = text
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
                        app.push_notice("No learned lessons recorded yet.", NoticeLevel::Info);
                    } else {
                        let lines: Vec<String> = all
                            .iter()
                            .map(|l| {
                                let scope = match l.scope {
                                    athena_types::LessonScope::Project => "proj",
                                    athena_types::LessonScope::Global => "glob",
                                };
                                format!(
                                    "  {} [{scope}] ({:.0}% conf, {}x) — {}",
                                    l.id,
                                    l.confidence * 100.0,
                                    l.times_applied,
                                    l.rule
                                )
                            })
                            .collect();
                        app.push_notice(
                            format!("Lessons ({}):\n{}", all.len(), lines.join("\n")),
                            NoticeLevel::Info,
                        );
                    }
                }
                "add" => {
                    if rest.is_empty() {
                        app.push_notice("Usage: /memory add <rule>", NoticeLevel::Warn);
                    } else {
                        match athena_core::LessonStore::add_lesson(
                            backend.root(),
                            athena_types::LessonScope::Project,
                            rest,
                            Vec::new(),
                            "user-added",
                        ) {
                            Ok(entry) => app.push_notice(
                                format!("Added lesson `{}`: {}", entry.id, entry.rule),
                                NoticeLevel::Info,
                            ),
                            Err(e) => app.push_notice(format!("Error: {e}"), NoticeLevel::Error),
                        }
                    }
                }
                "delete" => {
                    if rest.is_empty() {
                        app.push_notice("Usage: /memory delete <id>", NoticeLevel::Warn);
                    } else {
                        match athena_core::LessonStore::delete_lesson(backend.root(), rest) {
                            Ok(true) => app.push_notice(
                                format!("Deleted lesson `{rest}`."),
                                NoticeLevel::Info,
                            ),
                            Ok(false) => app.push_notice(
                                format!("Lesson `{rest}` not found."),
                                NoticeLevel::Warn,
                            ),
                            Err(e) => app.push_notice(format!("Error: {e}"), NoticeLevel::Error),
                        }
                    }
                }
                "clear" => match athena_core::LessonStore::clear_project(backend.root()) {
                    Ok(n) => app.push_notice(
                        format!("Cleared {n} project lesson(s)."),
                        NoticeLevel::Info,
                    ),
                    Err(e) => app.push_notice(format!("Error: {e}"), NoticeLevel::Error),
                },
                "promote" => {
                    if rest.is_empty() {
                        app.push_notice("Usage: /memory promote <id>", NoticeLevel::Warn);
                    } else {
                        match athena_core::LessonStore::promote_to_global(backend.root(), rest) {
                            Ok(Some(entry)) => app.push_notice(
                                format!("Promoted `{}` to global memory.", entry.id),
                                NoticeLevel::Info,
                            ),
                            Ok(None) => app.push_notice(
                                format!("Project lesson `{rest}` not found."),
                                NoticeLevel::Warn,
                            ),
                            Err(e) => app.push_notice(format!("Error: {e}"), NoticeLevel::Error),
                        }
                    }
                }
                other => app.push_notice(
                    format!(
                        "Unknown /memory subcommand `{other}`. Use list | add | delete | clear | promote."
                    ),
                    NoticeLevel::Warn,
                ),
            }
            Some(CommandOutcome::Handled)
        }
        "/remember" => {
            let slug = parts.next().unwrap_or("");
            let body = text
                .strip_prefix("/remember")
                .unwrap_or("")
                .trim()
                .strip_prefix(slug)
                .unwrap_or("")
                .trim();
            if slug.is_empty() || body.is_empty() {
                app.push_notice("Usage: /remember <slug> <instructions>", NoticeLevel::Warn);
            } else {
                match athena_core::crystallize_learned_skill(backend.root(), slug, body) {
                    Ok(path) => app.push_notice(
                        format!("Saved procedural skill at {}", path.display()),
                        NoticeLevel::Info,
                    ),
                    Err(e) => app.push_notice(format!("Error: {e}"), NoticeLevel::Error),
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/lsp" => {
            match parts.next().unwrap_or("status") {
                "status" => {
                    let statuses = lsp_manager.status_all().await;
                    if statuses.is_empty() {
                        app.push_notice(
                            format!(
                                "LSP: enabled={} inline={} timeout={}ms idle={}s — 0 servers spawned (lazy).",
                                config.lsp.enabled,
                                config.lsp.inline_diagnostics,
                                config.lsp.diagnostic_timeout_ms,
                                config.lsp.idle_shutdown_secs
                            ),
                            NoticeLevel::Info,
                        );
                    } else {
                        let mut lines = vec![format!("LSP servers ({}):", statuses.len())];
                        for s in statuses {
                            let pid = s.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
                            lines.push(format!(
                                "  {}  [{}]  pid={pid}  files={}  idle={}s  ({})",
                                s.language, s.status, s.open_files, s.idle_secs, s.command
                            ));
                        }
                        app.push_notice(lines.join("\n"), NoticeLevel::Info);
                    }
                }
                "restart" => {
                    lsp_manager.restart_all().await;
                    app.push_notice(
                        "Restarted LSP manager (cleared unavailable cache; will respawn lazily).",
                        NoticeLevel::Info,
                    );
                }
                "stop" => {
                    lsp_manager.shutdown_all().await;
                    app.push_notice("Stopped all active LSP servers.", NoticeLevel::Info);
                }
                other => {
                    app.push_notice(
                        format!("Unknown /lsp subcommand `{other}`. Use status | restart | stop."),
                        NoticeLevel::Warn,
                    );
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/sandbox" => {
            let mgr = athena_sandbox::SandboxManager::new(backend.root());
            match parts.next().unwrap_or("list") {
                "list" => {
                    let list = mgr.list();
                    let header = format!(
                        "Sandbox config: provider={} network={} timeout={}s mem={}MB",
                        config.sandbox.provider.as_str(),
                        config.sandbox.default_network,
                        config.sandbox.timeout_secs,
                        config.sandbox.memory_mb
                    );
                    if list.is_empty() {
                        app.push_notice(
                            format!("{header} — no active worktree sandboxes."),
                            NoticeLevel::Info,
                        );
                    } else {
                        let mut lines = vec![format!("{header} — {} active:", list.len())];
                        for sb in list {
                            let lbl = sb.label.as_deref().unwrap_or("-");
                            let sha = sb
                                .base_commit
                                .as_deref()
                                .map(|s| &s[..s.len().min(8)])
                                .unwrap_or("-");
                            lines.push(format!("  {}  {lbl}  @{sha}", sb.id));
                        }
                        app.push_notice(lines.join("\n"), NoticeLevel::Info);
                    }
                }
                "diff" | "inspect" => {
                    if let Some(id) = parts.next() {
                        match mgr.diff(id) {
                            Ok(diff) if diff.trim().is_empty() => {
                                app.push_notice(
                                    format!("Sandbox `{id}` has no uncommitted changes."),
                                    NoticeLevel::Info,
                                );
                            }
                            Ok(diff) => app.transcript.push(TranscriptEntry::Diff {
                                path: format!("sandbox:{id}"),
                                unified_diff: diff,
                                added: 0,
                                removed: 0,
                            }),
                            Err(e) => app.push_notice(
                                format!("sandbox diff error: {e}"),
                                NoticeLevel::Error,
                            ),
                        }
                    } else {
                        app.push_notice("Usage: /sandbox diff <id>", NoticeLevel::Warn);
                    }
                }
                "discard" => {
                    if let Some(id) = parts.next() {
                        match mgr.discard(id) {
                            Ok(()) => app.push_notice(
                                format!("Discarded sandbox `{id}`."),
                                NoticeLevel::Info,
                            ),
                            Err(e) => app.push_notice(
                                format!("sandbox discard error: {e}"),
                                NoticeLevel::Error,
                            ),
                        }
                    } else {
                        app.push_notice("Usage: /sandbox discard <id>", NoticeLevel::Warn);
                    }
                }
                "clean" => {
                    let removed = mgr.clean_all();
                    app.push_notice(
                        format!("Cleaned {removed} active sandbox(es)."),
                        NoticeLevel::Info,
                    );
                }
                other => {
                    app.push_notice(
                        format!(
                            "Unknown /sandbox subcommand `{other}`. Use list | diff <id> | discard <id> | clean."
                        ),
                        NoticeLevel::Warn,
                    );
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/plan" => {
            app.plan_mode = !app.plan_mode;
            app.push_notice(
                format!(
                    "Plan mode is now {}.",
                    if app.plan_mode { "ON" } else { "OFF" }
                ),
                NoticeLevel::Info,
            );
            Some(CommandOutcome::Handled)
        }
        "/copy" => {
            let mode = parts.next().unwrap_or("").trim().to_ascii_lowercase();
            match mode.as_str() {
                "" => {
                    if app.last_assistant_reply.trim().is_empty() {
                        app.status_toast = Some(("Nothing to copy yet.".into(), NoticeLevel::Warn));
                    } else {
                        let method = crate::clipboard::copy_to_clipboard(&app.last_assistant_reply);
                        app.status_toast = Some((
                            format!(
                                "Copied last reply ({} chars) via {method}.",
                                app.last_assistant_reply.chars().count()
                            ),
                            NoticeLevel::Info,
                        ));
                    }
                }
                "all" => {
                    let (md, count) = crate::clipboard::export_transcript_markdown(&app.transcript);
                    if count == 0 {
                        app.status_toast = Some(("Nothing to copy yet.".into(), NoticeLevel::Warn));
                    } else {
                        let method = crate::clipboard::copy_to_clipboard(&md);
                        app.status_toast = Some((
                            format!(
                                "Copied full conversation ({count} msgs, {} chars) via {method}.",
                                md.chars().count()
                            ),
                            NoticeLevel::Info,
                        ));
                    }
                }
                "code" => {
                    match crate::clipboard::extract_last_code_block(&app.last_assistant_reply) {
                        Some(code) => {
                            let method = crate::clipboard::copy_to_clipboard(&code);
                            app.status_toast = Some((
                                format!(
                                    "Copied last code block ({} chars) via {method}.",
                                    code.chars().count()
                                ),
                                NoticeLevel::Info,
                            ));
                        }
                        None => {
                            app.status_toast = Some((
                                "No fenced code block found in last reply.".into(),
                                NoticeLevel::Warn,
                            ));
                        }
                    }
                }
                other => {
                    app.status_toast = Some((
                        format!(
                            "Unknown /copy mode `{other}`. Use /copy, /copy all, or /copy code."
                        ),
                        NoticeLevel::Warn,
                    ));
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/export" => {
            let (md, count) = crate::clipboard::export_transcript_markdown(&app.transcript);
            if count == 0 {
                app.push_notice("Nothing to export yet.", NoticeLevel::Warn);
            } else {
                let target = match parts.next() {
                    Some(raw) if !raw.trim().is_empty() => {
                        let p = std::path::PathBuf::from(raw.trim());
                        if p.is_absolute() {
                            p
                        } else {
                            backend.root().join(p)
                        }
                    }
                    _ => backend
                        .root()
                        .join(".athena")
                        .join("sessions")
                        .join(&app.session_id)
                        .join("transcript.md"),
                };
                if let Some(parent) = target.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    app.push_notice(format!("Export failed: {e}"), NoticeLevel::Error);
                    return Some(CommandOutcome::Handled);
                }
                match std::fs::write(&target, &md) {
                    Ok(()) => app.push_notice(
                        format!(
                            "Exported conversation ({count} msgs, {} chars) to {}.",
                            md.chars().count(),
                            target.display()
                        ),
                        NoticeLevel::Info,
                    ),
                    Err(e) => app.push_notice(format!("Export failed: {e}"), NoticeLevel::Error),
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/mouse" => {
            toggle_mouse_capture(app);
            Some(CommandOutcome::Handled)
        }
        "/cost" => {
            let tok = app.session_usage.total.total_input() + app.session_usage.total.output;
            let mut schema_note = String::new();
            if config.tools.lazy_loading {
                let mut defs = ToolRegistry::with_defaults().definitions();
                defs.push(athena_core::load_tools_tool_def());
                let mut gs = athena_core::ToolGroupState::new(defs, &config.tools, false);
                if let Ok(saved) = store.get_enabled_tool_groups(&app.session_id) {
                    let _ = gs.activate_by_names(&saved);
                }
                let (active_tok, full_tok) = gs.schema_token_stats();
                let saved_tok = full_tok.saturating_sub(active_tok);
                schema_note = format!(
                    " | tool schemas: ~{active_tok} / ~{full_tok} tok (~{saved_tok} saved/step)"
                );
            }
            app.push_notice(
                format!(
                    "Session tokens: {} ({:.0}% cached) | cost: ${:.4} | saved: ~{:.0}% vs {}{schema_note}",
                    crate::renderer::format_tokens(tok),
                    app.session_usage.cache_hit_pct(),
                    app.session_usage.total.cost_usd,
                    app.session_usage.est_saved_pct(),
                    crate::renderer::short_model_name(&config.workspace.baseline_model)
                ),
                NoticeLevel::Info,
            );
            Some(CommandOutcome::Handled)
        }
        "/diff" => {
            let diffs = store.get_session_diffs(&app.session_id).unwrap_or_default();
            if diffs.is_empty() {
                let raw = backend.export_diff().await.unwrap_or_default();
                if raw.trim().is_empty() {
                    app.push_notice("No uncommitted diffs.", NoticeLevel::Info);
                } else {
                    app.transcript.push(TranscriptEntry::Diff {
                        path: "workspace".into(),
                        unified_diff: raw,
                        added: 0,
                        removed: 0,
                    });
                }
            } else {
                for d in diffs {
                    app.transcript.push(TranscriptEntry::Diff {
                        path: d.path,
                        unified_diff: d.unified_diff,
                        added: d.added,
                        removed: d.removed,
                    });
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/undo" => {
            if let Some(snap_id) = last_snapshot.clone() {
                match backend.rollback(&snap_id).await {
                    Ok(()) => {
                        app.push_notice(format!("Rolled back to `{snap_id}`."), NoticeLevel::Info)
                    }
                    Err(e) => app.push_notice(format!("Rollback failed: {e}"), NoticeLevel::Error),
                }
            } else {
                app.push_notice("No snapshot available to roll back.", NoticeLevel::Warn);
            }
            Some(CommandOutcome::Handled)
        }
        "/reload" => {
            match reload_chat_config(backend.root()) {
                Ok(new_cfg) => {
                    *config = new_cfg;
                    *theme = Theme::from_config(&config.cli);
                    app.coder_label = format!(
                        "{}/{}",
                        config.models.coder.provider.as_str(),
                        config.models.coder.model
                    );
                    app.tools_summary = tools_summary_label(config);
                    app.missing_api_key_hint =
                        compute_active_missing_api_key_hint(config, backend.root());
                    app.push_notice(
                        format!(
                            "Reloaded athena.toml — coder: {} · theme: {}",
                            app.coder_label, config.cli.theme
                        ),
                        NoticeLevel::Info,
                    );
                }
                Err(e) => app.push_notice(format!("Reload failed: {e}"), NoticeLevel::Error),
            }
            Some(CommandOutcome::Handled)
        }
        "/compact" => {
            if conversation_history.is_empty() {
                app.push_notice("No conversation history to compact yet.", NoticeLevel::Info);
            } else {
                let goal = store
                    .get_session(&app.session_id)
                    .ok()
                    .flatten()
                    .map(|s| s.task)
                    .unwrap_or_default();
                let mut meta = CheckpointMetadata {
                    original_goal: goal,
                    ..Default::default()
                };
                if let Ok(diffs) = store.get_session_diffs(&app.session_id) {
                    for d in diffs {
                        meta.modified_files.insert(d.path.clone());
                        meta.file_summaries
                            .insert(d.path, format!("+{} / -{} lines", d.added, d.removed));
                    }
                }
                match compact_session_history(
                    backend.root(),
                    &app.session_id,
                    conversation_history,
                    &meta,
                    config.context.keep_recent_turns,
                    None,
                ) {
                    Ok(outcome) => {
                        *conversation_history = outcome.compacted_history;
                        app.push_notice(
                            format!(
                                "◆ Compacted {} → {} tokens ({})",
                                crate::renderer::format_tokens(outcome.before_tokens),
                                crate::renderer::format_tokens(outcome.after_tokens),
                                outcome.checkpoint_path.display()
                            ),
                            NoticeLevel::Info,
                        );
                    }
                    Err(e) => {
                        app.push_notice(format!("Compaction failed: {e}"), NoticeLevel::Error)
                    }
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/clear" => {
            if active_turn.is_some() {
                app.push_notice(
                    "Cancel active turn first (Ctrl+C) before /clear.",
                    NoticeLevel::Warn,
                );
            } else {
                athena_core::clear_session_read_cache(&app.session_id);
                app.session_id = new_chat_session_id();
                app.transcript.clear();
                app.session_usage = Default::default();
                conversation_history.clear();
                *files_seen = Arc::new(Mutex::new(HashMap::new()));
                *last_snapshot = None;
                app.push_notice(
                    format!("Started fresh session `{}`.", app.session_id),
                    NoticeLevel::Info,
                );
            }
            Some(CommandOutcome::Handled)
        }
        "/setup" => {
            if active_turn.is_some() {
                app.push_notice(
                    "Cancel active turn first (Ctrl+C) before /setup.",
                    NoticeLevel::Warn,
                );
                Some(CommandOutcome::Handled)
            } else {
                Some(CommandOutcome::OpenSetup)
            }
        }
        "/resume" => {
            if let Some(id) = parts.next() {
                match load_session_into_tui(store, id, app) {
                    Ok(Some((snap, hist, usage))) => {
                        *last_snapshot = snap;
                        *conversation_history = hist;
                        app.session_usage = usage;
                    }
                    Ok(None) => {
                        app.push_notice(format!("Session `{id}` not found."), NoticeLevel::Warn)
                    }
                    Err(e) => app.push_notice(e, NoticeLevel::Error),
                }
                Some(CommandOutcome::Handled)
            } else {
                Some(CommandOutcome::OpenResumePicker)
            }
        }
        "/model" => {
            let role_opt = parts.next();
            let spec_opt = parts.next();
            if let (Some(role), Some(spec)) = (role_opt, spec_opt) {
                if let Some((prov, model)) = crate::chat::parse_model_spec(spec) {
                    crate::chat::apply_role_model(config, role, prov.clone(), model.clone());
                    if role.eq_ignore_ascii_case("coder") {
                        app.coder_label = format!("{}/{model}", prov.as_str());
                    }
                    app.push_notice(
                        format!("Updated `{role}` → {}/{model}", prov.as_str()),
                        NoticeLevel::Info,
                    );
                } else {
                    app.push_notice(
                        "Expected format: /model <role> <provider/model>",
                        NoticeLevel::Warn,
                    );
                }
            } else {
                app.push_notice(
                    format!(
                        "coder: {} (pass /model <role> <provider/model> to switch)",
                        app.coder_label
                    ),
                    NoticeLevel::Info,
                );
            }
            Some(CommandOutcome::Handled)
        }
        "/btw" => {
            let q = text.strip_prefix("/btw").unwrap_or("").trim().to_string();
            if q.is_empty() {
                app.push_notice("Usage: /btw <question>", NoticeLevel::Info);
            } else {
                let secrets = DotEnvSecretResolver::load(backend.root());
                let tools = Arc::new(ToolRegistry::with_defaults());
                let verifier = Arc::new(AutoVerifierHook::new(
                    config.verifiers.clone(),
                    config.context.max_tool_output_chars,
                ));
                match WorkflowEngine::from_config(config.clone(), &secrets, tools, verifier) {
                    Ok(engine) => {
                        app.btw_in_flight = true;
                        let be = Arc::clone(backend);
                        let sid = app.session_id.clone();
                        let snap = conversation_history.clone();
                        let sink = Arc::new(UnboundedEventSink {
                            tx: event_tx.clone(),
                        });
                        let tx_err = event_tx.clone();
                        tokio::spawn(async move {
                            if let Err(e) = engine
                                .run_btw(be, &sid, &q, &snap, sink, CancellationToken::new())
                                .await
                            {
                                let _ = tx_err.send(AgentEvent::BtwAnswered {
                                    question: q,
                                    answer: format!("Error: {}", e.format_clean()),
                                    usage: Default::default(),
                                });
                            }
                        });
                    }
                    Err(e) => app.push_notice(
                        format!("btw error: {}", e.format_clean()),
                        NoticeLevel::Error,
                    ),
                }
            }
            Some(CommandOutcome::Handled)
        }
        "/help" => {
            app.push_notice(
                "Keys: Enter send · Shift+Enter newline · @ context · / cmd · Ctrl+O details · PgUp/Dn scroll · Shift+Drag copy text · Ctrl+C cancel",
                NoticeLevel::Info,
            );
            Some(CommandOutcome::Handled)
        }
        _ => {
            let ext_slug = cmd.trim_start_matches('/');
            let matched = athena_ext::ExtensionManager::discover(backend.root())
                .slash_commands()
                .into_iter()
                .find(|c| c.name.eq_ignore_ascii_case(ext_slug));
            if let Some(ext_cmd) = matched {
                let rest = text.strip_prefix(cmd).unwrap_or("").trim();
                let expanded = if rest.is_empty() {
                    ext_cmd.prompt
                } else {
                    format!("{}\n\n{rest}", ext_cmd.prompt)
                };
                Some(CommandOutcome::RunPrompt(expanded))
            } else {
                app.push_notice(
                    format!("Unknown command `{cmd}`. Type / for autocomplete."),
                    NoticeLevel::Warn,
                );
                Some(CommandOutcome::Handled)
            }
        }
    }
}

fn load_recent_session_tuples(store: &SessionStore) -> Vec<(String, String, String)> {
    store
        .list_sessions(25)
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let badge = status_badge(s.status).to_string();
            let short_task: String = s
                .task
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(48)
                .collect();
            (s.id, badge, short_task)
        })
        .collect()
}

type LoadedSession = (Option<String>, Vec<Message>, athena_types::SessionUsage);

fn load_session_into_tui(
    store: &SessionStore,
    sid: &str,
    app: &mut TuiApp,
) -> Result<Option<LoadedSession>, String> {
    let Some(summary) = store.get_session(sid).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let raw_with_nodes = store
        .get_session_messages_with_nodes(sid)
        .unwrap_or_default();
    let (hist, user_prompts) = split_active_history(&raw_with_nodes);
    app.composer.push_history_entries(&user_prompts);
    app.session_id = summary.id.clone();
    app.transcript.clear();

    let est_tokens = estimate_messages_tokens(&hist);
    let turns = extract_replay_turns(&raw_with_nodes);
    let shown_start = turns.len().saturating_sub(6);
    app.push_notice(
        format!(
            "── Resumed {} (showing last {} of {} msgs · ~{} est. tokens) ──",
            summary.id,
            turns.len().saturating_sub(shown_start),
            hist.len(),
            crate::renderer::format_tokens(est_tokens)
        ),
        NoticeLevel::Info,
    );
    for turn in &turns[shown_start..] {
        if !turn.user_text.is_empty() {
            app.transcript.push(TranscriptEntry::User {
                text: turn.user_text.clone(),
                chips: Vec::new(),
            });
        }
        if !turn.tools.is_empty() || !turn.assistant_text.trim().is_empty() {
            app.transcript.push(TranscriptEntry::NodeBanner {
                label: "athena".to_string(),
            });
        }
        if !turn.tools.is_empty() {
            let all_ok = turn.tools.iter().all(|t| t.ok);
            let names: Vec<String> = turn.tools.iter().take(5).map(|t| t.name.clone()).collect();
            app.push_notice(
                format!(
                    "  · {} tools: {} {}",
                    turn.tools.len(),
                    names.join(", "),
                    if all_ok { "✓" } else { "✗" }
                ),
                NoticeLevel::Info,
            );
        }
        if !turn.assistant_text.trim().is_empty() {
            app.transcript.push(TranscriptEntry::Assistant {
                text: turn.assistant_text.clone(),
            });
        }
    }
    if est_tokens > 16_000 {
        app.push_notice(
            "ℹ Session context is large — run /compact to speed up turns and save tokens.",
            NoticeLevel::Warn,
        );
    }
    app.jump_to_bottom();
    Ok(Some((summary.snapshot_id, hist, summary.usage)))
}
