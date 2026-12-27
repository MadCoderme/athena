use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use reqwest::{RequestBuilder, Response, StatusCode};
use tokio_util::sync::CancellationToken;

use crate::{ProviderError, format_reqwest_error};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

/// Incremental Server-Sent Events parser resilient to arbitrary TCP chunk splits.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: String,
    current_event: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        let text = String::from_utf8_lossy(chunk);
        self.buffer.push_str(&text);
        let mut frames = Vec::new();

        while let Some(pos) = self.buffer.find('\n') {
            let mut line = self.buffer[..pos].to_string();
            self.buffer.drain(..=pos);
            if line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if let Some(frame) = self.flush_frame() {
                    frames.push(frame);
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("event:") {
                self.current_event = Some(rest.trim_start().to_string());
            } else if let Some(rest) = line.strip_prefix("data:") {
                self.data_lines.push(rest.trim_start().to_string());
            }
        }
        frames
    }

    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("data:") {
                self.data_lines.push(rest.trim_start().to_string());
            } else if let Some(rest) = line.strip_prefix("event:") {
                self.current_event = Some(rest.trim_start().to_string());
            }
        }
        if let Some(frame) = self.flush_frame() {
            frames.push(frame);
        }
        frames
    }

    fn flush_frame(&mut self) -> Option<SseFrame> {
        if self.data_lines.is_empty() {
            self.current_event = None;
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = self.current_event.take();
        Some(SseFrame { event, data })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryNotice {
    pub status: Option<u16>,
    pub delay_ms: u64,
    pub attempt: u8,
    pub max_attempts: u8,
    pub reason: String,
}

/// Sends an HTTP request with exponential backoff on `429` / `5xx` and transient network errors.
pub async fn send_with_retry<F>(
    build_req: F,
    cancel: &CancellationToken,
    max_retries: usize,
    initial_backoff: Duration,
) -> Result<Response, ProviderError>
where
    F: FnMut() -> RequestBuilder,
{
    send_with_retry_notified(build_req, cancel, max_retries, initial_backoff, |_| {}).await
}

/// Like [`send_with_retry`], but invokes `on_retry` with a [`RetryNotice`] before sleeping.
pub async fn send_with_retry_notified<F, N>(
    mut build_req: F,
    cancel: &CancellationToken,
    max_retries: usize,
    initial_backoff: Duration,
    mut on_retry: N,
) -> Result<Response, ProviderError>
where
    F: FnMut() -> RequestBuilder,
    N: FnMut(RetryNotice),
{
    let mut backoff = initial_backoff;
    let mut attempt = 0;
    let mut did_immediate_reset_retry = false;

    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let resp_res = tokio::select! {
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = build_req().send() => res,
        };

        match resp_res {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return Ok(resp);
                }
                let retryable = status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
                let retry_after = parse_retry_after(&resp);
                let header_reset = resp
                    .headers()
                    .get("x-ratelimit-reset")
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let body = resp.text().await.unwrap_or_default();
                let is_payload_too_large = status == StatusCode::PAYLOAD_TOO_LARGE
                    || (status == StatusCode::TOO_MANY_REQUESTS
                        && is_request_too_large_body(&body));
                if is_payload_too_large {
                    return Err(parse_request_too_large("", &body));
                }
                let is_daily_limit =
                    status == StatusCode::TOO_MANY_REQUESTS && is_daily_rate_limit(&body);
                if retryable && !is_daily_limit && attempt < max_retries {
                    let delay = retry_after.unwrap_or(backoff);
                    on_retry(RetryNotice {
                        status: Some(status.as_u16()),
                        delay_ms: delay.as_millis() as u64,
                        attempt: (attempt + 1) as u8,
                        max_attempts: max_retries as u8,
                        reason: if status == StatusCode::TOO_MANY_REQUESTS {
                            "rate limited".to_string()
                        } else {
                            format!("server error {}", status.as_u16())
                        },
                    });
                    sleep_or_cancel(delay, cancel).await?;
                    backoff = (backoff * 2).min(Duration::from_secs(16));
                    attempt += 1;
                    continue;
                }
                if status == StatusCode::TOO_MANY_REQUESTS {
                    return Err(ProviderError::RateLimited(format_rate_limit_error(
                        &body,
                        retry_after,
                        header_reset.as_deref(),
                    )));
                }
                return Err(ProviderError::Api {
                    status: status.as_u16(),
                    message: format_api_error(status.as_u16(), &body),
                });
            }
            Err(err) => {
                let root_cause = format_reqwest_error(&err);
                let is_reset_or_eof = is_connection_reset_or_eof(&root_cause);
                let retryable =
                    err.is_connect() || err.is_timeout() || err.is_request() || is_reset_or_eof;

                // Retry immediately ONCE on stale pooled socket / connection reset / broken pipe
                // without consuming a counted retry attempt.
                if is_reset_or_eof && !did_immediate_reset_retry {
                    did_immediate_reset_retry = true;
                    on_retry(RetryNotice {
                        status: None,
                        delay_ms: 0,
                        attempt: 1,
                        max_attempts: max_retries.max(1) as u8,
                        reason: format!("reconnecting after dropped socket ({root_cause})"),
                    });
                    continue;
                }

                if retryable && attempt < max_retries {
                    let delay = network_retry_delay(attempt, backoff);
                    on_retry(RetryNotice {
                        status: None,
                        delay_ms: delay.as_millis() as u64,
                        attempt: (attempt + 1) as u8,
                        max_attempts: max_retries as u8,
                        reason: root_cause,
                    });
                    sleep_or_cancel(delay, cancel).await?;
                    backoff = (backoff * 2).min(Duration::from_secs(16));
                    attempt += 1;
                    continue;
                }
                return Err(ProviderError::Http(err));
            }
        }
    }
}

