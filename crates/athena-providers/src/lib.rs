pub mod anthropic;
pub mod gemini;
pub mod groq;
pub mod openai;
pub mod openrouter;
pub mod pricing;
pub mod registry;
pub mod sse;
pub mod standard;

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use athena_types::{
    Message, ModelConfig, ProviderKind, SecretResolver, TokenUsage, ToolDefinition,
};
use futures_core::Stream;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

pub use anthropic::AnthropicAdapter;
pub use gemini::GeminiAdapter;
pub use groq::GroqAdapter;
pub use openai::{OpenAiChatCodec, OpenAiCompatAdapter};
pub use openrouter::OpenRouterAdapter;
pub use pricing::PricingTable;
pub use registry::{ProviderFactory, ProviderRegistry};
pub use sse::SseFrame;
pub use standard::{AuthScheme, ProviderCodec, StandardProvider, StandardProviderConfig};

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("HTTP request error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider API error ({status}): {message}")]
    Api { status: u16, message: String },
    #[error("Request too large (413) for `{model}`: {message}")]
    RequestTooLarge {
        model: String,
        limit_tokens: Option<u64>,
        requested_tokens: Option<u64>,
        message: String,
        hint: Option<String>,
    },
    #[error("{0}")]
    RateLimited(String),
    #[error("missing API key in environment variable `{0}`")]
    Auth(String),
    #[error("failed to parse provider response: {0}")]
    Parse(String),
    #[error("request cancelled")]
    Cancelled,
    #[error("provider configuration error: {0}")]
    Config(String),
}

impl ProviderError {
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited(_)) || matches!(self, Self::Api { status: 429, .. })
    }

    pub fn is_request_too_large(&self) -> bool {
        matches!(self, Self::RequestTooLarge { .. })
    }

    /// Returns `true` when switching to a configured fallback provider/model is appropriate:
    /// rate limits (`429`), server errors (`5xx`), or transient network/connection failures.
    pub fn is_fallback_eligible(&self) -> bool {
        self.is_rate_limited()
            || matches!(self, Self::Http(_))
            || matches!(self, Self::Api { status, .. } if *status >= 500)
    }

    /// Formats the error as a crisp 1–2 line human-readable message with actionable tips
    /// instead of dumping raw provider JSON blobs.
    pub fn format_clean(&self) -> String {
        match self {
            Self::RequestTooLarge {
                model,
                limit_tokens,
                requested_tokens,
                message,
                hint,
            } => {
                let stats = match (requested_tokens, limit_tokens) {
                    (Some(req), Some(lim)) => format!(" ({req} > {lim} tokens)"),
                    (None, Some(lim)) => format!(" (limit {lim} tokens)"),
                    (Some(req), None) => format!(" ({req} tokens)"),
                    (None, None) => String::new(),
                };
                let tip = hint
                    .as_deref()
                    .unwrap_or("Tip: run /compact, /model, or /reload.");
                format!("Request too large (413) for `{model}`{stats}: {message}\n  {tip}")
            }
            Self::RateLimited(msg) => {
                let clean = msg.trim();
                format!("{clean}\n  Tip: wait for reset, switch with /model, or run /reload.")
            }
            Self::Api {
                status: 401,
                message,
            } => {
                format!(
                    "Authentication failed (401): {message}\n  Tip: check your API key in .env / environment and run /reload."
                )
            }
            Self::Api {
                status: 404,
                message,
            } => {
                format!(
                    "Model or endpoint not found (404): {message}\n  Tip: verify the model ID with /model or update athena.toml and run /reload."
                )
            }
            Self::Api { status, message } => {
                format!("Provider error ({status}): {message}")
            }
            Self::Auth(var) => {
                format!(
                    "Missing API key in `{var}`.\n  Tip: run /setup or export {var} and use /reload."
                )
            }
            Self::Http(err) => {
                format!(
                    "Network error: {}\n  Tip: check connectivity, or retry / switch provider with /model.",
                    format_reqwest_error(err)
                )
            }
            Self::Cancelled => "Request cancelled.".to_string(),
            other => other.to_string(),
        }
    }
}

/// Walks the `std::error::Error::source()` chain of a `reqwest::Error` to surface the
/// real root cause (e.g. `connection closed before message completed`, `connection reset`,
/// `DNS error`, `timed out`) instead of opaque `error sending request for url`.
pub fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    while let Some(src) = current {
        let text = src.to_string();
        if !text.trim().is_empty() && !parts.iter().any(|p| p == &text) {
            parts.push(text);
        }
        current = src.source();
    }
    if parts.is_empty() {
        err.to_string()
    } else if err.is_timeout() {
        format!("timed out ({})", parts.join(": "))
    } else {
        parts.join(": ")
    }
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub prompt_cache_align: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallStart {
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        id: String,
        delta: String,
    },
    ToolCallEnd {
        id: String,
    },
    Retry {
        status: Option<u16>,
        delay_ms: u64,
        attempt: u8,
        max_attempts: u8,
        reason: String,
    },
    Usage(TokenUsage),
    Done {
        stop_reason: StopReason,
    },
}

pub type ProviderStream = Pin<Box<dyn Stream<Item = Result<ProviderEvent, ProviderError>> + Send>>;

#[async_trait]
pub trait ProviderAdapter: Send + Sync {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError>;

    fn kind(&self) -> ProviderKind;
}

/// Construct a concrete provider adapter from `ModelConfig` and `SecretResolver`
/// using the default built-in [`ProviderRegistry`].
pub fn create_provider(
    cfg: &ModelConfig,
    secrets: &dyn SecretResolver,
    pricing: PricingTable,
) -> Result<Arc<dyn ProviderAdapter>, ProviderError> {
    ProviderRegistry::with_defaults().create(cfg, secrets, pricing)
}
