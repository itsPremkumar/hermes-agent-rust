//! OpenAI-compatible HTTP transport with retry/failover decisions and SSE
//! streaming — F3's transport slice on top of the parity-verified classifier,
//! policy and registry modules.
//!
//! No secret material is ever logged or stored in an error: only status codes,
//! provider/model names and bounded body messages are retained.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::anthropic::{self, ThinkingRoute};
use crate::classifier::{ClassifiedError, ErrorInput, classify_api_error};
use crate::sse::{parse_provider_sse_events, provider_stream_error_from_text};

const MAX_ERROR_BODY_CHARS: usize = 2048;

/// Which wire dialect `Transport` speaks. `ChatCompletions` is the existing
/// OpenAI-compatible default; `AnthropicMessages` routes through the F3.7 codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApiMode {
    #[default]
    ChatCompletions,
    AnthropicMessages,
}

impl ApiMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat_completions",
            Self::AnthropicMessages => "anthropic_messages",
        }
    }
}

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cancelled by caller")]
    Cancelled,
    #[error("retry budget exhausted after {attempts} attempts")]
    Exhausted { attempts: usize },
    #[error("configuration error: {0}")]
    Config(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryAction {
    Retry { delay_ms: u64 },
    Fallback,
    Abort,
}

/// Pure retry decision from a classified error and the attempt budget.
/// Non-retryable errors with a fallback hint route to `Fallback`; retryable
/// ones use exponential backoff capped at 30s.
pub fn decide_retry(
    classified: &ClassifiedError,
    attempt: usize,
    max_retries: usize,
    base_delay_ms: u64,
) -> RetryAction {
    if attempt >= max_retries {
        return RetryAction::Abort;
    }
    if !classified.retryable {
        return if classified.should_fallback {
            RetryAction::Fallback
        } else {
            RetryAction::Abort
        };
    }
    let shift = attempt.min(5) as u32;
    let delay = base_delay_ms
        .saturating_mul(1_u64.checked_shl(shift).unwrap_or(u64::MAX))
        .min(30_000);
    RetryAction::Retry { delay_ms: delay }
}

/// Present an Anthropic Messages response in the OpenAI shape the native
/// backend already consumes. Protocol-specific state stays in `provider_data`.
fn anthropic_to_openai(raw: &Value) -> Value {
    let normalized = anthropic::normalize_response(raw, false);
    let mut message = Map::new();
    message.insert("role".to_string(), Value::String("assistant".to_string()));
    message.insert(
        "content".to_string(),
        normalized.content.map_or(Value::Null, Value::String),
    );
    if let Some(calls) = normalized.tool_calls {
        let calls = calls
            .into_iter()
            .map(|tc| {
                let name = tc.get("name").cloned().unwrap_or(Value::Null);
                let arguments = tc.get("arguments").cloned().unwrap_or(Value::String("{}".to_string()));
                let id = tc.get("id").cloned().unwrap_or(Value::Null);
                json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
            })
            .collect::<Vec<_>>();
        message.insert("tool_calls".to_string(), Value::Array(calls));
    }
    if let Some(data) = normalized.provider_data {
        message.insert("provider_data".to_string(), data);
    }
    let mut choice = Map::new();
    choice.insert("message".to_string(), Value::Object(message));
    choice.insert(
        "finish_reason".to_string(),
        Value::String(normalized.finish_reason),
    );
    json!({"choices": [Value::Object(choice)]})
}

pub struct Transport {
    client: Client,
    base_url: String,
    api_key: String,
    model: String,
    provider: String,
    max_retries: usize,
    base_delay_ms: u64,
    api_mode: ApiMode,
    thinking_route: ThinkingRoute,
    preserve_prior: bool,
}

impl Transport {
    pub fn new(
        base_url: &str,
        api_key: &str,
        model: &str,
        provider: &str,
    ) -> Result<Self, TransportError> {
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return Err(TransportError::Config(
                "base_url must be an http(s) URL".to_string(),
            ));
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .map_err(|e| TransportError::Config(e.to_string()))?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            model: model.to_string(),
            provider: provider.to_string(),
            max_retries: 3,
            base_delay_ms: 500,
            api_mode: ApiMode::ChatCompletions,
            thinking_route: ThinkingRoute::Native,
            preserve_prior: true,
        })
    }

    pub fn with_retry(mut self, max_retries: usize, base_delay_ms: u64) -> Self {
        self.max_retries = max_retries;
        self.base_delay_ms = base_delay_ms;
        self
    }

    /// Select the wire dialect. This is a transport-level decision only: the
    /// F3.7 codec stays pure and the route/preserve facts are injected below.
    pub fn with_api_mode(mut self, mode: ApiMode) -> Self {
        self.api_mode = mode;
        self
    }

    pub fn with_thinking_route(mut self, route: ThinkingRoute, preserve_prior: bool) -> Self {
        self.thinking_route = route;
        self.preserve_prior = preserve_prior;
        self
    }

    /// Clone this transport for a different model on the same route.
    pub fn with_model(&self, model: &str) -> Self {
        Self {
            client: self.client.clone(),
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            model: model.to_string(),
            provider: self.provider.clone(),
            max_retries: self.max_retries,
            base_delay_ms: self.base_delay_ms,
            api_mode: self.api_mode,
            thinking_route: self.thinking_route,
            preserve_prior: self.preserve_prior,
        }
    }

    fn body_for(&self, messages: &[Value], tools: Option<&[Value]>, stream: bool) -> Value {
        match self.api_mode {
            ApiMode::AnthropicMessages => anthropic::build_kwargs(
                &self.model,
                messages,
                tools,
                None,
                None,
                None,
                anthropic::BuildOptions {
                    route: self.thinking_route,
                    preserve_prior: self.preserve_prior,
                    ..anthropic::BuildOptions::default()
                },
            ),
            ApiMode::ChatCompletions => {
                let mut body = json!({"model": self.model, "messages": messages});
                if let Some(specs) = tools {
                    body["tools"] = json!(specs);
                    body["tool_choice"] = json!("auto");
                }
                if stream {
                    body["stream"] = json!(true);
                }
                body
            }
        }
    }

    fn endpoint(&self) -> String {
        match self.api_mode {
            ApiMode::ChatCompletions => format!("{}/chat/completions", self.base_url),
            ApiMode::AnthropicMessages => {
                if self.base_url.ends_with("/v1/messages") {
                    self.base_url.clone()
                } else if self.base_url.ends_with("/v1") {
                    format!("{}/messages", self.base_url)
                } else {
                    format!("{}/v1/messages", self.base_url)
                }
            }
        }
    }

    fn classify(&self, status: u16, text: &str) -> ClassifiedError {
        let parsed: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let error_obj = parsed.get("error");
        let message = error_obj
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| text.chars().take(MAX_ERROR_BODY_CHARS).collect());
        let code = error_obj.and_then(|e| e.get("code")).and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        });
        classify_api_error(&ErrorInput {
            status_code: Some(i64::from(status)),
            message: text,
            body_message: Some(message.as_str()),
            body_code: code,
            body_status_code: None,
            provider: &self.provider,
            model: &self.model,
        })
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response, TransportError> {
        let request = self.client.post(self.endpoint());
        let request = match self.api_mode {
            ApiMode::ChatCompletions => request.bearer_auth(&self.api_key),
            ApiMode::AnthropicMessages => request
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", "2023-06-01"),
        };
        request
            .json(body)
            .send()
            .await
            .map_err(TransportError::from)
    }

    /// Non-streaming chat completion with retry handling.
    pub async fn chat(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
    ) -> Result<Value, TransportError> {
        let body = self.body_for(messages, tools, false);
        let mut attempt = 0usize;
        loop {
            let response = self.send(&body).await?;
            let status = response.status().as_u16();
            if status < 400 {
                let value = response
                    .json::<Value>()
                    .await
                    .map_err(TransportError::from)?;
                return Ok(match self.api_mode {
                    ApiMode::ChatCompletions => value,
                    ApiMode::AnthropicMessages => anthropic_to_openai(&value),
                });
            }
            let text = response.text().await.unwrap_or_default();
            let classified = self.classify(status, &text);
            match decide_retry(&classified, attempt, self.max_retries, self.base_delay_ms) {
                RetryAction::Retry { delay_ms } => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                RetryAction::Fallback | RetryAction::Abort => {
                    return Err(TransportError::Http {
                        status,
                        message: classified.message,
                    });
                }
            }
        }
    }

    /// Streaming chat completion. `on_delta` is called for each text delta as
    /// it arrives (real time). `cancelled` is checked between chunks.
    pub async fn chat_stream<F>(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        on_delta: &mut F,
        cancelled: &AtomicBool,
    ) -> Result<String, TransportError>
    where
        F: FnMut(&str),
    {
        let body = self.body_for(messages, tools, true);
        let mut attempt = 0usize;
        loop {
            let response = self.send(&body).await?;
            let status = response.status().as_u16();
            if status >= 400 {
                let text = response.text().await.unwrap_or_default();
                let classified = self.classify(status, &text);
                match decide_retry(&classified, attempt, self.max_retries, self.base_delay_ms) {
                    RetryAction::Retry { delay_ms } => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    _ => {
                        return Err(TransportError::Http {
                            status,
                            message: classified.message,
                        });
                    }
                }
            }

            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            let mut event_text = String::new();
            let mut full = String::new();

            while let Some(chunk) = stream.next().await {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(TransportError::Cancelled);
                }
                let chunk = chunk.map_err(TransportError::from)?;
                buffer.push_str(&String::from_utf8_lossy(&chunk));

                while let Some(pos) = buffer.find('\n') {
                    let line: String = buffer.drain(..=pos).collect();
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        if event_text.is_empty() {
                            continue;
                        }
                        for event in parse_provider_sse_events(&event_text) {
                            if let Some(err) = provider_stream_error_from_text(&event.data, None) {
                                return Err(TransportError::Http {
                                    status: err
                                        .status_code
                                        .and_then(|c| u16::try_from(c).ok())
                                        .unwrap_or(200),
                                    message: err.format_message(),
                                });
                            }
                            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                                let content = match self.api_mode {
                                    ApiMode::ChatCompletions => value
                                        .get("choices")
                                        .and_then(Value::as_array)
                                        .and_then(|c| c.first())
                                        .and_then(|c| c.get("delta"))
                                        .and_then(|d| d.get("content"))
                                        .and_then(Value::as_str),
                                    ApiMode::AnthropicMessages => {
                                        let delta = value.get("delta");
                                        let is_text = delta
                                            .and_then(|d| d.get("type"))
                                            .and_then(Value::as_str)
                                            == Some("text_delta");
                                        if is_text {
                                            delta
                                                .and_then(|d| d.get("text"))
                                                .and_then(Value::as_str)
                                        } else {
                                            None
                                        }
                                    }
                                };
                                if let Some(content) = content {
                                    on_delta(content);
                                    full.push_str(content);
                                }
                            }
                        }
                        event_text.clear();
                    } else if trimmed.starts_with("data:") {
                        // Keep the full `data:` field: the SSE parser is
                        // line-based and expects the prefix it recognizes.
                        event_text.push_str(trimmed);
                        event_text.push('\n');
                    }
                }
            }
            return Ok(full);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::FailoverReason;

    fn classified(reason: FailoverReason, retryable: bool, fallback: bool) -> ClassifiedError {
        ClassifiedError {
            reason,
            status_code: None,
            message: String::new(),
            retryable,
            should_compress: false,
            should_rotate_credential: false,
            should_fallback: fallback,
        }
    }

    #[test]
    fn retry_backoff_is_exponential_and_capped() {
        let c = classified(FailoverReason::RateLimit, true, true);
        assert_eq!(
            decide_retry(&c, 0, 5, 500),
            RetryAction::Retry { delay_ms: 500 }
        );
        assert_eq!(
            decide_retry(&c, 1, 5, 500),
            RetryAction::Retry { delay_ms: 1000 }
        );
        assert_eq!(decide_retry(&c, 9, 5, 500), RetryAction::Abort);
    }

    #[test]
    fn non_retryable_routes_to_fallback_or_abort() {
        let with_fallback = classified(FailoverReason::Auth, false, true);
        assert_eq!(
            decide_retry(&with_fallback, 0, 5, 500),
            RetryAction::Fallback
        );
        let no_fallback = classified(FailoverReason::SslCertVerification, false, false);
        assert_eq!(decide_retry(&no_fallback, 0, 5, 500), RetryAction::Abort);
    }

    #[test]
    fn rejects_non_http_base_url() {
        assert!(Transport::new("not-a-url", "key", "model", "openai").is_err());
    }
}