fn is_connection_reset_or_eof(cause: &str) -> bool {
    let lower = cause.to_lowercase();
    lower.contains("connection closed before message completed")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("unexpected eof")
        || lower.contains("incomplete message")
}

fn network_retry_delay(attempt: usize, current_backoff: Duration) -> Duration {
    // Preserve fast tiny backoffs in unit tests (`initial_backoff < 100ms`).
    if current_backoff < Duration::from_millis(100) {
        return current_backoff;
    }
    match attempt {
        0 => Duration::from_millis(500),
        1 => Duration::from_millis(1_500),
        _ => Duration::from_millis(3_500),
    }
}

async fn sleep_or_cancel(
    duration: Duration,
    cancel: &CancellationToken,
) -> Result<(), ProviderError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = tokio::time::sleep(duration) => Ok(()),
    }
}

fn parse_retry_after(resp: &Response) -> Option<Duration> {
    let val = resp.headers().get("retry-after")?.to_str().ok()?;
    let secs: u64 = val.trim().parse().ok()?;
    Some(Duration::from_secs(secs.min(30)))
}

fn is_request_too_large_body(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("request too large") && lower.contains("limit ") && lower.contains("requested ")
}

/// Extracts a clean human-readable message from non-2xx JSON error bodies.
pub fn format_api_error(_status: u16, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        let err_obj = val.get("error").unwrap_or(&val);
        let msg = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let code = err_obj
            .get("code")
            .or_else(|| err_obj.get("type"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(m) = msg {
            return if let Some(c) = code {
                format!("{m} ({c})")
            } else {
                m.to_string()
            };
        }
    }
    let single_line = body.lines().next().unwrap_or(body).trim();
    truncate_error_body(single_line)
}

/// Parses an HTTP `413` (or Groq `429` ITPM/TPM `Request too large`) payload into
/// [`ProviderError::RequestTooLarge`] extracting `Limit (\d+)` and `Requested (\d+)`.
pub fn parse_request_too_large(model: &str, body: &str) -> ProviderError {
    static RE_LIMIT: OnceLock<Regex> = OnceLock::new();
    static RE_REQUESTED: OnceLock<Regex> = OnceLock::new();

    let re_limit =
        RE_LIMIT.get_or_init(|| Regex::new(r"(?i)limit\s+([\d,]+)").expect("limit regex"));
    let re_req = RE_REQUESTED
        .get_or_init(|| Regex::new(r"(?i)requested\s+([\d,]+)").expect("requested regex"));

    let raw_msg = if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        val.get("error")
            .and_then(|e| e.get("message"))
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| truncate_error_body(body.trim()))
    } else {
        truncate_error_body(body.trim())
    };

    let parse_num = |re: &Regex| -> Option<u64> {
        re.captures(&raw_msg)
            .and_then(|caps| caps.get(1))
            .and_then(|m| m.as_str().replace(',', "").parse::<u64>().ok())
    };

    ProviderError::RequestTooLarge {
        model: model.to_string(),
        limit_tokens: parse_num(re_limit),
        requested_tokens: parse_num(re_req),
        message: raw_msg,
        hint: Some("Try /compact, /model, or set max_request_tokens in athena.toml.".to_string()),
    }
}

fn is_daily_rate_limit(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("per-day")
        || lower.contains("per day")
        || lower.contains("daily limit")
        || lower.contains("free-models-per-day")
        || lower.contains("quota exceeded")
}

