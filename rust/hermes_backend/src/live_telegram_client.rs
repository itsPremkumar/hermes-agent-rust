// Live Telegram Bot API HTTP transport for the Rust native gateway.
//
// This module is the impure edge that `live_telegram.rs` deliberately left
// unimplemented. It owns NO admission decision: every send door in
// `TelegramAdapter` has already run the pure core before it calls one of the
// `TelegramTransport` methods implemented here. This module only frames the
// Bot API request, performs the HTTP exchange and maps the answer back to the
// closed `TelegramError` vocabulary.
//
// Fail-closed properties:
// - The base URL, the bot id and a `get_secret(bot_id) -> String` closure are
//   injected. Nothing here reads an env var, a file, a clock or a process
//   global. The host binds the owning profile scope before calling `get_secret`.
// - The token is fetched per call, used only to build the request path, and
//   never stored on the struct. No error, debug output or log line can carry
//   the token, the full URL, a server description or a `reqwest` error (all of
//   those are mapped to static sentences).
// - API method names are a fixed whitelist, so no caller string can change the
//   request path beyond the validated token segment.
// - Every method is bounded by an injected timeout, a cap on retries and a cap
//   on the response body. Redirects and proxies are disabled on the live client.
// - Tests inject an `Fn(method, path, body) -> Result<Value, TelegramError>`
//   seam, so no test opens a socket and every call is deterministic.
//
// HOST WIRING (done by the parent, not here):
// * `pub mod live_telegram_client;` in `src/lib.rs`;
// * build a `LiveTelegramTransport` from the owning profile's bound scope and
//   hand it to `TelegramAdapter::with_transport(config, Rc::new(transport))`;
// * call `poll_updates` from the host's sync poll loop and feed the returned
//   raw update objects to `TelegramAdapter::handle_update`;
// * `new` owns a dedicated current-thread tokio runtime and blocks on it, so
//   it MUST be constructed and called from a synchronous host scope, never
//   from inside an async runtime worker (do not use `Handle::block_on` there).
//   The injected-seam constructor does not create a runtime or a client.

#![deny(warnings)]
#![forbid(unsafe_code)]

use std::time::Duration;

use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::gateway_telegram::MEDIA_KINDS;
use crate::live_telegram::{
    MAX_CALLBACK_ID_BYTES, MAX_FILE_ID_BYTES, MAX_TARGET_BYTES, MediaSend, MessageSend,
    TelegramError, TelegramTransport,
};

// Defaults are injected, never discovered. The host may replace them with
// `with_http`, but every value is revalidated before a transport exists.
pub const DEFAULT_BASE_URL: &str = "https://api.telegram.org";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_MAX_RETRIES: usize = 2;
pub const MAX_RETRIES: usize = 3;
pub const DEFAULT_RETRY_BACKOFF: Duration = Duration::from_millis(100);
pub const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(2);
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_TOKEN_BYTES: usize = 512;
pub const MAX_UPDATE_LIMIT: i64 = 100;

// --------------------------------------------------------------------------- //
// Injected bounds and pure shape helpers
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportLimits {
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub max_retries: usize,
    pub retry_backoff: Duration,
    pub max_response_bytes: usize,
}

impl Default for TransportLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: connect_timeout_for(DEFAULT_TIMEOUT),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_backoff: DEFAULT_RETRY_BACKOFF,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

// The connect leg never outlives the total request budget.
pub fn connect_timeout_for(timeout: Duration) -> Duration {
    timeout.min(MAX_CONNECT_TIMEOUT)
}

pub fn validate_limits(limits: TransportLimits) -> Result<(), TelegramError> {
    if limits.timeout.is_zero()
        || limits.timeout > MAX_TIMEOUT
        || limits.connect_timeout.is_zero()
        || limits.connect_timeout > limits.timeout
        || limits.max_retries > MAX_RETRIES
        || limits.retry_backoff > MAX_RETRY_BACKOFF
        || limits.max_response_bytes == 0
        || limits.max_response_bytes > MAX_RESPONSE_BYTES
    {
        return Err(TelegramError::NotConfigured);
    }
    Ok(())
}

// Accept only an http(s) origin/path with no credentials, query or fragment.
// The error is static: a malformed base URL never has its text echoed back.
pub fn normalize_base_url(base_url: impl AsRef<str>) -> Result<String, TelegramError> {
    let url = Url::parse(base_url.as_ref()).map_err(|_| TelegramError::NotConfigured)?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(TelegramError::NotConfigured);
    }
    if url.host_str().unwrap_or_default().is_empty()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(TelegramError::NotConfigured);
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

