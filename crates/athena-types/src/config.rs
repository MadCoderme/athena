use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("failed to serialize TOML config: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("failed to convert merged config value: {0}")]
    Convert(#[from] toml::de::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

/// Resolves secret API keys without persisting plaintext credentials in config files.
/// Designed as a clean seam so OS keychain lookup (`keyring`) can plug in later.
pub trait SecretResolver: Send + Sync {
    fn resolve(&self, env_var: &str) -> Option<String>;
}

/// Default production resolver reading environment variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecretResolver;

impl SecretResolver for EnvSecretResolver {
    fn resolve(&self, env_var: &str) -> Option<String> {
        std::env::var(env_var).ok().filter(|v| !v.is_empty())
    }
}

/// In-memory resolver for unit/integration tests (avoids mutating process env in Rust 2024).
#[derive(Debug, Default, Clone)]
pub struct MapSecretResolver {
    values: BTreeMap<String, String>,
}

impl MapSecretResolver {
    pub fn new(values: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>) -> Self {
        Self {
            values: values
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }
}

impl SecretResolver for MapSecretResolver {
    fn resolve(&self, env_var: &str) -> Option<String> {
        self.values.get(env_var).cloned().filter(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CliColorsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
}

impl CliColorsConfig {
    pub fn is_empty(&self) -> bool {
        self.accent.is_none() && self.cream.is_none() && self.bg.is_none() && self.surface.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CliConfig {
    pub show_thinking: bool,
    pub theme: String,
    #[serde(default, skip_serializing_if = "CliColorsConfig::is_empty")]
    pub colors: CliColorsConfig,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            show_thinking: false,
            theme: "odyssey".to_string(),
            colors: CliColorsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AthenaConfig {
    pub workspace: WorkspaceConfig,
    pub models: ModelsConfig,
    pub context: ContextConfig,
    pub verifiers: VerifierConfig,
    pub skills: SkillsConfig,
    pub sandbox: crate::sandbox::SandboxConfig,
    pub browser: crate::browser::BrowserConfig,
    pub tools: crate::tools_config::ToolsConfig,
    pub lsp: crate::lsp::LspConfig,
    pub swarm: crate::swarm::SwarmConfig,
    pub hitl: HitlConfig,
    pub cli: CliConfig,
    pub pricing: BTreeMap<String, ModelPricing>,
    pub subagents: BTreeMap<String, AcpSubagentConfig>,
}

fn default_acp_kind() -> String {
    "acp".to_string()
}

/// Configuration for an external ACP subagent under `[subagents.<name>]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcpSubagentConfig {
    #[serde(default = "default_acp_kind")]
    pub kind: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_level: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    #[default]
    Local,
    GitWorktree,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WorkspaceConfig {
    pub backend: BackendKind,
    pub max_task_cost_usd: f64,
    pub max_repair_cycles: usize,
    pub max_steps_per_node: usize,
    pub baseline_model: String,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            backend: BackendKind::Local,
            max_task_cost_usd: 1.50,
            max_repair_cycles: 3,
            max_steps_per_node: 30,
            baseline_model: "anthropic/claude-opus".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    OpenAiCompat,
    Anthropic,
    Gemini,
    Ollama,
    OpenRouter,
    Groq,
    Custom(String),
}

impl ProviderKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::OpenAiCompat => "openai-compat",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
            Self::OpenRouter => "openrouter",
            Self::Groq => "groq",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn from_name(name: &str) -> Result<Self, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("provider name must not be empty".to_string());
        }
        Ok(match trimmed.to_lowercase().as_str() {
            "openai-compat" | "openai_compat" | "openai" => Self::OpenAiCompat,
            "anthropic" => Self::Anthropic,
            "gemini" => Self::Gemini,
            "ollama" => Self::Ollama,
            "openrouter" | "open-router" | "open_router" => Self::OpenRouter,
            "groq" => Self::Groq,
            _ => Self::Custom(trimmed.to_string()),
        })
    }

    pub fn default_api_key_env(&self) -> Option<&'static str> {
        match self {
            Self::OpenAiCompat => Some("OPENAI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::Groq => Some("GROQ_API_KEY"),
            Self::Ollama | Self::Custom(_) => None,
        }
    }
}

impl Serialize for ProviderKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ProviderKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::from_name(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelConfig {
    pub provider: ProviderKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider: Option<ProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_request_tokens: Option<u64>,
}

impl ModelConfig {
    /// Returns the configured context window or a sensible provider/model-based default.
    pub fn effective_context_window(&self) -> u64 {
        if let Some(cw) = self.context_window
            && cw > 0
        {
            return cw;
        }
        let lower = self.model.to_lowercase();
        if lower.contains("claude")
            || lower.contains("gemini")
            || lower.contains("gpt-5")
            || lower.contains("gpt-4.1")
        {
            200_000
        } else if self.provider == ProviderKind::Ollama
            || self.provider == ProviderKind::Groq
            || lower.contains("qwen")
            || lower.contains("llama")
        {
            32_768
        } else {
            128_000
        }
    }

    pub fn default_base_url(&self) -> &str {
        if let Some(url) = &self.base_url {
            return url.as_str();
        }
        match self.provider {
            ProviderKind::OpenAiCompat => "https://api.openai.com/v1",
            ProviderKind::Anthropic => "https://api.anthropic.com",
            ProviderKind::Gemini => "https://generativelanguage.googleapis.com",
            ProviderKind::Ollama => "http://localhost:11434/v1",
            ProviderKind::OpenRouter => "https://openrouter.ai/api/v1",
            ProviderKind::Groq => "https://api.groq.com/openai/v1",
            ProviderKind::Custom(_) => "",
        }
    }

    pub fn resolve_api_key(&self, secrets: &dyn SecretResolver) -> Option<String> {
        self.api_key_env
            .as_deref()
            .or_else(|| self.provider.default_api_key_env())
            .and_then(|v| secrets.resolve(v))
    }

    /// Canonical identifier used for pricing lookups (e.g. `anthropic/claude-sonnet-4-6`).
    pub fn pricing_id(&self) -> String {
        format!("{}/{}", self.provider.as_str(), self.model)
    }

    /// Builds a derived [`ModelConfig`] for the configured fallback model, if any.
    pub fn fallback_config(&self) -> Option<ModelConfig> {
        let model = self.fallback_model.clone()?;
        let provider = self
            .fallback_provider
            .clone()
            .unwrap_or_else(|| self.provider.clone());
        let same_provider = provider == self.provider;
        Some(ModelConfig {
            provider: provider.clone(),
            model,
            base_url: if same_provider {
                self.base_url.clone()
            } else {
                None
            },
            api_key_env: if same_provider {
                self.api_key_env.clone()
            } else {
                provider.default_api_key_env().map(String::from)
            },
            supports_vision: self.supports_vision,
            max_tokens: self.max_tokens,
            temperature: self.temperature,
            extra_headers: if same_provider {
                self.extra_headers.clone()
            } else {
                BTreeMap::new()
            },
            fallback_provider: None,
            fallback_model: None,
            context_window: self.context_window,
            max_request_tokens: self.max_request_tokens,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModelsConfig {
    pub scout: Option<ModelConfig>,
    pub coder: ModelConfig,
    pub escalate: Option<ModelConfig>,
    pub verify: Option<ModelConfig>,
    pub vision: Option<ModelConfig>,
    pub btw: Option<ModelConfig>,
}

impl Default for ModelsConfig {
    fn default() -> Self {
        Self {
            scout: Some(ModelConfig {
                provider: ProviderKind::Ollama,
                model: "qwen2.5-coder:3b".to_string(),
                base_url: Some("http://localhost:11434/v1".to_string()),
                api_key_env: None,
                supports_vision: false,
                max_tokens: Some(4096),
                temperature: Some(0.0),
                extra_headers: BTreeMap::new(),
                fallback_provider: Some(ProviderKind::OpenAiCompat),
                fallback_model: Some("gpt-5-mini".to_string()),
                context_window: None,
                max_request_tokens: None,
            }),
            coder: ModelConfig {
                provider: ProviderKind::Anthropic,
                model: "claude-sonnet-4-6".to_string(),
                base_url: None,
                api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
                supports_vision: true,
                max_tokens: Some(8192),
                temperature: Some(0.0),
                extra_headers: BTreeMap::new(),
                fallback_provider: Some(ProviderKind::OpenAiCompat),
                fallback_model: Some("gpt-5-mini".to_string()),
                context_window: None,
                max_request_tokens: None,
            },
            escalate: Some(ModelConfig {
                provider: ProviderKind::Anthropic,
                model: "claude-opus-4-8".to_string(),
                base_url: None,
                api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
                supports_vision: true,
                max_tokens: Some(8192),
                temperature: Some(0.0),
                extra_headers: BTreeMap::new(),
                fallback_provider: Some(ProviderKind::Anthropic),
                fallback_model: Some("claude-sonnet-4-6".to_string()),
                context_window: None,
                max_request_tokens: None,
            }),
            verify: Some(ModelConfig {
                provider: ProviderKind::OpenAiCompat,
                model: "gpt-5-mini".to_string(),
                base_url: Some("https://api.openai.com/v1".to_string()),
                api_key_env: Some("OPENAI_API_KEY".to_string()),
                supports_vision: false,
                max_tokens: Some(4096),
                temperature: Some(0.0),
                extra_headers: BTreeMap::new(),
                fallback_provider: Some(ProviderKind::Gemini),
                fallback_model: Some("gemini-2.5-flash".to_string()),
                context_window: None,
                max_request_tokens: None,
            }),
            vision: Some(ModelConfig {
                provider: ProviderKind::Gemini,
                model: "gemini-2.5-flash".to_string(),
                base_url: None,
                api_key_env: Some("GEMINI_API_KEY".to_string()),
                supports_vision: true,
                max_tokens: Some(4096),
                temperature: Some(0.0),
                extra_headers: BTreeMap::new(),
                fallback_provider: Some(ProviderKind::Anthropic),
                fallback_model: Some("claude-sonnet-4-6".to_string()),
                context_window: None,
                max_request_tokens: None,
            }),
            btw: None,
        }
    }
}

/// Token pricing override in USD per 1M tokens.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct ModelPricing {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ContextConfig {
    pub prompt_cache_align: bool,
    pub rtk_log_minify: bool,
    pub block_duplicate_calls: bool,
    pub max_tool_output_chars: usize,
    pub max_inline_tool_chars: usize,
    pub max_inline_read_file_chars: usize,
    pub max_batch_tool_chars: usize,
    pub compaction_threshold_pct: u8,
    pub compaction_max_tokens: u64,
    pub keep_recent_turns: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            prompt_cache_align: true,
            rtk_log_minify: true,
            block_duplicate_calls: true,
            max_tool_output_chars: 12_000,
            max_inline_tool_chars: 4_000,
            max_inline_read_file_chars: 16_000,
            max_batch_tool_chars: 20_000,
            compaction_threshold_pct: 75,
            compaction_max_tokens: 18_000,
            keep_recent_turns: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum VerifierPreset {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "python")]
    Python,
    #[serde(rename = "web-ts", alias = "web_ts")]
    WebTs,
    #[serde(rename = "rust")]
    Rust,
    #[serde(rename = "go")]
    Go,
    #[serde(rename = "none")]
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SkillScriptPolicy {
    #[default]
    Ask,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SkillRemoteSearchPolicy {
    #[default]
    Auto,
    Ask,
    Manual,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SkillsConfig {
    pub auto_discover_project_rules: bool,
    pub remote_search: SkillRemoteSearchPolicy,
    pub trusted_orgs: Vec<String>,
    pub allow_community_registries: bool,
    pub allow_skill_scripts: SkillScriptPolicy,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            auto_discover_project_rules: true,
            remote_search: SkillRemoteSearchPolicy::Auto,
            trusted_orgs: vec![
                "anthropics/skills".to_string(),
                "openai/skills".to_string(),
                "google/skills".to_string(),
            ],
            allow_community_registries: true,
            allow_skill_scripts: SkillScriptPolicy::Ask,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WritePolicy {
    /// Default: `auto` on `git_worktree`, `ask` on `local`.
    #[default]
    Default,
    Auto,
    Ask,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct HitlConfig {
    pub write_policy: WritePolicy,
}

impl HitlConfig {
    /// Resolves whether Tier-1 writes should auto-allow for the given backend.
    pub fn auto_allow_tier1(&self, backend: BackendKind) -> bool {
        match self.write_policy {
            WritePolicy::Auto => true,
            WritePolicy::Ask => false,
            WritePolicy::Default => backend == BackendKind::GitWorktree,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct VerifierConfig {
    pub preset: VerifierPreset,
    #[serde(default)]
    pub custom_commands: Vec<String>,
    #[serde(default)]
    pub use_verify_llm_triage: bool,
}

/// Highest-precedence CLI flag overrides applied on top of TOML config layers.
#[derive(Debug, Clone, Default)]
pub struct ConfigOverrides {
    pub backend: Option<BackendKind>,
    pub max_task_cost_usd: Option<f64>,
    pub coder_provider: Option<ProviderKind>,
    pub coder_model: Option<String>,
    pub coder_base_url: Option<String>,
    pub verifier_preset: Option<VerifierPreset>,
}

impl AthenaConfig {
    /// Loads configuration with precedence:
    /// built-in defaults < user `~/.config/athena/athena.toml` < project `./athena.toml` < CLI overrides.
    pub fn load(
        project_dir: &Path,
        user_config_path: Option<&Path>,
        overrides: &ConfigOverrides,
    ) -> Result<Self, ConfigError> {
        let mut merged = toml::Value::try_from(Self::default())?;

        let user_layer = if let Some(user_path) = user_config_path
            && user_path.exists()
        {
            Some(read_toml_value(user_path)?)
        } else {
            None
        };
        let project_path = project_dir.join("athena.toml");
        let project_layer = if project_path.exists() {
            Some(read_toml_value(&project_path)?)
        } else {
            None
        };

        // If either config explicitly defines `[models]`, strip built-in default optional roles
        // (scout/escalate/verify/vision/btw) so users don't inherit ghost Anthropic/Gemini roles
        // they never configured.
        let has_explicit_models = user_layer
            .as_ref()
            .and_then(|v| v.get("models"))
            .is_some_and(toml::Value::is_table)
            || project_layer
                .as_ref()
                .and_then(|v| v.get("models"))
                .is_some_and(toml::Value::is_table);
        if has_explicit_models
            && let Some(models_tbl) = merged.get_mut("models").and_then(toml::Value::as_table_mut)
        {
            for opt_role in ["scout", "escalate", "verify", "vision", "btw"] {
                models_tbl.remove(opt_role);
            }
        }

        if let Some(layer) = user_layer.clone() {
            merge_toml(&mut merged, layer);
        }
        if let Some(layer) = project_layer.clone() {
            merge_toml(&mut merged, layer);
        }

        let mut cfg: Self = merged.try_into()?;
        if has_explicit_models {
            let role_defined = |name: &str| {
                user_layer
                    .as_ref()
                    .and_then(|v| v.get("models"))
                    .and_then(|m| m.get(name))
                    .is_some()
                    || project_layer
                        .as_ref()
                        .and_then(|v| v.get("models"))
                        .and_then(|m| m.get(name))
                        .is_some()
            };
            if !role_defined("scout") {
                cfg.models.scout = None;
            }
            if !role_defined("escalate") {
                cfg.models.escalate = None;
            }
            if !role_defined("verify") {
                cfg.models.verify = None;
            }
            if !role_defined("vision") {
                cfg.models.vision = None;
            }
            if !role_defined("btw") {
                cfg.models.btw = None;
            }
        }
        cfg.apply_overrides(overrides);
        cfg.validate()?;
        Ok(cfg)
    }

    /// Resolves the default user config path (`~/.config/athena/athena.toml`).
    pub fn default_user_config_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join("athena").join("athena.toml"));
        }
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .map(|h| {
                PathBuf::from(h)
                    .join(".config")
                    .join("athena")
                    .join("athena.toml")
            })
    }

    pub fn apply_overrides(&mut self, overrides: &ConfigOverrides) {
        if let Some(backend) = overrides.backend {
            self.workspace.backend = backend;
        }
        if let Some(budget) = overrides.max_task_cost_usd {
            self.workspace.max_task_cost_usd = budget;
        }
        if let Some(provider) = &overrides.coder_provider {
            if &self.models.coder.provider != provider {
                self.models.coder.base_url = None;
                self.models.coder.api_key_env = provider.default_api_key_env().map(String::from);
            }
            self.models.coder.provider = provider.clone();
        }
        if let Some(model) = &overrides.coder_model {
            self.models.coder.model = model.clone();
        }
        if let Some(url) = &overrides.coder_base_url {
            self.models.coder.base_url = Some(url.clone());
        }
        if let Some(preset) = overrides.verifier_preset {
            self.verifiers.preset = preset;
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.workspace.max_task_cost_usd <= 0.0 || !self.workspace.max_task_cost_usd.is_finite()
        {
            return Err(ConfigError::Invalid(
                "workspace.max_task_cost_usd must be a positive finite number".to_string(),
            ));
        }
        if self.workspace.max_steps_per_node == 0 {
            return Err(ConfigError::Invalid(
                "workspace.max_steps_per_node must be >= 1".to_string(),
            ));
        }
        if self.models.coder.model.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "models.coder.model must not be empty".to_string(),
            ));
        }
        Ok(())
    }

    /// Generates a commented starter `athena.toml` for `athena init`.
    pub fn default_template(preset: &str) -> String {
        match preset.to_lowercase().as_str() {
            "free" => {
                r#"# Athena Free preset (OpenRouter free tier + Groq cross-provider fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-sonnet-4-6"

[models.scout]
provider = "groq"
model = "llama-3.1-8b-instant"
api_key_env = "GROQ_API_KEY"
fallback_provider = "openrouter"
fallback_model = "openrouter/free"

[models.coder]
provider = "openrouter"
model = "openrouter/free"
api_key_env = "OPENROUTER_API_KEY"
supports_vision = true
fallback_provider = "groq"
fallback_model = "llama-3.3-70b-versatile"

[models.verify]
provider = "groq"
model = "llama-3.1-8b-instant"
api_key_env = "GROQ_API_KEY"
fallback_provider = "openrouter"
fallback_model = "openrouter/free"

[models.escalate]
provider = "groq"
model = "llama-3.3-70b-versatile"
api_key_env = "GROQ_API_KEY"
fallback_provider = "openrouter"
fallback_model = "openrouter/free"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
                .to_string()
            }
            "google" | "gemini" => r#"# Athena Google Gemini configuration (with fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-sonnet-4-6"

[models.scout]
provider = "gemini"
model = "gemini-2.5-flash"
api_key_env = "GEMINI_API_KEY"
fallback_provider = "gemini"
fallback_model = "gemini-2.0-flash"

[models.coder]
provider = "gemini"
model = "gemini-2.5-pro"
api_key_env = "GEMINI_API_KEY"
supports_vision = true
fallback_provider = "gemini"
fallback_model = "gemini-2.5-flash"

[models.verify]
provider = "gemini"
model = "gemini-2.5-flash"
api_key_env = "GEMINI_API_KEY"
fallback_provider = "gemini"
fallback_model = "gemini-2.0-flash"

[models.escalate]
provider = "gemini"
model = "gemini-2.5-pro"
api_key_env = "GEMINI_API_KEY"
supports_vision = true
fallback_provider = "gemini"
fallback_model = "gemini-2.5-flash"

[models.vision]
provider = "gemini"
model = "gemini-2.5-flash"
api_key_env = "GEMINI_API_KEY"
supports_vision = true
fallback_provider = "gemini"
fallback_model = "gemini-2.0-flash"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
            .to_string(),
            "ollama" | "local" => {
                r#"# Athena local-only configuration (Ollama with local fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-sonnet-4-6"

[models.scout]
provider = "ollama"
model = "qwen2.5-coder:3b"
base_url = "http://localhost:11434/v1"
fallback_provider = "ollama"
fallback_model = "qwen2.5-coder:7b"

[models.coder]
provider = "ollama"
model = "qwen2.5-coder:7b"
base_url = "http://localhost:11434/v1"
fallback_provider = "ollama"
fallback_model = "qwen2.5-coder:3b"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
                .to_string()
            }
            "anthropic" => r#"# Athena Anthropic configuration (with fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-opus"

[models.scout]
provider = "anthropic"
model = "claude-haiku-4-5"
api_key_env = "ANTHROPIC_API_KEY"
fallback_provider = "anthropic"
fallback_model = "claude-sonnet-4-6"

[models.coder]
provider = "anthropic"
model = "claude-sonnet-4-6"
api_key_env = "ANTHROPIC_API_KEY"
supports_vision = true
fallback_provider = "anthropic"
fallback_model = "claude-haiku-4-5"

[models.verify]
provider = "anthropic"
model = "claude-haiku-4-5"
api_key_env = "ANTHROPIC_API_KEY"
fallback_provider = "anthropic"
fallback_model = "claude-sonnet-4-6"

[models.escalate]
provider = "anthropic"
model = "claude-opus-4-8"
api_key_env = "ANTHROPIC_API_KEY"
supports_vision = true
fallback_provider = "anthropic"
fallback_model = "claude-sonnet-4-6"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
            .to_string(),
            "openrouter" => r#"# Athena OpenRouter configuration (with fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-opus"

[models.scout]
provider = "openrouter"
model = "qwen/qwen-2.5-coder-32b-instruct"
api_key_env = "OPENROUTER_API_KEY"
fallback_provider = "openrouter"
fallback_model = "openrouter/free"

[models.coder]
provider = "openrouter"
model = "anthropic/claude-sonnet-4-6"
api_key_env = "OPENROUTER_API_KEY"
supports_vision = true
fallback_provider = "openrouter"
fallback_model = "openrouter/free"

[models.verify]
provider = "openrouter"
model = "qwen/qwen-2.5-coder-32b-instruct"
api_key_env = "OPENROUTER_API_KEY"
fallback_provider = "openrouter"
fallback_model = "openrouter/free"

[models.escalate]
provider = "openrouter"
model = "anthropic/claude-opus-4-8"
api_key_env = "OPENROUTER_API_KEY"
supports_vision = true
fallback_provider = "openrouter"
fallback_model = "anthropic/claude-sonnet-4-6"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
            .to_string(),
            "groq" => r#"# Athena Groq configuration (with fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-sonnet-4-6"

[models.scout]
provider = "groq"
model = "llama-3.1-8b-instant"
api_key_env = "GROQ_API_KEY"
fallback_provider = "groq"
fallback_model = "llama-3.3-70b-versatile"

[models.coder]
provider = "groq"
model = "llama-3.3-70b-versatile"
api_key_env = "GROQ_API_KEY"
fallback_provider = "groq"
fallback_model = "llama-3.1-8b-instant"

[models.verify]
provider = "groq"
model = "llama-3.1-8b-instant"
api_key_env = "GROQ_API_KEY"
fallback_provider = "groq"
fallback_model = "llama-3.3-70b-versatile"

[models.escalate]
provider = "groq"
model = "llama-3.3-70b-versatile"
api_key_env = "GROQ_API_KEY"
fallback_provider = "groq"
fallback_model = "llama-3.1-8b-instant"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
            .to_string(),
            "openai" => r#"# Athena OpenAI configuration (with fallbacks)
[workspace]
backend = "local"
max_task_cost_usd = 1.50
max_repair_cycles = 3
max_steps_per_node = 30
baseline_model = "anthropic/claude-opus"

[models.scout]
provider = "openai-compat"
model = "gpt-5-mini"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
fallback_provider = "openai-compat"
fallback_model = "gpt-4o-mini"

[models.coder]
provider = "openai-compat"
model = "gpt-5"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
fallback_provider = "openai-compat"
fallback_model = "gpt-5-mini"

[models.verify]
provider = "openai-compat"
model = "gpt-5-mini"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
fallback_provider = "openai-compat"
fallback_model = "gpt-4o-mini"

[models.escalate]
provider = "openai-compat"
model = "gpt-5"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
fallback_provider = "openai-compat"
fallback_model = "gpt-5-mini"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
"#
            .to_string(),
            _ => r#"# Athena hybrid configuration (recommended, with cross-provider fallbacks)
# Precedence: CLI flags > ./athena.toml > ~/.config/athena/athena.toml > built-in defaults.
# API keys are resolved from env vars via api_key_env; never store plaintext keys here.

[workspace]
backend = "local"                        # "local" | "git_worktree"
max_task_cost_usd = 1.50                 # Hard circuit-breaker enforced in code
max_repair_cycles = 3                    # Halts unbounded retry loops
max_steps_per_node = 30                  # Hard turn cap per graph node
baseline_model = "anthropic/claude-opus" # Used to compute "% saved" in HUD

[models.scout]
provider = "ollama"
model = "qwen2.5-coder:3b"
base_url = "http://localhost:11434/v1"
fallback_provider = "openai-compat"
fallback_model = "gpt-5-mini"

[models.coder]
provider = "anthropic"
model = "claude-sonnet-4-6"
api_key_env = "ANTHROPIC_API_KEY"
supports_vision = true
fallback_provider = "openai-compat"
fallback_model = "gpt-5-mini"

[models.escalate]
provider = "anthropic"
model = "claude-opus-4-8"
api_key_env = "ANTHROPIC_API_KEY"
supports_vision = true
fallback_provider = "anthropic"
fallback_model = "claude-sonnet-4-6"

[models.verify]
provider = "openai-compat"
model = "gpt-5-mini"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
fallback_provider = "gemini"
fallback_model = "gemini-2.5-flash"

[models.vision]
provider = "gemini"
model = "gemini-2.5-flash"
api_key_env = "GEMINI_API_KEY"
supports_vision = true
fallback_provider = "anthropic"
fallback_model = "claude-sonnet-4-6"

[context]
prompt_cache_align = true
rtk_log_minify = true
block_duplicate_calls = true
max_tool_output_chars = 12000

[verifiers]
preset = "auto"
# custom_commands = ["cargo check", "cargo test"]
"#
            .to_string(),
        }
    }
}

fn read_toml_value(path: &Path) -> Result<toml::Value, ConfigError> {
    let content = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&content).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

fn merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            // If an overlay changes a model's `provider`, drop stale provider-specific
            // fields (`base_url`, `api_key_env`) inherited from the lower layer so e.g.
            // overriding `models.scout` from default `ollama` to `openrouter` doesn't
            // keep `base_url = "http://localhost:11434/v1"`.
            if let (Some(base_prov), Some(overlay_prov)) =
                (base_map.get("provider"), overlay_map.get("provider"))
                && base_prov != overlay_prov
            {
                if !overlay_map.contains_key("base_url") {
                    base_map.remove("base_url");
                }
                if !overlay_map.contains_key("api_key_env") {
                    base_map.remove("api_key_env");
                }
            }
            for (key, value) in overlay_map {
                match base_map.get_mut(&key) {
                    Some(existing) if existing.is_table() && value.is_table() => {
                        merge_toml(existing, value);
                    }
                    _ => {
                        base_map.insert(key, value);
                    }
                }
            }
        }
        (base_slot, overlay_val) => {
            *base_slot = overlay_val;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("athena-types-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn config_precedence_merges_layers() {
        let dir = temp_dir("precedence");
        let user_path = dir.join("user.toml");
        let project_dir = dir.join("project");
        fs::create_dir_all(&project_dir).expect("create project dir");

        fs::write(
            &user_path,
            r#"
[workspace]
max_task_cost_usd = 2.50
max_repair_cycles = 5

[models.coder]
provider = "openai-compat"
model = "gpt-4o"
api_key_env = "OPENAI_API_KEY"
"#,
        )
        .expect("write user config");

        fs::write(
            project_dir.join("athena.toml"),
            r#"
[workspace]
backend = "git_worktree"
max_task_cost_usd = 0.75

[context]
max_tool_output_chars = 8000
"#,
        )
        .expect("write project config");

        let overrides = ConfigOverrides {
            max_task_cost_usd: Some(0.50),
            coder_model: Some("gpt-5-mini".to_string()),
            ..Default::default()
        };

        let cfg = AthenaConfig::load(&project_dir, Some(&user_path), &overrides)
            .expect("load merged config");
        assert_eq!(cfg.workspace.backend, BackendKind::GitWorktree);
        assert_eq!(cfg.workspace.max_repair_cycles, 5);
        assert!((cfg.workspace.max_task_cost_usd - 0.50).abs() < f64::EPSILON);
        assert_eq!(cfg.models.coder.provider, ProviderKind::OpenAiCompat);
        assert_eq!(cfg.models.coder.model, "gpt-5-mini");
        assert_eq!(cfg.context.max_tool_output_chars, 8000);
        assert!(cfg.context.rtk_log_minify);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn secret_resolver_lookup() {
        let resolver = MapSecretResolver::new([("ANTHROPIC_API_KEY", "sk-test-123")]);
        let cfg = ModelConfig {
            provider: ProviderKind::Anthropic,
            model: "claude-sonnet-4-6".to_string(),
            base_url: None,
            api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
            supports_vision: true,
            max_tokens: None,
            temperature: None,
            extra_headers: BTreeMap::new(),
            fallback_provider: None,
            fallback_model: None,
            context_window: None,
            max_request_tokens: None,
        };
        assert_eq!(
            cfg.resolve_api_key(&resolver).as_deref(),
            Some("sk-test-123")
        );
        assert_eq!(resolver.resolve("MISSING_KEY"), None);

        let or_resolver = MapSecretResolver::new([
            ("OPENROUTER_API_KEY", "sk-or-test"),
            ("GROQ_API_KEY", "gsk-test"),
        ]);
        let or_cfg: ModelConfig = toml::from_str(
            r#"
provider = "openrouter"
model = "anthropic/claude-sonnet-4-6"
extra_headers = { "X-Title" = "MyApp" }
"#,
        )
        .expect("parse openrouter config");
        assert_eq!(or_cfg.provider, ProviderKind::OpenRouter);
        assert_eq!(or_cfg.default_base_url(), "https://openrouter.ai/api/v1");
        assert_eq!(
            or_cfg.resolve_api_key(&or_resolver).as_deref(),
            Some("sk-or-test")
        );
        assert_eq!(
            or_cfg.extra_headers.get("X-Title").map(String::as_str),
            Some("MyApp")
        );

        let groq_cfg: ModelConfig = toml::from_str(
            r#"
provider = "groq"
model = "llama-3.3-70b-versatile"
"#,
        )
        .expect("parse groq config");
        assert_eq!(groq_cfg.provider, ProviderKind::Groq);
        assert_eq!(
            groq_cfg.default_base_url(),
            "https://api.groq.com/openai/v1"
        );
        assert_eq!(
            groq_cfg.resolve_api_key(&or_resolver).as_deref(),
            Some("gsk-test")
        );

        let custom_cfg: ModelConfig = toml::from_str(
            r#"
provider = "acme"
model = "acme-coder-1"
base_url = "https://llm.acme.internal/v1"
"#,
        )
        .expect("parse custom config");
        assert_eq!(custom_cfg.provider, ProviderKind::Custom("acme".into()));
        assert_eq!(custom_cfg.provider.as_str(), "acme");
    }

    #[test]
    fn switching_provider_clears_inherited_default_base_url() {
        let dir = temp_dir("provider-switch");
        fs::write(
            dir.join("athena.toml"),
            r#"
[models.scout]
provider = "openrouter"
model = "openrouter/free"
api_key_env = "OPENROUTER_API_KEY"
"#,
        )
        .expect("write project config");

        let cfg = AthenaConfig::load(&dir, None, &ConfigOverrides::default()).expect("load config");
        let scout = cfg.models.scout.expect("scout configured");
        assert_eq!(scout.provider, ProviderKind::OpenRouter);
        assert_eq!(scout.base_url, None);
        assert_eq!(scout.default_base_url(), "https://openrouter.ai/api/v1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn templates_parse_as_valid_config() {
        for preset in [
            "free",
            "google",
            "anthropic",
            "openai",
            "ollama",
            "hybrid",
            "openrouter",
            "groq",
        ] {
            let tpl = AthenaConfig::default_template(preset);
            let parsed: AthenaConfig = toml::from_str(&tpl).expect("parse template");
            parsed.validate().expect("template validates");
            assert!(
                parsed.models.coder.fallback_model.is_some(),
                "preset `{preset}` should define a fallback model for coder"
            );
            for role_cfg in [
                parsed.models.scout.as_ref(),
                parsed.models.verify.as_ref(),
                parsed.models.escalate.as_ref(),
                parsed.models.vision.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                assert!(
                    role_cfg.fallback_model.is_some(),
                    "preset `{preset}` should define a fallback model for every configured role"
                );
            }
        }
    }
}
