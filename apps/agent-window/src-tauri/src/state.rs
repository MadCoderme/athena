use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use athena_core::{ExecutionBackend, LocalBackend, SessionStore, TurnHandle};
use athena_lsp::LspManagerHandle;
use athena_tools::FileHashMap;
use athena_types::{AthenaConfig, ConfigOverrides, Message, SecretResolver, SessionUsage};
use serde::Serialize;
use tokio::sync::{Mutex as AsyncMutex, RwLock, oneshot};

use crate::hitl::HitlResponse;

pub const KEYRING_SERVICE: &str = "dev.odysseyai.athena";

pub const KNOWN_API_KEYS: &[(&str, &str)] = &[
    ("ANTHROPIC_API_KEY", "Anthropic"),
    ("OPENAI_API_KEY", "OpenAI"),
    ("OPENROUTER_API_KEY", "OpenRouter"),
    ("GEMINI_API_KEY", "Gemini"),
    ("GROQ_API_KEY", "Groq"),
    ("ODYSSEY_API_KEY", "Odyssey Atlas"),
];

#[derive(Debug, Clone, Serialize)]
pub struct KeychainKeyStatus {
    pub env_var: String,
    pub label: String,
    pub configured: bool,
    pub source: &'static str,
    pub last4: Option<String>,
}

/// Masks a secret value so raw credentials NEVER cross the IPC boundary.
pub fn mask_last4(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() >= 8 {
        Some(chars[chars.len() - 4..].iter().collect())
    } else {
        None
    }
}

pub fn load_dotenv_map(root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(content) = std::fs::read_to_string(root.join(".env")) else {
        return map;
    };
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'');
        if !key.is_empty() && !val.is_empty() {
            map.insert(key.to_string(), val.to_string());
        }
    }
    map
}

fn keyring_get(env_var: &str) -> Option<String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, env_var).ok()?;
    entry.get_password().ok().filter(|v| !v.is_empty())
}

pub fn keychain_set_secret(env_var: &str, value: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, env_var)
        .map_err(|e| format!("keychain init error: {e}"))?;
    entry
        .set_password(value)
        .map_err(|e| format!("keychain write error: {e}"))
}

pub fn keychain_delete_secret(env_var: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, env_var)
        .map_err(|e| format!("keychain init error: {e}"))?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("keychain delete error: {e}")),
    }
}

pub fn keychain_status_for(env_var: &str, label: &str, root: &Path) -> KeychainKeyStatus {
    if let Some(val) = keyring_get(env_var) {
        return KeychainKeyStatus {
            env_var: env_var.to_string(),
            label: label.to_string(),
            configured: true,
            source: "keychain",
            last4: mask_last4(&val),
        };
    }
    if let Some(val) = load_dotenv_map(root).get(env_var) {
        return KeychainKeyStatus {
            env_var: env_var.to_string(),
            label: label.to_string(),
            configured: true,
            source: "dotenv",
            last4: mask_last4(val),
        };
    }
    if let Ok(val) = std::env::var(env_var)
        && !val.trim().is_empty()
    {
        return KeychainKeyStatus {
            env_var: env_var.to_string(),
            label: label.to_string(),
            configured: true,
            source: "env",
            last4: mask_last4(&val),
        };
    }
    KeychainKeyStatus {
        env_var: env_var.to_string(),
        label: label.to_string(),
        configured: false,
        source: "none",
        last4: None,
    }
}

/// Resolves BYOK API keys in priority order:
/// OS Keychain (`keyring`) -> workspace `.env` -> process environment variable.
pub struct KeychainSecretResolver {
    dotenv: HashMap<String, String>,
}

impl KeychainSecretResolver {
    pub fn load(workspace_root: &Path) -> Self {
        Self {
            dotenv: load_dotenv_map(workspace_root),
        }
    }
}

impl SecretResolver for KeychainSecretResolver {
    fn resolve(&self, env_var: &str) -> Option<String> {
        if let Some(val) = keyring_get(env_var) {
            return Some(val);
        }
        if let Some(val) = self.dotenv.get(env_var)
            && !val.is_empty()
        {
            return Some(val.clone());
        }
        std::env::var(env_var).ok().filter(|v| !v.is_empty())
    }
}

pub fn new_session_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("gui-{millis}")
}

pub fn detect_git_branch(root: &Path) -> Option<String> {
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

pub fn load_workspace_config(root: &Path) -> AthenaConfig {
    let user_cfg = AthenaConfig::default_user_config_path();
    AthenaConfig::load(root, user_cfg.as_deref(), &ConfigOverrides::default()).unwrap_or_default()
}

pub struct WorkspaceContext {
    pub root: PathBuf,
    pub git_branch: Option<String>,
    pub config: AthenaConfig,
    pub backend: Arc<dyn ExecutionBackend>,
    pub lsp: LspManagerHandle,
    pub files_seen: FileHashMap,
    pub last_verifier_errors: Arc<Mutex<Option<String>>>,
    pub session_id: String,
    pub history: Vec<Message>,
    pub last_snapshot: Option<String>,
    pub session_usage: SessionUsage,
}

impl WorkspaceContext {
    pub fn open(root: PathBuf, session_override: Option<String>) -> Result<Self, String> {
        let canonical = root.canonicalize().unwrap_or(root);
        let config = load_workspace_config(&canonical);
        let backend: Arc<dyn ExecutionBackend> =
            Arc::new(LocalBackend::new(&canonical).map_err(|e| e.to_string())?);
        let lsp = LspManagerHandle::new(canonical.clone(), config.lsp.clone());
        let git_branch = detect_git_branch(&canonical);
        let session_id = session_override.unwrap_or_else(new_session_id);

        Ok(Self {
            root: canonical,
            git_branch,
            config,
            backend,
            lsp,
            files_seen: Arc::new(Mutex::new(HashMap::new())),
            last_verifier_errors: Arc::new(Mutex::new(None)),
            session_id,
            history: Vec::new(),
            last_snapshot: None,
            session_usage: SessionUsage::default(),
        })
    }

    pub fn open_store(&self) -> Result<SessionStore, String> {
        SessionStore::open_in_workspace(&self.root).map_err(|e| e.to_string())
    }
}

pub struct AppState {
    pub workspace: RwLock<WorkspaceContext>,
    pub active_turn: AsyncMutex<Option<TurnHandle>>,
    pub pending_hitl: Mutex<HashMap<String, oneshot::Sender<HitlResponse>>>,
    pub deep_link: Option<String>,
}

impl AppState {
    pub fn new(
        initial_workspace: PathBuf,
        initial_session: Option<String>,
        deep_link: Option<String>,
    ) -> Result<Self, String> {
        let ctx = WorkspaceContext::open(initial_workspace, initial_session)?;
        Ok(Self {
            workspace: RwLock::new(ctx),
            active_turn: AsyncMutex::new(None),
            pending_hitl: Mutex::new(HashMap::new()),
            deep_link,
        })
    }
}
