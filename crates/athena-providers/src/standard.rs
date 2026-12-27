use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use athena_types::ProviderKind;
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::pricing::PricingTable;
use crate::sse::{SseFrame, SseParser, send_with_retry_notified};
use crate::{
    ChatRequest, ProviderAdapter, ProviderError, ProviderEvent, ProviderStream, StopReason,
};

/// Authentication header strategy for [`StandardProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthScheme {
    None,
    Bearer,
    Header(String),
}

/// Configuration for a [`StandardProvider`].
#[derive(Debug, Clone)]
pub struct StandardProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub auth: AuthScheme,
    pub default_headers: BTreeMap<String, String>,
    pub pricing: PricingTable,
    pub max_retries: usize,
    pub initial_backoff: Duration,
}

impl StandardProviderConfig {
    pub fn new(kind: ProviderKind, base_url: impl Into<String>) -> Self {
        Self {
            kind,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: None,
            auth: AuthScheme::Bearer,
            default_headers: BTreeMap::new(),
            pricing: PricingTable::default(),
            max_retries: 3,
            initial_backoff: Duration::from_millis(250),
        }
    }

    pub fn with_api_key(mut self, api_key: Option<String>) -> Self {
        self.api_key = api_key;
        self
    }

    pub fn with_auth(mut self, auth: AuthScheme) -> Self {
        self.auth = auth;
        self
    }

    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_headers.insert(key.into(), value.into());
        self
    }

    pub fn with_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        for (k, v) in headers {
            self.default_headers.insert(k, v);
        }
        self
    }

    pub fn with_pricing(mut self, pricing: PricingTable) -> Self {
        self.pricing = pricing;
        self
    }

    pub fn with_retries(mut self, max_retries: usize, initial_backoff: Duration) -> Self {
        self.max_retries = max_retries;
        self.initial_backoff = initial_backoff;
        self
    }
}

/// Wire-format codec plugged into [`StandardProvider`] to implement any custom HTTP/SSE provider.
pub trait ProviderCodec: Send + Sync + 'static {
    /// Per-stream mutable state (e.g. partial tool-call accumulators, stop reason).
    type StreamState: Default + Send + 'static;

    /// Builds the full request URL given the normalized `base_url` and request.
    fn endpoint_url(&self, base_url: &str, req: &ChatRequest) -> String;

    /// Serializes a [`ChatRequest`] into the provider's JSON request payload.
    fn build_request_body(&self, req: &ChatRequest) -> Value;

    /// Optional per-request HTTP headers layered over `StandardProviderConfig::default_headers`.
    fn extra_headers(&self, _req: &ChatRequest) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Optional fallback JSON payload when a strict endpoint rejects a request (e.g. HTTP 400 on `stream_options`).
    fn fallback_request_body(
        &self,
        _req: &ChatRequest,
        _status: u16,
        _body: &str,
    ) -> Option<Value> {
        None
    }

    /// Parses one SSE frame into zero or more [`ProviderEvent`]s.
    /// Return `Ok((events, true))` when this frame terminates the stream.
    fn parse_sse_frame(
        &self,
        frame: &SseFrame,
        model: &str,
        kind: &ProviderKind,
        pricing: &PricingTable,
        state: &mut Self::StreamState,
    ) -> Result<(Vec<ProviderEvent>, bool), ProviderError>;

    /// Emits final events when the underlying byte stream ends without a terminating frame.
    fn finish_stream(&self, _state: &mut Self::StreamState) -> Vec<ProviderEvent> {
        vec![ProviderEvent::Done {
            stop_reason: StopReason::EndTurn,
        }]
    }
}

/// Reusable HTTP/SSE streaming provider implementation parameterized by a [`ProviderCodec`].
///
/// Handles connection retries with exponential backoff, auth header injection,
/// custom default/per-request headers, incremental SSE parsing, and cancellation.
pub struct StandardProvider<C: ProviderCodec> {
    client: Client,
    config: StandardProviderConfig,
    codec: std::sync::Arc<C>,
}

impl<C: ProviderCodec> StandardProvider<C> {
    pub fn new(client: Client, config: StandardProviderConfig, codec: C) -> Self {
        Self {
            client,
            config,
            codec: std::sync::Arc::new(codec),
        }
    }

    pub fn with_default_client(
        config: StandardProviderConfig,
        codec: C,
    ) -> Result<Self, ProviderError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .tcp_keepalive(Some(Duration::from_secs(20)))
            .pool_idle_timeout(Some(Duration::from_secs(25)))
            .build()
            .map_err(ProviderError::Http)?;
        Ok(Self::new(client, config, codec))
    }

    pub fn config(&self) -> &StandardProviderConfig {
        &self.config
    }
}

