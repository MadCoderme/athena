use std::sync::Arc;
use std::time::Instant;

use athena_providers::{ChatRequest, ProviderRegistry};
use athena_types::{AthenaConfig, ConfigOverrides, Message, ModelRole};
use futures_util::StreamExt;
use serde::Serialize;
use tauri::State;
use tokio_util::sync::CancellationToken;

use crate::commands::session::CustomColorsDto;
use crate::state::{
    AppState, KNOWN_API_KEYS, KeychainKeyStatus, KeychainSecretResolver, keychain_delete_secret,
    keychain_set_secret, keychain_status_for,
};

#[derive(Debug, Clone, Serialize)]
pub struct ConfigPayload {
    pub toml: String,
    pub path: String,
    pub theme: String,
    pub custom_colors: CustomColorsDto,
    pub config_json: serde_json::Value,
}

fn payload_from_ctx(path: &std::path::Path, toml: String, cfg: &AthenaConfig) -> ConfigPayload {
    let config_json = serde_json::to_value(cfg).unwrap_or(serde_json::Value::Null);
    ConfigPayload {
        toml,
        path: path.display().to_string(),
        theme: cfg.cli.theme.clone(),
        custom_colors: CustomColorsDto {
            accent: cfg.cli.colors.accent.clone(),
            cream: cfg.cli.colors.cream.clone(),
            bg: cfg.cli.colors.bg.clone(),
            surface: cfg.cli.colors.surface.clone(),
        },
        config_json,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelValidationResult {
    pub ok: bool,
    pub role: String,
    pub model: String,
    pub latency_ms: u64,
    pub message: String,
}

#[tauri::command]
pub async fn read_config(state: State<'_, Arc<AppState>>) -> Result<ConfigPayload, String> {
    let ctx = state.workspace.read().await;
    let path = ctx.root.join("athena.toml");
    let toml = if path.exists() {
        std::fs::read_to_string(&path).map_err(|e| e.to_string())?
    } else {
        toml::to_string_pretty(&ctx.config).map_err(|e| e.to_string())?
    };
    Ok(payload_from_ctx(&path, toml, &ctx.config))
}

#[tauri::command]
pub async fn write_config(
    state: State<'_, Arc<AppState>>,
    toml: String,
) -> Result<ConfigPayload, String> {
    // Parse & validate strictly before persisting.
    let parsed: AthenaConfig =
        toml::from_str(&toml).map_err(|e| format!("invalid TOML syntax: {e}"))?;
    parsed.validate().map_err(|e| e.to_string())?;

    let mut ctx = state.workspace.write().await;
    let path = ctx.root.join("athena.toml");
    std::fs::write(&path, &toml).map_err(|e| e.to_string())?;
    let user_cfg = AthenaConfig::default_user_config_path();
    let reloaded = AthenaConfig::load(&ctx.root, user_cfg.as_deref(), &ConfigOverrides::default())
        .unwrap_or(parsed);
    ctx.config = reloaded;

    Ok(payload_from_ctx(&path, toml, &ctx.config))
}

#[tauri::command]
pub async fn write_config_json(
    state: State<'_, Arc<AppState>>,
    config: AthenaConfig,
) -> Result<ConfigPayload, String> {
    config.validate().map_err(|e| e.to_string())?;
    let rendered_toml =
        toml::to_string_pretty(&config).map_err(|e| format!("failed to serialize TOML: {e}"))?;
    let mut ctx = state.workspace.write().await;
    let path = ctx.root.join("athena.toml");
    std::fs::write(&path, &rendered_toml).map_err(|e| e.to_string())?;
    let user_cfg = AthenaConfig::default_user_config_path();
    let reloaded = AthenaConfig::load(&ctx.root, user_cfg.as_deref(), &ConfigOverrides::default())
        .unwrap_or(config);
    ctx.config = reloaded;

    Ok(payload_from_ctx(&path, rendered_toml, &ctx.config))
}

#[tauri::command]
pub async fn keychain_status(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<KeychainKeyStatus>, String> {
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    Ok(KNOWN_API_KEYS
        .iter()
        .map(|(env_var, label)| keychain_status_for(env_var, label, &root))
        .collect())
}

#[tauri::command]
pub async fn keychain_set(
    state: State<'_, Arc<AppState>>,
    env_var: String,
    value: String,
) -> Result<KeychainKeyStatus, String> {
    let trimmed_var = env_var.trim();
    if trimmed_var.is_empty()
        || !trimmed_var
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("invalid environment variable name".to_string());
    }
    if value.trim().is_empty() {
        return Err("API key value must not be empty".to_string());
    }
    keychain_set_secret(trimmed_var, value.trim())?;
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let label = KNOWN_API_KEYS
        .iter()
        .find(|(k, _)| *k == trimmed_var)
        .map(|(_, l)| *l)
        .unwrap_or(trimmed_var);
    Ok(keychain_status_for(trimmed_var, label, &root))
}

#[tauri::command]
pub async fn keychain_delete(
    state: State<'_, Arc<AppState>>,
    env_var: String,
) -> Result<KeychainKeyStatus, String> {
    let trimmed_var = env_var.trim();
    keychain_delete_secret(trimmed_var)?;
    let root = {
        let ctx = state.workspace.read().await;
        ctx.root.clone()
    };
    let label = KNOWN_API_KEYS
        .iter()
        .find(|(k, _)| *k == trimmed_var)
        .map(|(_, l)| *l)
        .unwrap_or(trimmed_var);
    Ok(keychain_status_for(trimmed_var, label, &root))
}

#[tauri::command]
pub async fn validate_model(
    state: State<'_, Arc<AppState>>,
    role: String,
) -> Result<ModelValidationResult, String> {
    let (config, root) = {
        let ctx = state.workspace.read().await;
        (ctx.config.clone(), ctx.root.clone())
    };
    let (model_role, model_cfg) = match role.trim().to_ascii_lowercase().as_str() {
        "scout" => (ModelRole::Scout, config.models.scout.clone()),
        "escalate" => (ModelRole::Escalate, config.models.escalate.clone()),
        "verify" => (ModelRole::Verify, config.models.verify.clone()),
        "vision" => (ModelRole::Vision, config.models.vision.clone()),
        "btw" => (ModelRole::Btw, config.models.btw.clone()),
        _ => (ModelRole::Coder, Some(config.models.coder.clone())),
    };
    let Some(cfg) = model_cfg else {
        return Ok(ModelValidationResult {
            ok: false,
            role,
            model: String::new(),
            latency_ms: 0,
            message: "role is not configured".to_string(),
        });
    };
    let secrets = KeychainSecretResolver::load(&root);
    let registry = ProviderRegistry::with_defaults();
    let provider = match registry.create(&cfg, &secrets, athena_providers::PricingTable::default())
    {
        Ok(p) => p,
        Err(e) => {
            return Ok(ModelValidationResult {
                ok: false,
                role: model_role.as_str().to_string(),
                model: cfg.model,
                latency_ms: 0,
                message: e.format_clean(),
            });
        }
    };
    let req = ChatRequest {
        model: cfg.model.clone(),
        messages: vec![Message::user_text("Reply with OK.")],
        tools: Vec::new(),
        max_tokens: Some(8),
        temperature: Some(0.0),
        prompt_cache_align: false,
    };
    let t0 = Instant::now();
    match provider.stream_chat(req, CancellationToken::new()).await {
        Ok(mut stream) => {
            let mut first_err = None;
            while let Some(item) = stream.next().await {
                if let Err(e) = item {
                    first_err = Some(e.format_clean());
                    break;
                }
            }
            let latency_ms = t0.elapsed().as_millis() as u64;
            if let Some(err) = first_err {
                Ok(ModelValidationResult {
                    ok: false,
                    role: model_role.as_str().to_string(),
                    model: cfg.model,
                    latency_ms,
                    message: err,
                })
            } else {
                Ok(ModelValidationResult {
                    ok: true,
                    role: model_role.as_str().to_string(),
                    model: cfg.model,
                    latency_ms,
                    message: "Connected successfully".to_string(),
                })
            }
        }
        Err(e) => Ok(ModelValidationResult {
            ok: false,
            role: model_role.as_str().to_string(),
            model: cfg.model,
            latency_ms: t0.elapsed().as_millis() as u64,
            message: e.format_clean(),
        }),
    }
}
