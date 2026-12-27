use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use athena_types::{ModelConfig, ProviderKind, SecretResolver};
use reqwest::Client;

use crate::anthropic::AnthropicAdapter;
use crate::gemini::GeminiAdapter;
use crate::groq::GroqAdapter;
use crate::openai::OpenAiCompatAdapter;
use crate::openrouter::OpenRouterAdapter;
use crate::pricing::PricingTable;
use crate::{ProviderAdapter, ProviderError};

/// Factory trait for constructing a [`ProviderAdapter`] from configuration.
pub trait ProviderFactory: Send + Sync {
    fn create(
        &self,
        cfg: &ModelConfig,
        secrets: &dyn SecretResolver,
        pricing: PricingTable,
    ) -> Result<Arc<dyn ProviderAdapter>, ProviderError>;
}

struct ClosureFactory<F>(F);

impl<F> ProviderFactory for ClosureFactory<F>
where
    F: Fn(
            &ModelConfig,
            &dyn SecretResolver,
            PricingTable,
        ) -> Result<Arc<dyn ProviderAdapter>, ProviderError>
        + Send
        + Sync,
{
    fn create(
        &self,
        cfg: &ModelConfig,
        secrets: &dyn SecretResolver,
        pricing: PricingTable,
    ) -> Result<Arc<dyn ProviderAdapter>, ProviderError> {
        (self.0)(cfg, secrets, pricing)
    }
}

/// Extensible registry mapping provider names to [`ProviderFactory`] implementations.
#[derive(Default)]
pub struct ProviderRegistry {
    factories: BTreeMap<String, Arc<dyn ProviderFactory>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry preloaded with all built-in providers:
    /// `openai-compat`, `ollama`, `anthropic`, `gemini`, `openrouter`, `groq`.
    pub fn with_defaults() -> Self {
        let mut reg = Self::new();

        reg.register_fn("openai-compat", |cfg, secrets, pricing| {
            let api_key = resolve_required_key(cfg, secrets)?;
            let client = default_http_client()?;
            Ok(Arc::new(OpenAiCompatAdapter::with_headers(
                client,
                resolve_base_url(cfg)?,
                Some(api_key),
                pricing,
                ProviderKind::OpenAiCompat,
                true,
                cfg.extra_headers.clone(),
            )))
        });

        reg.register_fn("ollama", |cfg, secrets, pricing| {
            let api_key = cfg.resolve_api_key(secrets);
            let client = default_http_client()?;
            Ok(Arc::new(OpenAiCompatAdapter::with_headers(
                client,
                resolve_base_url(cfg)?,
                api_key,
                pricing,
                ProviderKind::Ollama,
                false,
                cfg.extra_headers.clone(),
            )))
        });

        reg.register_fn("anthropic", |cfg, secrets, pricing| {
            let api_key = resolve_required_key(cfg, secrets)?;
            let client = default_http_client()?;
            Ok(Arc::new(AnthropicAdapter::new(
                client,
                resolve_base_url(cfg)?,
                api_key,
                pricing,
            )))
        });

        reg.register_fn("gemini", |cfg, secrets, pricing| {
            let api_key = resolve_required_key(cfg, secrets)?;
            let client = default_http_client()?;
            Ok(Arc::new(GeminiAdapter::new(
                client,
                resolve_base_url(cfg)?,
                api_key,
                pricing,
            )))
        });

        reg.register_fn("openrouter", |cfg, secrets, pricing| {
            let api_key = resolve_required_key(cfg, secrets)?;
            let client = default_http_client()?;
            Ok(Arc::new(OpenRouterAdapter::new(
                client,
                resolve_base_url(cfg)?,
                api_key,
                pricing,
                cfg.extra_headers.clone(),
            )))
        });

        reg.register_fn("groq", |cfg, secrets, pricing| {
            let api_key = resolve_required_key(cfg, secrets)?;
            let client = default_http_client()?;
            Ok(Arc::new(GroqAdapter::new(
                client,
                resolve_base_url(cfg)?,
                api_key,
                pricing,
                cfg.extra_headers.clone(),
            )))
        });

        reg
    }

