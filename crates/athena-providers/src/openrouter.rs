use std::collections::BTreeMap;

use async_trait::async_trait;
use athena_types::ProviderKind;
use reqwest::Client;
use tokio_util::sync::CancellationToken;

use crate::openai::OpenAiChatCodec;
use crate::pricing::PricingTable;
use crate::standard::{AuthScheme, StandardProvider, StandardProviderConfig};
use crate::{ChatRequest, ProviderAdapter, ProviderError, ProviderStream};

pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_REFERER: &str = "https://github.com/athena-dev/athena";
pub const DEFAULT_TITLE: &str = "Athena";

/// OpenRouter provider built on [`StandardProvider<OpenAiChatCodec>`].
pub struct OpenRouterAdapter {
    inner: StandardProvider<OpenAiChatCodec>,
}

impl OpenRouterAdapter {
    pub fn new(
        client: Client,
        base_url: String,
        api_key: String,
        pricing: PricingTable,
        extra_headers: BTreeMap<String, String>,
    ) -> Self {
        let cfg = StandardProviderConfig::new(ProviderKind::OpenRouter, base_url)
            .with_api_key(Some(api_key))
            .with_auth(AuthScheme::Bearer)
            .with_header("HTTP-Referer", DEFAULT_REFERER)
            .with_header("X-Title", DEFAULT_TITLE)
            .with_headers(extra_headers)
            .with_pricing(pricing);
        Self {
            inner: StandardProvider::new(client, cfg, OpenAiChatCodec::new(true)),
        }
    }
}

#[async_trait]
impl ProviderAdapter for OpenRouterAdapter {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        self.inner.stream_chat(req, cancel).await
    }

    fn kind(&self) -> ProviderKind {
        self.inner.kind()
    }
}
