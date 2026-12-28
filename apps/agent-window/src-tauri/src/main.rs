mod commands;
mod hitl;
mod state;

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use state::AppState;

#[derive(Debug, Parser)]
#[command(name = "athena-window", about = "Athena Desktop Agent Window")]
struct CliArgs {
    /// Workspace directory to open.
    #[arg(long)]
    workspace: Option<PathBuf>,

    /// Optional session ID to resume on launch.
    #[arg(long)]
    session: Option<String>,

    /// Optional deep-link URL (`athena://ext/install?...`).
    #[arg(value_name = "URL")]
    deep_link: Option<String>,
}

fn main() {
    let args = CliArgs::parse();
    let initial_workspace = args
        .workspace
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let app_state = Arc::new(
        AppState::new(initial_workspace, args.session, args.deep_link)
            .expect("failed to initialize Athena Window state"),
    );

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            // session
            commands::session::get_workspace_info,
            commands::session::set_workspace,
            commands::session::new_session,
            commands::session::start_turn,
            commands::session::steer_turn,
            commands::session::cancel_turn,
            commands::session::run_btw,
            commands::session::respond_hitl,
            commands::session::list_sessions,
            commands::session::resume_session,
            commands::session::compact_session,
            commands::session::export_session,
            commands::session::rollback_session,
            // context
            commands::context::workspace_index,
            commands::context::resolve_attachments,
            // monitor
            commands::monitor::get_telemetry,
            commands::monitor::list_sandboxes,
            commands::monitor::sandbox_diff,
            commands::monitor::promote_sandbox,
            commands::monitor::discard_sandbox,
            commands::monitor::lsp_status,
            commands::monitor::lsp_restart,
            commands::monitor::list_memory_lessons,
            commands::monitor::add_memory_lesson,
            commands::monitor::delete_memory_lesson,
            commands::monitor::promote_memory_lesson,
            commands::monitor::list_session_blobs,
            commands::monitor::read_session_blob,
            // extensions
            commands::extensions::list_extensions_and_skills,
            commands::extensions::stage_extension,
            commands::extensions::install_extension,
            commands::extensions::toggle_extension,
            commands::extensions::remove_extension_or_skill,
            commands::extensions::open_in_editor,
            // config & OS keychain
            commands::config::read_config,
            commands::config::write_config,
            commands::config::write_config_json,
            commands::config::keychain_status,
            commands::config::keychain_set,
            commands::config::keychain_delete,
            commands::config::validate_model,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Athena Window");
}