    pub fn register(&mut self, name: impl Into<String>, factory: Arc<dyn ProviderFactory>) {
        self.factories
            .insert(name.into().trim().to_lowercase(), factory);
    }

    pub fn register_fn<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(
                &ModelConfig,
                &dyn SecretResolver,
                PricingTable,
            ) -> Result<Arc<dyn ProviderAdapter>, ProviderError>
            + Send
            + Sync
            + 'static,
    {
        self.register(name, Arc::new(ClosureFactory(f)));
    }

    /// Convenience helper for registering any OpenAI-compatible custom provider in one call.
    pub fn register_openai_compat(
        &mut self,
        name: impl Into<String>,
        default_base_url: impl Into<String>,
        default_api_key_env: Option<String>,
        default_headers: BTreeMap<String, String>,
    ) {
        let name = name.into();
        let default_base_url = default_base_url.into();
        let key_name = name.clone();
        self.register_fn(key_name, move |cfg, secrets, pricing| {
            let base_url = cfg
                .base_url
                .clone()
                .unwrap_or_else(|| default_base_url.clone());
            if base_url.trim().is_empty() {
                return Err(ProviderError::Config(format!(
                    "model `{}` ({}) requires `base_url`",
                    cfg.model,
                    cfg.provider.as_str()
                )));
            }
            let api_key = match cfg
                .api_key_env
                .as_deref()
                .or(default_api_key_env.as_deref())
            {
                Some(env_var) => Some(
                    secrets
                        .resolve(env_var)
                        .ok_or_else(|| ProviderError::Auth(env_var.to_string()))?,
                ),
                None => None,
            };
            let mut headers = default_headers.clone();
            for (k, v) in &cfg.extra_headers {
                headers.insert(k.clone(), v.clone());
            }
            let client = default_http_client()?;
            Ok(Arc::new(OpenAiCompatAdapter::with_headers(
                client,
                base_url,
                api_key,
                pricing,
                cfg.provider.clone(),
                true,
                headers,
            )))
        });
    }

    pub fn create(
        &self,
        cfg: &ModelConfig,
        secrets: &dyn SecretResolver,
        pricing: PricingTable,
    ) -> Result<Arc<dyn ProviderAdapter>, ProviderError> {
        let key = cfg.provider.as_str().to_lowercase();
        let factory = self.factories.get(&key).ok_or_else(|| {
            ProviderError::Config(format!(
                "unknown provider `{}` for model `{}` (register it in ProviderRegistry)",
                cfg.provider.as_str(),
                cfg.model
            ))
        })?;
        factory.create(cfg, secrets, pricing)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.factories.contains_key(&name.trim().to_lowercase())
    }
}

pub fn default_http_client() -> Result<Client, ProviderError> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .tcp_keepalive(Some(Duration::from_secs(20)))
        .pool_idle_timeout(Some(Duration::from_secs(25)))
        .build()
        .map_err(ProviderError::Http)
}

pub fn resolve_base_url(cfg: &ModelConfig) -> Result<String, ProviderError> {
    let base_url = cfg.default_base_url();
    if base_url.trim().is_empty() {
        return Err(ProviderError::Config(format!(
            "model `{}` ({}) requires `base_url`",
            cfg.model,
            cfg.provider.as_str()
        )));
    }
    Ok(base_url.to_string())
}

pub fn resolve_required_key(
    cfg: &ModelConfig,
    secrets: &dyn SecretResolver,
) -> Result<String, ProviderError> {
    let env_var = cfg
        .api_key_env
        .as_deref()
        .or_else(|| cfg.provider.default_api_key_env())
        .ok_or_else(|| {
            ProviderError::Config(format!(
                "model `{}` ({}) requires `api_key_env`",
                cfg.model,
                cfg.provider.as_str()
            ))
        })?;
    secrets
        .resolve(env_var)
        .ok_or_else(|| ProviderError::Auth(env_var.to_string()))
}
