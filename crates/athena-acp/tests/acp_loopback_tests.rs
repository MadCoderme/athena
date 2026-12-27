use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use athena_acp::{AcpClient, AcpServer, MockEchoAcpBackend, SessionUpdate};
use athena_core::{AutoPolicyHandler, CoreError, InteractionHandler};
use athena_types::{AcpSubagentConfig, PermissionDecision, PermissionRequest};
use tokio_util::sync::CancellationToken;

fn locate_or_build_athena_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ws_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root");
    let bin = ws_root.join("target").join("debug").join("athena");
    if bin.is_file() {
        return bin;
    }
    let status = Command::new("cargo")
        .args(["build", "-p", "athena-cli", "--bin", "athena", "--offline"])
        .current_dir(ws_root)
        .status()
        .expect("build athena bin");
    assert!(status.success(), "failed to build athena binary");
    bin
}

struct RecordingHandler {
    allow: bool,
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl InteractionHandler for RecordingHandler {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        self.seen.lock().expect("lock").push(req.action_summary);
        if self.allow {
            Ok(PermissionDecision::AllowOnce)
        } else {
            Ok(PermissionDecision::Deny)
        }
    }

    async fn confirm_skill_install(
        &self,
        _card: athena_types::SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        Ok(PermissionDecision::Deny)
    }

    async fn ask_user(
        &self,
        _q: athena_types::UserQuestion,
    ) -> Result<athena_types::UserAnswer, CoreError> {
        Ok(athena_types::UserAnswer {
            text: String::new(),
            selected_index: None,
        })
    }

    async fn review_plan(
        &self,
        _plan_md: &str,
        _plan_path: &std::path::Path,
    ) -> Result<athena_types::PlanDecision, CoreError> {
        Ok(athena_types::PlanDecision::Approve)
    }
}

#[tokio::test]
async fn stdio_loopback_with_real_athena_acp_mock_binary() {
    let bin = locate_or_build_athena_bin();
    let cfg = AcpSubagentConfig {
        kind: "acp".into(),
        command: bin.display().to_string(),
        args: vec!["acp".into(), "--mock".into()],
        mode: Some("plan".into()),
        model: Some("claude-sonnet-4".into()),
        thought_level: Some("low".into()),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let client = AcpClient::spawn(&cfg, dir.path()).await.expect("spawn");

    let init = client.initialize().await.expect("initialize");
    assert_eq!(init.agent_info.name, "athena-mock");

    let sess = client.session_new(dir.path()).await.expect("session/new");
    client
        .set_mode(&sess.session_id, "plan")
        .await
        .expect("set_mode");
    client
        .set_config_option(&sess.session_id, "model", "test-model")
        .await
        .expect("set_config_option");

    let mut updates = Vec::new();
    let res = client
        .prompt(
            &sess.session_id,
            "hello acp",
            Arc::new(AutoPolicyHandler::workspace_default()),
            CancellationToken::new(),
            |u| updates.push(u),
        )
        .await
        .expect("prompt");

    assert_eq!(res.stop_reason, "end_turn");
    assert!(updates.iter().any(|u| matches!(
        u,
        SessionUpdate::AgentMessageChunk { text }
            if text.contains("echo[plan model=test-model]: hello acp")
    )));
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::ToolCall { .. }))
    );

    client.shutdown().await;
}

#[tokio::test]
async fn duplex_session_cancel_aborts_slow_prompt_promptly() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);

    let server_task = tokio::spawn(async move {
        let _ = AcpServer::serve(sr, sw, Arc::new(MockEchoAcpBackend::default())).await;
    });

    let client = AcpClient::from_streams(cr, cw);
    client.initialize().await.expect("init");
    let sess = client
        .session_new(&PathBuf::from("/tmp"))
        .await
        .expect("new");

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        cancel_trigger.cancel();
    });

    let res = tokio::time::timeout(
        Duration::from_secs(3),
        client.prompt(
            &sess.session_id,
            "[SLOW] wait forever",
            Arc::new(AutoPolicyHandler::workspace_default()),
            cancel,
            |_| {},
        ),
    )
    .await
    .expect("prompt should cancel promptly")
    .expect("rpc ok");

    assert_eq!(res.stop_reason, "cancelled");
    drop(client);
    let _ = server_task.await;
}

#[tokio::test]
async fn duplex_bidirectional_request_permission_routes_through_interaction_handler() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);

    let server_task = tokio::spawn(async move {
        let _ = AcpServer::serve(sr, sw, Arc::new(MockEchoAcpBackend::default())).await;
    });

    let client = AcpClient::from_streams(cr, cw);
    client.initialize().await.expect("init");
    let sess = client
        .session_new(&PathBuf::from("/tmp"))
        .await
        .expect("new");

    let handler = Arc::new(RecordingHandler {
        allow: true,
        seen: Mutex::new(Vec::new()),
    });
    let mut text = String::new();
    let res = client
        .prompt(
            &sess.session_id,
            "[ASK_PERMISSION] check",
            handler.clone(),
            CancellationToken::new(),
            |u| {
                if let SessionUpdate::AgentMessageChunk { text: t } = u {
                    text.push_str(&t);
                }
            },
        )
        .await
        .expect("prompt");

    assert_eq!(res.stop_reason, "end_turn");
    assert!(text.contains("permission:allowed"), "got: {text}");
    assert_eq!(
        handler.seen.lock().expect("lock").as_slice(),
        ["run mock command"]
    );

    drop(client);
    let _ = server_task.await;
}