#[async_trait]
impl<C: ProviderCodec> ProviderAdapter for StandardProvider<C> {
    async fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<ProviderStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let url = self.codec.endpoint_url(&self.config.base_url, &req);
        let payload = self.codec.build_request_body(&req);
        let req_headers = self.codec.extra_headers(&req);

        let client = self.client.clone();
        let api_key = self.config.api_key.clone();
        let auth = self.config.auth.clone();
        let default_headers = self.config.default_headers.clone();
        let pricing = self.config.pricing.clone();
        let kind = self.config.kind.clone();
        let model = req.model.clone();
        let codec = std::sync::Arc::clone(&self.codec);
        let max_retries = self.config.max_retries;
        let initial_backoff = self.config.initial_backoff;

        let (tx, rx) = mpsc::channel::<Result<ProviderEvent, ProviderError>>(64);
        tokio::spawn(async move {
            let send_once = |body: &Value| {
                let mut builder = client.post(&url).json(body);
                match (&auth, &api_key) {
                    (AuthScheme::Bearer, Some(key)) => {
                        builder = builder.bearer_auth(key);
                    }
                    (AuthScheme::Header(name), Some(key)) => {
                        builder = builder.header(name.as_str(), key.as_str());
                    }
                    _ => {}
                }
                for (name, value) in &default_headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                for (name, value) in &req_headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                builder
            };

            let resp_res = send_with_retry_notified(
                || send_once(&payload),
                &cancel,
                max_retries,
                initial_backoff,
                |notice| {
                    let _ = tx.try_send(Ok(ProviderEvent::Retry {
                        status: notice.status,
                        delay_ms: notice.delay_ms,
                        attempt: notice.attempt,
                        max_attempts: notice.max_attempts,
                        reason: notice.reason,
                    }));
                },
            )
            .await;

            let resp = match resp_res {
                Ok(r) => r,
                Err(ProviderError::Api {
                    status,
                    ref message,
                }) => {
                    if let Some(fb_payload) = codec.fallback_request_body(&req, status, message) {
                        match send_with_retry_notified(
                            || send_once(&fb_payload),
                            &cancel,
                            max_retries,
                            initial_backoff,
                            |notice| {
                                let _ = tx.try_send(Ok(ProviderEvent::Retry {
                                    status: notice.status,
                                    delay_ms: notice.delay_ms,
                                    attempt: notice.attempt,
                                    max_attempts: notice.max_attempts,
                                    reason: notice.reason,
                                }));
                            },
                        )
                        .await
                        {
                            Ok(r) => r,
                            Err(e) => {
                                let _ = tx.send(Err(e)).await;
                                return;
                            }
                        }
                    } else {
                        let _ = tx
                            .send(Err(ProviderError::Api {
                                status,
                                message: message.clone(),
                            }))
                            .await;
                        return;
                    }
                }
                Err(ProviderError::RequestTooLarge {
                    model: m,
                    limit_tokens,
                    requested_tokens,
                    message,
                    hint,
                }) => {
                    let filled_model = if m.is_empty() { model.clone() } else { m };
                    let _ = tx
                        .send(Err(ProviderError::RequestTooLarge {
                            model: filled_model,
                            limit_tokens,
                            requested_tokens,
                            message,
                            hint,
                        }))
                        .await;
                    return;
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            };

            let mut parser = SseParser::default();
            let mut byte_stream = resp.bytes_stream();
            let mut state = C::StreamState::default();

            loop {
                let next = tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(ProviderError::Cancelled)).await;
                        return;
                    }
                    chunk = byte_stream.next() => chunk,
                };
                let Some(chunk_res) = next else {
                    break;
                };
                let chunk = match chunk_res {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(ProviderError::Http(e))).await;
                        return;
                    }
                };
                for frame in parser.push_chunk(&chunk) {
                    match codec.parse_sse_frame(&frame, &model, &kind, &pricing, &mut state) {
                        Ok((events, done)) => {
                            for ev in events {
                                let _ = tx.send(Ok(ev)).await;
                            }
                            if done {
                                return;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e)).await;
                            return;
                        }
                    }
                }
            }

            for frame in parser.finish() {
                match codec.parse_sse_frame(&frame, &model, &kind, &pricing, &mut state) {
                    Ok((events, done)) => {
                        for ev in events {
                            let _ = tx.send(Ok(ev)).await;
                        }
                        if done {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }

            for ev in codec.finish_stream(&mut state) {
                let _ = tx.send(Ok(ev)).await;
            }
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }

    fn kind(&self) -> ProviderKind {
        self.config.kind.clone()
    }
}