/// Parses an HTTP 429 JSON error body into a clean human-readable message including
/// reset time and remedy hint instead of dumping raw JSON blobs.
pub fn format_rate_limit_error(
    body: &str,
    retry_after: Option<Duration>,
    header_reset: Option<&str>,
) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let mut message: Option<String> = None;
    let mut reset_info: Option<String> = None;
    let mut hint: Option<String> = None;

    if let Some(val) = parsed {
        let err_obj = val.get("error").unwrap_or(&val);
        if let Some(msg) = err_obj.get("message").and_then(|v| v.as_str()) {
            message = Some(msg.trim().to_string());
        } else if let Some(msg) = err_obj
            .get("metadata")
            .and_then(|m| m.get("raw"))
            .and_then(|v| v.as_str())
        {
            message = Some(msg.trim().to_string());
        }
        if let Some(r) = err_obj
            .get("reset_at")
            .or_else(|| err_obj.get("reset"))
            .or_else(|| {
                err_obj
                    .get("metadata")
                    .and_then(|m| m.get("headers"))
                    .and_then(|h| h.get("X-RateLimit-Reset"))
            })
            .and_then(|v| v.as_str())
        {
            reset_info = Some(r.to_string());
        }
        if let Some(h) = err_obj
            .get("remedy_hint")
            .or_else(|| err_obj.get("hint"))
            .and_then(|v| v.as_str())
        {
            hint = Some(h.trim().to_string());
        }
    }

    if reset_info.is_none() {
        if let Some(h) = header_reset {
            reset_info = Some(h.to_string());
        } else if let Some(d) = retry_after {
            reset_info = Some(format!("in {}s", d.as_secs()));
        }
    }

    let msg_text = message.unwrap_or_else(|| truncate_error_body(body));
    let mut out = format!("Rate limit exceeded (429): {msg_text}");
    if let Some(reset) = reset_info {
        out.push_str(&format!(" | reset: {reset}"));
    }
    if let Some(h) = hint {
        out.push_str(&format!(" | hint: {h}"));
    }
    out
}

fn truncate_error_body(body: &str) -> String {
    const LIMIT: usize = 600;
    if body.len() <= LIMIT {
        body.to_string()
    } else {
        let end = body
            .char_indices()
            .take_while(|(i, _)| *i < LIMIT)
            .last()
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(LIMIT);
        format!("{}...", &body[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_429_json_rate_limit_cleanly() {
        let body = r#"{
            "error": {
                "message": "Rate limit exceeded: free-models-per-day.",
                "code": 429,
                "metadata": { "headers": { "X-RateLimit-Reset": "2026-12-25T00:00:00Z" } },
                "remedy_hint": "Switch to a fallback model or wait until reset."
            }
        }"#;
        let msg = format_rate_limit_error(body, None, None);
        assert!(msg.contains("Rate limit exceeded (429):"));
        assert!(msg.contains("free-models-per-day."));
        assert!(msg.contains("reset: 2026-12-25T00:00:00Z"));
        assert!(msg.contains("hint: Switch to a fallback model"));
        assert!(!msg.contains("{"));
    }

    #[test]
    fn parses_413_itpm_tpm_and_clean_api_errors() {
        let groq_413 = r#"{
            "error": {
                "message": "Request too large for model `qwen/qwen3-32b` in organization `org_123` on tokens per minute (TPM): Limit 8,000, Requested 11,420, please reduce your message size and try again.",
                "type": "tokens",
                "code": "rate_limit_exceeded"
            }
        }"#;
        let err = parse_request_too_large("qwen/qwen3-32b", groq_413);
        match &err {
            ProviderError::RequestTooLarge {
                model,
                limit_tokens,
                requested_tokens,
                ..
            } => {
                assert_eq!(model, "qwen/qwen3-32b");
                assert_eq!(*limit_tokens, Some(8_000));
                assert_eq!(*requested_tokens, Some(11_420));
            }
            other => panic!("expected RequestTooLarge, got {other:?}"),
        }
        let clean_413 = err.format_clean();
        assert!(clean_413.contains("11420 > 8000 tokens"));
        assert!(!clean_413.contains('{'));

        let body_404 =
            r#"{"error":{"message":"No endpoints found for model foo.","code":"model_not_found"}}"#;
        let err_404 = ProviderError::Api {
            status: 404,
            message: format_api_error(404, body_404),
        };
        let clean_404 = err_404.format_clean();
        assert!(clean_404.contains("No endpoints found"));
        assert!(clean_404.contains("/model"));
        assert!(!clean_404.contains('{'));

        let err_401 = ProviderError::Api {
            status: 401,
            message: format_api_error(401, r#"{"error":{"message":"Invalid API key"}}"#),
        };
        assert!(err_401.format_clean().contains("/reload"));
    }

    #[test]
    fn parses_split_sse_chunks_and_multiline_data() {
        let mut parser = SseParser::default();
        assert!(parser.push_chunk(b"event: content_").is_empty());
        assert!(
            parser
                .push_chunk(b"block_delta\r\ndata: line1\n")
                .is_empty()
        );
        let frames = parser.push_chunk(b"data: line2\n\n: keepalive\n\ndata: done\n\n");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].event.as_deref(), Some("content_block_delta"));
        assert_eq!(frames[0].data, "line1\nline2");
        assert_eq!(frames[1].event, None);
        assert_eq!(frames[1].data, "done");
    }
}