// Bot tokens are opaque `digits:letters-dashes_underscores` strings. Refusing
// separators here is what keeps a secret from turning into a path or query
// injection. Nothing is logged when a token fails this check.
fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b':' || byte == b'-' || byte == b'_'
        })
}

fn parse_mode_ok(mode: &str) -> bool {
    mode.is_empty() || matches!(mode, "Markdown" | "MarkdownV2" | "HTML")
}

fn target_ok(target: &str) -> bool {
    !target.trim().is_empty() && target.len() <= MAX_TARGET_BYTES
}

// Ids on the wire are numeric strings; an empty value means "absent". A
// non-numeric value is refused rather than forwarded into a request body.
fn optional_int(value: &str) -> Result<Option<i64>, TelegramError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        trimmed
            .parse::<i64>()
            .map(Some)
            .map_err(|_| TelegramError::MalformedUpdate)
    }
}

// The only API methods this transport can ever address. Caller text never
// reaches the request path.
pub fn media_method(kind: &str) -> Option<&'static str> {
    if !MEDIA_KINDS.contains(&kind) {
        return None;
    }
    match kind {
        "photo" => Some("sendPhoto"),
        "video" => Some("sendVideo"),
        "video_note" => Some("sendVideoNote"),
        "audio" => Some("sendAudio"),
        "voice" => Some("sendVoice"),
        "document" => Some("sendDocument"),
        "sticker" => Some("sendSticker"),
        "animation" => Some("sendAnimation"),
        _ => None,
    }
}

fn message_body(send: &MessageSend) -> Result<Value, TelegramError> {
    if !target_ok(&send.chat_id) || send.text.is_empty() || !parse_mode_ok(&send.parse_mode) {
        return Err(TelegramError::MalformedUpdate);
    }
    let thread_id = optional_int(&send.thread_id)?;
    let reply_to = optional_int(&send.reply_to_message_id)?;
    let mut body = json!({
        "chat_id": send.chat_id,
        "text": send.text,
        "disable_notification": send.disable_notification,
    });
    if let Some(id) = thread_id {
        body["message_thread_id"] = json!(id);
    }
    if let Some(id) = reply_to {
        body["reply_to_message_id"] = json!(id);
    }
    if !send.parse_mode.is_empty() {
        body["parse_mode"] = json!(send.parse_mode);
    }
    Ok(body)
}

fn callback_body(callback_id: &str) -> Result<Value, TelegramError> {
    let id = callback_id.trim();
    if id.is_empty() || id.len() > MAX_CALLBACK_ID_BYTES || id.chars().any(char::is_control) {
        return Err(TelegramError::MalformedUpdate);
    }
    Ok(json!({"callback_query_id": id}))
}

fn media_body(send: &MediaSend) -> Result<(Value, &'static str), TelegramError> {
    let method = media_method(&send.kind).ok_or(TelegramError::MalformedUpdate)?;
    if !target_ok(&send.chat_id)
        || send.file_id.trim().is_empty()
        || send.file_id.len() > MAX_FILE_ID_BYTES
        || !parse_mode_ok(&send.parse_mode)
    {
        return Err(TelegramError::MalformedUpdate);
    }
    let thread_id = optional_int(&send.thread_id)?;
    let mut fields = Map::new();
    fields.insert("chat_id".to_string(), json!(send.chat_id));
    fields.insert(send.kind.clone(), json!(send.file_id));
    if let Some(id) = thread_id {
        fields.insert("message_thread_id".to_string(), json!(id));
    }
    if !send.caption.is_empty() {
        fields.insert("caption".to_string(), json!(send.caption));
    }
    if !send.parse_mode.is_empty() {
        fields.insert("parse_mode".to_string(), json!(send.parse_mode));
    }
    Ok((Value::Object(fields), method))
}

// A Bot API reply is `{"ok": bool, "result": ...}`. The `description` field is
// deliberately never read: Telegram can echo the bot token in it.
fn parse_envelope(value: Value) -> Result<Value, TelegramError> {
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Err(TelegramError::TransportFailed);
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

// --------------------------------------------------------------------------- //
// The injected HTTP seam and the live reqwest-backed implementation
// --------------------------------------------------------------------------- //

// (http method, request path, JSON body) -> raw Bot API JSON envelope.
// The path carries the token; tests use a fake token and assert its shape,
// while every emitted error stays a static sentence.
pub type HttpSeam = dyn Fn(&str, &str, &Value) -> Result<Value, TelegramError>;

fn live_http(base_url: String, limits: TransportLimits) -> Result<Box<HttpSeam>, TelegramError> {
    let client = reqwest::Client::builder()
        .timeout(limits.timeout)
        .connect_timeout(limits.connect_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| TelegramError::NotConfigured)?;
    // Dedicated runtime: the adapter's transport seam is synchronous. Callers
    // must stay off an async worker, or use `with_http` with their own bridge.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| TelegramError::NotConfigured)?;
    let cap = limits.max_response_bytes;
    Ok(Box::new(
        move |http_method: &str, path: &str, body: &Value| {
            let url = format!("{base_url}{path}");
            runtime.block_on(async {
                let request = match http_method {
                    "GET" => client.get(&url),
                    "POST" => client.post(&url),
                    _ => return Err(TelegramError::TransportFailed),
                };
                let mut response = request
                    .json(body)
                    .send()
                    .await
                    .map_err(|_| TelegramError::TransportFailed)?;
                if !response.status().is_success() {
                    return Err(TelegramError::TransportFailed);
                }
                let mut bytes: Vec<u8> = Vec::new();
                loop {
                    let chunk = response
                        .chunk()
                        .await
                        .map_err(|_| TelegramError::TransportFailed)?;
                    let Some(chunk) = chunk else { break };
                    if bytes.len().saturating_add(chunk.len()) > cap {
                        return Err(TelegramError::TransportFailed);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                serde_json::from_slice::<Value>(&bytes).map_err(|_| TelegramError::TransportFailed)
            })
        },
    ))
}

pub struct LiveTelegramTransport {
    bot_id: String,
    _base_url: String,
    limits: TransportLimits,
    get_secret: Box<dyn Fn(&str) -> String>,
    http: Box<HttpSeam>,
}

impl std::fmt::Debug for LiveTelegramTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveTelegramTransport")
            .field("bot_id", &self.bot_id)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl LiveTelegramTransport {
    // Real client. No network I/O happens until a transport method is called.
    pub fn new(
        bot_id: impl Into<String>,
        base_url: impl Into<String>,
        get_secret: impl Fn(&str) -> String + 'static,
    ) -> Result<Self, TelegramError> {
        let base_url: String = base_url.into();
        let base_url = normalize_base_url(base_url)?;
        let limits = TransportLimits::default();
        let http = live_http(base_url.clone(), limits)?;
        Self::from_parts(bot_id, base_url, Box::new(get_secret), limits, http)
    }

    // Deterministic constructor: the host supplies the whole HTTP behaviour.
    // Used by tests and by hosts that already own a runtime or a client.
    pub fn with_http(
        bot_id: impl Into<String>,
        base_url: impl Into<String>,
        get_secret: impl Fn(&str) -> String + 'static,
        limits: TransportLimits,
        http: impl Fn(&str, &str, &Value) -> Result<Value, TelegramError> + 'static,
    ) -> Result<Self, TelegramError> {
        let base_url: String = base_url.into();
        let base_url = normalize_base_url(base_url)?;
        Self::from_parts(
            bot_id,
            base_url,
            Box::new(get_secret),
            limits,
            Box::new(http),
        )
    }

    fn from_parts(
        bot_id: impl Into<String>,
        base_url: String,
        get_secret: Box<dyn Fn(&str) -> String>,
        limits: TransportLimits,
        http: Box<HttpSeam>,
    ) -> Result<Self, TelegramError> {
        let bot_id = bot_id.into();
        if bot_id.trim().is_empty() {
            return Err(TelegramError::NotConfigured);
        }
        validate_limits(limits)?;
        Ok(Self {
            bot_id,
            _base_url: base_url,
            limits,
            get_secret,
            http,
        })
    }

    pub fn bot_id(&self) -> &str {
        &self.bot_id
    }

    pub fn limits(&self) -> &TransportLimits {
        &self.limits
    }

    // Build the token-bearing path. The secret is a local value only: it is
    // consumed into the path string and is never kept on the struct or in an
    // error. An absent or malformed secret refuses closed.
    fn api_path(&self, api_method: &str) -> Result<String, TelegramError> {
        let secret = (self.get_secret)(&self.bot_id);
        if !valid_token(&secret) {
            return Err(TelegramError::NotConfigured);
        }
        Ok(format!("/bot{secret}/{api_method}"))
    }

    // One logical call with bounded retries. Only the static TransportFailed
    // bucket is retried; a policy/configuration refusal never is. Backoff is
    // injected so deterministic callers can set it to zero.
    fn call(&self, http_method: &str, path: &str, body: &Value) -> Result<Value, TelegramError> {
        let mut attempt = 0usize;
        loop {
            let outcome = (self.http)(http_method, path, body).and_then(parse_envelope);
            match outcome {
                Ok(result) => return Ok(result),
                Err(TelegramError::TransportFailed) if attempt < self.limits.max_retries => {
                    attempt += 1;
                    if !self.limits.retry_backoff.is_zero() {
                        std::thread::sleep(self.limits.retry_backoff);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    // Poll helper for the host's ingest loop. Returns only raw update objects;
    // admission stays in `TelegramAdapter::handle_update`.
    pub fn poll_updates(&self, offset: i64, limit: i64) -> Result<Vec<Value>, TelegramError> {
        if offset < 0 || limit < 1 {
            return Err(TelegramError::MalformedUpdate);
        }
        let limit = limit.min(MAX_UPDATE_LIMIT);
        let path = self.api_path("getUpdates")?;
        let body = json!({"offset": offset, "limit": limit});
        let result = self.call("POST", &path, &body)?;
        let updates = result.as_array().ok_or(TelegramError::TransportFailed)?;
        if updates.len() > usize::try_from(limit).unwrap_or(usize::MAX)
            || updates.iter().any(|value| !value.is_object())
        {
            return Err(TelegramError::TransportFailed);
        }
        Ok(updates.clone())
    }
}

impl TelegramTransport for LiveTelegramTransport {
    fn send_message(&self, send: &MessageSend) -> Result<(), TelegramError> {
        let body = message_body(send)?;
        let path = self.api_path("sendMessage")?;
        self.call("POST", &path, &body)?;
        Ok(())
    }

    fn answer_callback(&self, callback_id: &str) -> Result<(), TelegramError> {
        let body = callback_body(callback_id)?;
        let path = self.api_path("answerCallbackQuery")?;
        self.call("POST", &path, &body)?;
        Ok(())
    }

    fn send_media(&self, send: &MediaSend) -> Result<(), TelegramError> {
        let (body, method) = media_body(send)?;
        let path = self.api_path(method)?;
        self.call("POST", &path, &body)?;
        Ok(())
    }
}

// --------------------------------------------------------------------------- //
// Tests: injected seam only. No socket, env, clock or file is touched.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    const TOKEN: &str = "123456:FAKE-TOKEN_abc";

    struct FakeState {
        calls: RefCell<Vec<(String, String, Value)>>,
        secret_reads: Cell<usize>,
    }

    fn envelope(result: Value) -> Value {
        json!({"ok": true, "result": result})
    }

    fn harness<F>(
        token: &'static str,
        max_retries: usize,
        responder: F,
    ) -> (LiveTelegramTransport, Rc<FakeState>)
    where
        F: Fn(&str, &str, &Value, usize) -> Result<Value, TelegramError> + 'static,
    {
        let state = Rc::new(FakeState {
            calls: RefCell::new(Vec::new()),
            secret_reads: Cell::new(0),
        });
        let reads = state.clone();
        let get_secret = move |_bot_id: &str| -> String {
            reads.secret_reads.set(reads.secret_reads.get() + 1);
            token.to_string()
        };
        let seen = state.clone();
        let http = move |method: &str, path: &str, body: &Value| -> Result<Value, TelegramError> {
            let attempt = seen.calls.borrow().len();
            seen.calls
                .borrow_mut()
                .push((method.to_string(), path.to_string(), body.clone()));
            responder(method, path, body, attempt)
        };
        let limits = TransportLimits {
            max_retries,
            retry_backoff: Duration::ZERO,
            ..TransportLimits::default()
        };
        let transport =
            LiveTelegramTransport::with_http("bot-1", DEFAULT_BASE_URL, get_secret, limits, http)
                .expect("valid harness config");
        (transport, state)
    }

    fn transport_with<F>(responder: F) -> (LiveTelegramTransport, Rc<FakeState>)
    where
        F: Fn(&str, &str, &Value, usize) -> Result<Value, TelegramError> + 'static,
    {
        harness(TOKEN, DEFAULT_MAX_RETRIES, responder)
    }

    fn plain_send() -> MessageSend {
        MessageSend {
            chat_id: "12345".to_string(),
            thread_id: String::new(),
            text: "hello".to_string(),
            parse_mode: String::new(),
            reply_to_message_id: String::new(),
            disable_notification: false,
        }
    }

    #[test]
    fn url_shape_and_message_body_use_the_injected_secret() {
        let (transport, state) = transport_with(|_, _, _, _| Ok(envelope(json!({"id": 1}))));
        let send = MessageSend {
            chat_id: "12345".to_string(),
            thread_id: "777".to_string(),
            text: "hello".to_string(),
            parse_mode: "HTML".to_string(),
            reply_to_message_id: "55".to_string(),
            disable_notification: true,
        };
        assert!(transport.send_message(&send).is_ok());
        assert_eq!(state.secret_reads.get(), 1);
        let calls = state.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "POST");
        assert_eq!(calls[0].1, format!("/bot{}/sendMessage", TOKEN));
        assert_eq!(
            format!("https://api.telegram.org{}", calls[0].1),
            format!("https://api.telegram.org/bot{}/sendMessage", TOKEN)
        );
        let body = &calls[0].2;
        assert_eq!(body["chat_id"].as_str(), Some("12345"));
        assert_eq!(body["text"].as_str(), Some("hello"));
        assert_eq!(body["message_thread_id"].as_i64(), Some(777));
        assert_eq!(body["reply_to_message_id"].as_i64(), Some(55));
        assert_eq!(body["parse_mode"].as_str(), Some("HTML"));
        assert_eq!(body["disable_notification"].as_bool(), Some(true));
    }

    #[test]
    fn callback_answer_has_a_fixed_path_and_body() {
        let (transport, state) = transport_with(|_, _, _, _| Ok(envelope(json!(true))));
        assert!(transport.answer_callback("cb-1").is_ok());
        {
            let calls = state.calls.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1, format!("/bot{}/answerCallbackQuery", TOKEN));
            assert_eq!(calls[0].2, json!({"callback_query_id": "cb-1"}));
        }
        assert_eq!(
            transport.answer_callback(""),
            Err(TelegramError::MalformedUpdate)
        );
        assert_eq!(state.calls.borrow().len(), 1);
    }

    #[test]
    fn media_send_uses_the_whitelisted_kind_method() {
        for (kind, method) in [
            ("photo", "sendPhoto"),
            ("video", "sendVideo"),
            ("video_note", "sendVideoNote"),
            ("audio", "sendAudio"),
            ("voice", "sendVoice"),
            ("document", "sendDocument"),
            ("sticker", "sendSticker"),
            ("animation", "sendAnimation"),
        ] {
            assert_eq!(media_method(kind), Some(method));
        }
        assert_eq!(media_method("executable"), None);
        let (transport, state) = transport_with(|_, _, _, _| Ok(envelope(json!({"id": 2}))));
        let media = MediaSend {
            chat_id: "12345".to_string(),
            thread_id: "42".to_string(),
            kind: "photo".to_string(),
            file_id: "opaque-file-token".to_string(),
            caption: "caption".to_string(),
            parse_mode: "MarkdownV2".to_string(),
        };
        assert!(transport.send_media(&media).is_ok());
        {
            let calls = state.calls.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1, format!("/bot{}/sendPhoto", TOKEN));
            assert_eq!(calls[0].2["photo"].as_str(), Some("opaque-file-token"));
            assert_eq!(calls[0].2["caption"].as_str(), Some("caption"));
            assert_eq!(calls[0].2["parse_mode"].as_str(), Some("MarkdownV2"));
            assert_eq!(calls[0].2["message_thread_id"].as_i64(), Some(42));
        }
        let mut bad = media;
        bad.kind = "executable".to_string();
        assert_eq!(
            transport.send_media(&bad),
            Err(TelegramError::MalformedUpdate)
        );
        assert_eq!(state.calls.borrow().len(), 1);
    }

    #[test]
    fn token_and_url_never_leak_into_an_error() {
        let (transport, _) = transport_with(|_, _, _, _| {
            Ok(json!({
                "ok": false,
                "description": format!("bad token {} in https://api.telegram.org/bot{}/sendMessage", TOKEN, TOKEN)
            }))
        });
        let error = transport.send_message(&plain_send()).unwrap_err();
        assert_eq!(error, TelegramError::TransportFailed);
        let rendered = [
            error.as_str().to_string(),
            error.message().to_string(),
            error.to_string(),
            format!("{error:?}"),
        ];
        for text in rendered {
            assert!(!text.contains(TOKEN));
            assert!(!text.contains("api.telegram.org"));
            assert!(!text.contains("bad token"));
        }

        let (bad_secret, state) = harness("bad/token", 0, |_, _, _, _| Ok(envelope(json!(true))));
        assert_eq!(
            bad_secret.send_message(&plain_send()),
            Err(TelegramError::NotConfigured)
        );
        assert!(state.calls.borrow().is_empty());
        assert_eq!(state.secret_reads.get(), 1);
    }

    #[test]
    fn retries_are_bounded_and_only_transport_errors_retry() {
        let (transport, state) =
            harness(TOKEN, 2, |_, _, _, _| Err(TelegramError::TransportFailed));
        assert_eq!(
            transport.send_message(&plain_send()),
            Err(TelegramError::TransportFailed)
        );
        assert_eq!(state.calls.borrow().len(), 3);

        let (policy, policy_state) =
            harness(TOKEN, 2, |_, _, _, _| Err(TelegramError::NotConfigured));
        assert_eq!(
            policy.send_message(&plain_send()),
            Err(TelegramError::NotConfigured)
        );
        assert_eq!(policy_state.calls.borrow().len(), 1);

        let (recovers, recovered_state) = harness(TOKEN, 2, |_, _, _, attempt| {
            if attempt < 2 {
                Err(TelegramError::TransportFailed)
            } else {
                Ok(envelope(json!(true)))
            }
        });
        assert!(recovers.send_message(&plain_send()).is_ok());
        assert_eq!(recovered_state.calls.borrow().len(), 3);
    }

    #[test]
    fn timeout_and_size_shape_is_bounded() {
        let limits = TransportLimits::default();
        assert_eq!(limits.timeout, DEFAULT_TIMEOUT);
        assert_eq!(limits.connect_timeout, connect_timeout_for(DEFAULT_TIMEOUT));
        assert!(limits.connect_timeout <= limits.timeout);
        assert!(limits.timeout <= MAX_TIMEOUT);
        assert_eq!(validate_limits(limits), Ok(()));

        let mut bad = limits;
        bad.timeout = Duration::ZERO;
        assert_eq!(validate_limits(bad), Err(TelegramError::NotConfigured));
        bad = limits;
        bad.connect_timeout = limits.timeout + Duration::from_secs(1);
        assert_eq!(validate_limits(bad), Err(TelegramError::NotConfigured));
        bad = limits;
        bad.max_retries = MAX_RETRIES + 1;
        assert_eq!(validate_limits(bad), Err(TelegramError::NotConfigured));
        bad = limits;
        bad.max_response_bytes = MAX_RESPONSE_BYTES + 1;
        assert_eq!(validate_limits(bad), Err(TelegramError::NotConfigured));

        assert_eq!(
            normalize_base_url("not a url"),
            Err(TelegramError::NotConfigured)
        );
        assert_eq!(
            normalize_base_url("https://user:pw@api.telegram.org"),
            Err(TelegramError::NotConfigured)
        );
        assert_eq!(
            normalize_base_url("https://api.telegram.org/?x=1"),
            Err(TelegramError::NotConfigured)
        );
        assert_eq!(
            normalize_base_url("https://api.telegram.org/"),
            Ok("https://api.telegram.org".to_string())
        );
    }

    #[test]
    fn poll_updates_returns_raw_updates_under_a_bounded_limit() {
        let updates = vec![json!({"update_id": 1}), json!({"update_id": 2})];
        let expected = updates.clone();
        let (transport, state) =
            transport_with(move |_, _, _, _| Ok(envelope(json!(expected.clone()))));
        let got = transport.poll_updates(5, 500).unwrap();
        assert_eq!(got, updates);
        {
            let calls = state.calls.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1, format!("/bot{}/getUpdates", TOKEN));
            assert_eq!(calls[0].2["offset"].as_i64(), Some(5));
            assert_eq!(calls[0].2["limit"].as_i64(), Some(MAX_UPDATE_LIMIT));
        }
        assert_eq!(
            transport.poll_updates(-1, 10),
            Err(TelegramError::MalformedUpdate)
        );
        assert_eq!(state.calls.borrow().len(), 1);

        let (malformed, _) = transport_with(|_, _, _, _| Ok(envelope(json!([1, 2]))));
        assert_eq!(
            malformed.poll_updates(0, 10),
            Err(TelegramError::TransportFailed)
        );
    }
}
