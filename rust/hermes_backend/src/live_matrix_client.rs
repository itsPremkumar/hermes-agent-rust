// Live Matrix sync/media/join HTTP transport for the Rust native gateway.
//
// This file supplies the REAL, socket-backed `MatrixTransport` implementation for the
// transport shell in `live_matrix_adapter.rs`. That shell owns every admission decision
// (via `crate::gateway_matrix`); this module owns exactly one thing: turning an already
// admitted operation into a Matrix Client-Server API request and mapping the outcome back
// into the closed `MatrixError` vocabulary.
//
// Security shape (all facts are injected; nothing is read from ambient state):
// - The homeserver base URL is injected through `LiveMatrixConfig`. No env, filesystem,
//   clock, process table or home derivation happens here.
// - The access token is NOT stored. A host-supplied closure is called for EVERY request
//   and may return `None` (an unbound or foreign profile scope) at any time; that fails
//   closed before any bytes reach the seam. The host owns profile binding and rotation.
// - Every HTTP interaction goes through the injected `MatrixHttp` seam. `ReqwestHttp` is
//   the real reqwest-backed seam; tests use a fake. There is no default client inside
//   `LiveMatrixClient` and no fake success path.
// - Errors are the same closed `MatrixError` enum the adapter already exposes. No variant
//   carries a token, room id, message body, homeserver URL or server error text; raw
//   identifiers are used only inside comparisons and URL construction.
// - Retries are bounded by an injected attempt count and an injected set of retryable
//   statuses. `sync` never computes a since token: it returns the server-supplied
//   `next_batch` only after validating it, so the host advances from an injected fact.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_matrix_client;` to `rust/hermes_backend/src/lib.rs`, build a `ReqwestHttp`
// on a dedicated multi-thread runtime, inject a profile-bound token closure, construct a
// `LiveMatrixClient`, and hand it to `MatrixAdapter::with_transport`. Until then this
// module is inert: no branch constructs it and no socket is opened.

#![deny(warnings)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use serde_json::Value;

use crate::live_matrix_adapter::{MatrixError, MatrixTransport, OutboundMedia};

const API_ROOT: &str = "/_matrix/client/v3";
const DEFAULT_MAX_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_SYNC_TIMEOUT_MS: u64 = 30_000;

// --------------------------------------------------------------------------- //
// Seam wire types. No secret is ever placed in either struct.
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MatrixRequest {
    pub method: HttpMethod,
    pub url: String,
    pub query: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub content_type: Option<String>,
}

// Debug never prints the body: an accidental `unwrap_err` or trace must not surface
// message content. The URL is kept because room identity is already a public address.
impl std::fmt::Debug for MatrixRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("query_len", &self.query.len())
            .field("body_len", &self.body.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

// The one impure edge. The token is passed as a borrow for the single call; the seam
// must not retain it. `MatrixError` is reused so the whole module has one closed
// error vocabulary.
pub trait MatrixHttp {
    fn send(&self, token: &str, request: MatrixRequest) -> Result<MatrixResponse, MatrixError>;
}

// --------------------------------------------------------------------------- //
// Injected config and token provider
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMatrixConfig {
    // Exact base URL, e.g. `https://matrix.example.test`. No trailing slash needed.
    pub homeserver_url: String,
    // 0 selects the 100 MiB default. Larger uploads refuse with `OversizedMedia`.
    pub max_upload_bytes: u64,
    // Hard cap on any single response body read by the seam.
    pub max_response_bytes: usize,
    // Total attempts, not retries. 0 is treated as 1 (no retry).
    pub max_attempts: u8,
    // Statuses that are safe to retry (e.g. 429, 500, 503).
    pub retry_statuses: Vec<u16>,
    // Whether a seam-level transport failure is retried as well.
    pub retry_on_transport_error: bool,
    // Upper bound on the injected sync timeout.
    pub max_sync_timeout_ms: u64,
    // Prefix for the deterministic per-client transaction id counter.
    pub txn_prefix: String,
}

impl Default for LiveMatrixConfig {
    fn default() -> Self {
        Self {
            homeserver_url: String::new(),
            max_upload_bytes: 0,
            max_response_bytes: 0,
            max_attempts: 1,
            retry_statuses: vec![429, 500, 502, 503, 504],
            retry_on_transport_error: false,
            max_sync_timeout_ms: 0,
            txn_prefix: String::new(),
        }
    }
}

// Called per request so a rotated token is observed and an unbound profile fails closed.
pub type TokenProvider = Rc<dyn Fn() -> Option<String>>;

// --------------------------------------------------------------------------- //
// Raw sync output
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JoinedRoomEvents {
    pub room_id: String,
    pub timeline_events: Vec<Value>,
    pub state_events: Vec<Value>,
    pub ephemeral_events: Vec<Value>,
    pub account_data: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncResult {
    // The server-supplied token the host must persist; empty is never returned.
    pub next_batch: String,
    pub joined_rooms: Vec<JoinedRoomEvents>,
}

// --------------------------------------------------------------------------- //
// Pure validators and parsers (no I/O, no ambient reads)
// --------------------------------------------------------------------------- //

fn valid_base(url: &str) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return false;
    }
    let rest = &url[url.find("://").map_or(url.len(), |i| i + 3)..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains('@')
        && !url.contains('?')
        && !url.contains('#')
        && authority
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace())
}

fn valid_room(room_id: &str) -> bool {
    room_id.len() > 1
        && room_id.starts_with('!')
        && room_id
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace() && !matches!(ch, '/' | '?' | '#'))
}

fn valid_event_type(event_type: &str) -> bool {
    !event_type.is_empty()
        && event_type
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace() && !matches!(ch, '/' | '?' | '#'))
}

fn pct(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{:02X}", *byte));
        }
    }
    out
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

fn is_retry_status(status: u16, retryable: &[u16]) -> bool {
    retryable.contains(&status)
}

fn events_from(room: &Value, section: &str) -> Vec<Value> {
    room.get(section)
        .and_then(|part| part.get("events"))
        .and_then(Value::as_array)
        .map(|events| {
            events
                .iter()
                .filter(|event| event.is_object())
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

// Parse one `/sync` response. A missing or empty `next_batch` is a refusal so the host
// never advances its cursor on a malformed or partial response.
pub fn parse_sync(value: &Value) -> Result<SyncResult, MatrixError> {
    let object = value.as_object().ok_or(MatrixError::TransportRefused)?;
    let next_batch = object
        .get("next_batch")
        .and_then(Value::as_str)
        .unwrap_or("");
    if next_batch.is_empty() || next_batch.chars().any(char::is_control) {
        return Err(MatrixError::TransportRefused);
    }
    let mut joined_rooms = Vec::new();
    if let Some(rooms) = object
        .get("rooms")
        .and_then(|rooms| rooms.get("join"))
        .and_then(Value::as_object)
    {
        for (room_id, room) in rooms {
            joined_rooms.push(JoinedRoomEvents {
                room_id: room_id.clone(),
                timeline_events: events_from(room, "timeline"),
                state_events: events_from(room, "state"),
                ephemeral_events: events_from(room, "ephemeral"),
                account_data: events_from(room, "account_data"),
            });
        }
    }
    Ok(SyncResult {
        next_batch: next_batch.to_string(),
        joined_rooms,
    })
}

fn validate_config(config: &LiveMatrixConfig) -> Result<(), MatrixError> {
    if !valid_base(&config.homeserver_url)
        || config.max_upload_bytes == 0
        || config.max_response_bytes == 0
        || config.max_sync_timeout_ms == 0
    {
        return Err(MatrixError::TransportRefused);
    }
    Ok(())
}

// --------------------------------------------------------------------------- //
// The live client
// --------------------------------------------------------------------------- //

pub struct LiveMatrixClient<H: MatrixHttp> {
    config: LiveMatrixConfig,
    token_provider: TokenProvider,
    http: H,
    txn: Cell<u64>,
}

impl<H: MatrixHttp> std::fmt::Debug for LiveMatrixClient<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveMatrixClient")
            .field("max_attempts", &self.config.max_attempts)
            .field("max_upload_bytes", &self.config.max_upload_bytes)
            .field("txn", &self.txn.get())
            .finish_non_exhaustive()
    }
}

impl<H: MatrixHttp> LiveMatrixClient<H> {
    pub fn new(
        config: LiveMatrixConfig,
        token_provider: TokenProvider,
        http: H,
    ) -> Result<Self, MatrixError> {
        let mut config = config;
        if config.max_upload_bytes == 0 {
            config.max_upload_bytes = DEFAULT_MAX_UPLOAD_BYTES;
        }
        if config.max_response_bytes == 0 {
            config.max_response_bytes = DEFAULT_MAX_RESPONSE_BYTES;
        }
        if config.max_sync_timeout_ms == 0 {
            config.max_sync_timeout_ms = DEFAULT_MAX_SYNC_TIMEOUT_MS;
        }
        if config.txn_prefix.trim().is_empty() {
            config.txn_prefix = "hermes".to_string();
        }
        validate_config(&config)?;
        Ok(Self {
            config,
            token_provider,
            http,
            txn: Cell::new(0),
        })
    }

    pub fn config(&self) -> &LiveMatrixConfig {
        &self.config
    }

    // Per-request token read. No cached or ambient credential exists on this client.
    fn token(&self) -> Result<String, MatrixError> {
        let token = (self.token_provider)().ok_or(MatrixError::TransportRefused)?;
        if token.trim().is_empty() || token.chars().any(char::is_control) {
            return Err(MatrixError::TransportRefused);
        }
        Ok(token)
    }

    fn base(&self) -> &str {
        self.config.homeserver_url.trim_end_matches('/')
    }

    // Deterministic, counter-based transaction id: no clock, no randomness, no reuse
    // within one client instance.
    fn next_txn(&self) -> String {
        let n = self.txn.get();
        self.txn.set(n.saturating_add(1));
        format!("{}{}", self.config.txn_prefix, n)
    }

    fn send_with_retry(
        &self,
        token: &str,
        request: MatrixRequest,
    ) -> Result<MatrixResponse, MatrixError> {
        let attempts = self.config.max_attempts.max(1) as usize;
        let mut last = MatrixError::TransportRefused;
        for _ in 0..attempts {
            match self.http.send(token, request.clone()) {
                Ok(response) => {
                    if is_retry_status(response.status, &self.config.retry_statuses) {
                        last = MatrixError::TransportRefused;
                        continue;
                    }
                    return Ok(response);
                }
                Err(error) => {
                    if self.config.retry_on_transport_error {
                        last = error;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        Err(last)
    }

    fn send_content(
        &self,
        room_id: &str,
        event_type: &str,
        content: &Value,
    ) -> Result<(), MatrixError> {
        if !valid_room(room_id) || !valid_event_type(event_type) {
            return Err(MatrixError::TransportRefused);
        }
        let token = self.token()?;
        let url = format!(
            "{}{}/rooms/{}/send/{}/{}",
            self.base(),
            API_ROOT,
            pct(room_id),
            pct(event_type),
            pct(&self.next_txn())
        );
        let body = serde_json::to_vec(content).map_err(|_| MatrixError::TransportRefused)?;
        let request = MatrixRequest {
            method: HttpMethod::Put,
            url,
            query: Vec::new(),
            body,
            content_type: Some("application/json".to_string()),
        };
        let response = self.send_with_retry(&token, request)?;
        if !is_success(response.status) {
            return Err(MatrixError::TransportRefused);
        }
        Ok(())
    }

    // One long-poll page. `since` is the host's persisted cursor; the returned
    // `next_batch` is the only source of the next cursor.
    pub fn sync(&self, since: &str, timeout_ms: u64) -> Result<SyncResult, MatrixError> {
        if timeout_ms > self.config.max_sync_timeout_ms || since.chars().any(char::is_control) {
            return Err(MatrixError::TransportRefused);
        }
        let token = self.token()?;
        let mut query = Vec::new();
        if !since.is_empty() {
            query.push(("since".to_string(), since.to_string()));
        }
        query.push(("timeout".to_string(), timeout_ms.to_string()));
        let request = MatrixRequest {
            method: HttpMethod::Get,
            url: format!("{}{}/sync", self.base(), API_ROOT),
            query,
            body: Vec::new(),
            content_type: None,
        };
        let response = self.send_with_retry(&token, request)?;
        if !is_success(response.status) {
            return Err(MatrixError::TransportRefused);
        }
        let value: Value =
            serde_json::from_slice(&response.body).map_err(|_| MatrixError::TransportRefused)?;
        parse_sync(&value)
    }
}

impl<H: MatrixHttp> MatrixTransport for LiveMatrixClient<H> {
    fn send_event(
        &self,
        room_id: &str,
        event_type: &str,
        content: &Value,
    ) -> Result<(), MatrixError> {
        self.send_content(room_id, event_type, content)
    }

    fn send_message(&self, room_id: &str, content: &Value) -> Result<(), MatrixError> {
        self.send_content(room_id, "m.room.message", content)
    }

    fn upload_media(&self, room_id: &str, media: &OutboundMedia) -> Result<(), MatrixError> {
        // The upload itself is server-wide, but the target room is still validated so a
        // malformed identity never reaches the seam.
        if !valid_room(room_id) || media.data.len() as u64 > self.config.max_upload_bytes {
            return Err(if media.data.len() as u64 > self.config.max_upload_bytes {
                MatrixError::OversizedMedia
            } else {
                MatrixError::TransportRefused
            });
        }
        let token = self.token()?;
        let mut query = Vec::new();
        if !media.filename.is_empty() {
            query.push(("filename".to_string(), media.filename.clone()));
        }
        let request = MatrixRequest {
            method: HttpMethod::Post,
            url: format!("{}{}/media/v3/upload", self.base(), API_ROOT),
            query,
            body: media.data.clone(),
            content_type: Some(media.mimetype.clone()),
        };
        let response = self.send_with_retry(&token, request)?;
        if !is_success(response.status) {
            return Err(MatrixError::TransportRefused);
        }
        // Validate the mxc reference but never surface or return it.
        let value: Value =
            serde_json::from_slice(&response.body).map_err(|_| MatrixError::TransportRefused)?;
        let uri = value
            .get("content_uri")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !uri.starts_with("mxc://") {
            return Err(MatrixError::TransportRefused);
        }
        Ok(())
    }

    fn join_room(&self, room_id: &str) -> Result<(), MatrixError> {
        if !valid_room(room_id) {
            return Err(MatrixError::TransportRefused);
        }
        let token = self.token()?;
        let request = MatrixRequest {
            method: HttpMethod::Post,
            url: format!("{}{}/join/{}", self.base(), API_ROOT, pct(room_id)),
            query: Vec::new(),
            body: b"{}".to_vec(),
            content_type: Some("application/json".to_string()),
        };
        let response = self.send_with_retry(&token, request)?;
        if !is_success(response.status) {
            return Err(MatrixError::TransportRefused);
        }
        Ok(())
    }
}

// --------------------------------------------------------------------------- //
// Real reqwest-backed seam. No socket is opened until `send` is actually called.
// --------------------------------------------------------------------------- //

pub struct ReqwestHttp {
    client: reqwest::Client,
    handle: tokio::runtime::Handle,
    max_response_bytes: usize,
}

impl std::fmt::Debug for ReqwestHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReqwestHttp")
            .field("max_response_bytes", &self.max_response_bytes)
            .finish_non_exhaustive()
    }
}

impl ReqwestHttp {
    pub fn new(
        handle: tokio::runtime::Handle,
        timeout: Duration,
        max_response_bytes: usize,
    ) -> Result<Self, MatrixError> {
        if max_response_bytes == 0
            || handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread
        {
            return Err(MatrixError::TransportRefused);
        }
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| MatrixError::TransportRefused)?;
        Ok(Self {
            client,
            handle,
            max_response_bytes,
        })
    }
}

async fn read_bounded(mut response: reqwest::Response, cap: usize) -> Result<Vec<u8>, MatrixError> {
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len().saturating_add(chunk.len()) > cap {
                    return Err(MatrixError::TransportRefused);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => return Err(MatrixError::TransportRefused),
        }
    }
    Ok(bytes)
}

impl MatrixHttp for ReqwestHttp {
    fn send(&self, token: &str, request: MatrixRequest) -> Result<MatrixResponse, MatrixError> {
        let method = match request.method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
            HttpMethod::Put => reqwest::Method::PUT,
        };
        let mut builder = self
            .client
            .request(method, request.url.as_str())
            .header("Authorization", format!("Bearer {token}"));
        if let Some(content_type) = request.content_type.as_deref() {
            builder = builder.header("Content-Type", content_type);
        }
        if !request.query.is_empty() {
            builder = builder.query(&request.query);
        }
        if !request.body.is_empty() {
            builder = builder.body(request.body);
        }
        let call = async move {
            let response = builder
                .send()
                .await
                .map_err(|_| MatrixError::TransportRefused)?;
            let status = response.status().as_u16();
            let body = read_bounded(response, self.max_response_bytes).await?;
            Ok(MatrixResponse { status, body })
        };
        // Bridge only from a multi-thread runtime worker. Outside any runtime the
        // injected handle is safe to block on directly; a current-thread runtime is
        // refused rather than panicking.
        match tokio::runtime::Handle::try_current() {
            Ok(current)
                if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
            {
                tokio::task::block_in_place(|| self.handle.block_on(call))
            }
            Err(_) => self.handle.block_on(call),
            Ok(_) => Err(MatrixError::TransportRefused),
        }
    }
}

pub type LiveReqwestMatrixClient = LiveMatrixClient<ReqwestHttp>;

// --------------------------------------------------------------------------- //
// Tests: a fully synchronous fake seam. No network, no clock, no ambient state.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    const ROOM: &str = "!room:example.test";
    const ENCODED_ROOM: &str = "%21room%3Aexample.test";
    const TOKEN: &str = "tok-secret-xyz";

    #[derive(Debug, Clone)]
    enum Reply {
        Status(u16, Value),
        Fail,
    }

    #[derive(Debug, Clone)]
    struct Recorded {
        token: String,
        request: MatrixRequest,
    }

    struct FakeHttp {
        calls: RefCell<Vec<Recorded>>,
        script: RefCell<Vec<Reply>>,
        fallback: Reply,
    }

    impl FakeHttp {
        fn new(fallback: Reply) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                script: RefCell::new(Vec::new()),
                fallback,
            }
        }

        fn ok(value: Value) -> Self {
            Self::new(Reply::Status(200, value))
        }

        fn with_script(script: Vec<Reply>, fallback: Reply) -> Self {
            let fake = Self::new(fallback);
            *fake.script.borrow_mut() = script;
            fake
        }

        fn calls(&self) -> Vec<Recorded> {
            self.calls.borrow().clone()
        }
    }

    impl MatrixHttp for FakeHttp {
        fn send(&self, token: &str, request: MatrixRequest) -> Result<MatrixResponse, MatrixError> {
            self.calls.borrow_mut().push(Recorded {
                token: token.to_string(),
                request,
            });
            let mut script = self.script.borrow_mut();
            let reply = if script.is_empty() {
                self.fallback.clone()
            } else {
                script.remove(0)
            };
            match reply {
                Reply::Status(status, value) => Ok(MatrixResponse {
                    status,
                    body: serde_json::to_vec(&value).unwrap_or_default(),
                }),
                Reply::Fail => Err(MatrixError::TransportRefused),
            }
        }
    }

    impl MatrixHttp for Rc<FakeHttp> {
        fn send(&self, token: &str, request: MatrixRequest) -> Result<MatrixResponse, MatrixError> {
            FakeHttp::send(self, token, request)
        }
    }

    fn config() -> LiveMatrixConfig {
        LiveMatrixConfig {
            homeserver_url: "https://matrix.example.test".to_string(),
            max_upload_bytes: 64,
            max_response_bytes: 1 << 20,
            max_attempts: 1,
            retry_statuses: vec![429, 500, 502, 503, 504],
            retry_on_transport_error: false,
            max_sync_timeout_ms: 30_000,
            txn_prefix: "t".to_string(),
        }
    }

    // Returns a provider plus a counter so tests can prove it is called per request.
    fn provider(values: Vec<Option<String>>) -> (TokenProvider, Rc<RefCell<usize>>) {
        let index = Rc::new(RefCell::new(0usize));
        let seen = index.clone();
        let values = Rc::new(values);
        let provider: TokenProvider = Rc::new(move || {
            let mut i = seen.borrow_mut();
            let value = values.get(*i).cloned().flatten();
            *i += 1;
            value
        });
        (provider, index)
    }

    fn client(
        fake: Rc<FakeHttp>,
        tokens: Vec<Option<String>>,
        config: LiveMatrixConfig,
    ) -> (LiveMatrixClient<Rc<FakeHttp>>, Rc<RefCell<usize>>) {
        let (tokens, index) = provider(tokens);
        let client = LiveMatrixClient::new(config, tokens, fake).expect("valid config");
        (client, index)
    }

    fn query<'a>(request: &'a MatrixRequest, key: &str) -> Option<&'a str> {
        request
            .query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn send_message_uses_message_endpoint_and_keeps_body_shape() {
        let fake = Rc::new(FakeHttp::ok(json!({"event_id": "$e"})));
        let (client, _) = client(fake.clone(), vec![Some(TOKEN.to_string())], config());
        let content = json!({"msgtype": "m.text", "body": "hello"});
        client.send_message(ROOM, &content).expect("send");
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request.method, HttpMethod::Put);
        assert!(
            calls[0]
                .request
                .url
                .contains(&format!("/rooms/{ENCODED_ROOM}/send/m.room.message/t0"))
        );
        assert_eq!(calls[0].token, TOKEN);
        let body: Value = serde_json::from_slice(&calls[0].request.body).expect("json body");
        assert_eq!(body, content);
        assert_eq!(
            calls[0].request.content_type.as_deref(),
            Some("application/json")
        );
    }

    #[test]
    fn send_event_uses_the_injected_event_type_path() {
        let fake = Rc::new(FakeHttp::ok(json!({"event_id": "$e"})));
        let (client, _) = client(fake.clone(), vec![Some(TOKEN.to_string())], config());
        let content = json!({"key": "ok"});
        client
            .send_event(ROOM, "m.reaction", &content)
            .expect("send event");
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0]
                .request
                .url
                .contains(&format!("/rooms/{ENCODED_ROOM}/send/m.reaction/t0"))
        );
        let body: Value = serde_json::from_slice(&calls[0].request.body).expect("json body");
        assert_eq!(body, content);
    }

    #[test]
    fn media_upload_enforces_cap_and_shapes_request() {
        let fake = Rc::new(FakeHttp::ok(
            json!({"content_uri": "mxc://example.test/abc"}),
        ));
        let (client, _) = client(fake.clone(), vec![Some(TOKEN.to_string())], config());
        let media = OutboundMedia {
            filename: "pic.png".to_string(),
            mimetype: "image/png".to_string(),
            data: vec![7u8; 64],
            ..OutboundMedia::default()
        };
        client.upload_media(ROOM, &media).expect("upload");
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request.method, HttpMethod::Post);
        assert!(calls[0].request.url.ends_with("/media/v3/upload"));
        assert_eq!(query(&calls[0].request, "filename"), Some("pic.png"));
        assert_eq!(calls[0].request.content_type.as_deref(), Some("image/png"));
        assert_eq!(calls[0].request.body.len(), 64);

        let big = OutboundMedia {
            data: vec![7u8; 65],
            ..media
        };
        assert_eq!(
            client.upload_media(ROOM, &big),
            Err(MatrixError::OversizedMedia)
        );
        assert_eq!(fake.calls().len(), 1);
    }

    #[test]
    fn join_room_posts_to_the_encoded_room() {
        let fake = Rc::new(FakeHttp::ok(json!({"room_id": ROOM})));
        let (client, _) = client(fake.clone(), vec![Some(TOKEN.to_string())], config());
        client.join_room(ROOM).expect("join");
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request.method, HttpMethod::Post);
        assert!(
            calls[0]
                .request
                .url
                .ends_with(&format!("/join/{ENCODED_ROOM}"))
        );
        assert_eq!(calls[0].request.body, b"{}".to_vec());
    }

    #[test]
    fn sync_pagination_advances_the_since_token() {
        let page1 = json!({
            "next_batch": "s1",
            "rooms": {"join": {ROOM: {"timeline": {"events": [
                {"type": "m.room.message", "event_id": "$1"}
            ]}}}}
        });
        let page2 = json!({
            "next_batch": "s2",
            "rooms": {"join": {ROOM: {"timeline": {"events": [
                {"type": "m.room.message", "event_id": "$2"}
            ]}}}}
        });
        let fake = Rc::new(FakeHttp::with_script(
            vec![Reply::Status(200, page1), Reply::Status(200, page2)],
            Reply::Fail,
        ));
        let (client, _) = client(
            fake.clone(),
            vec![Some(TOKEN.to_string()), Some(TOKEN.to_string())],
            config(),
        );
        let first = client.sync("", 0).expect("page 1");
        assert_eq!(first.next_batch, "s1");
        assert_eq!(first.joined_rooms.len(), 1);
        assert_eq!(first.joined_rooms[0].room_id, ROOM);
        assert_eq!(first.joined_rooms[0].timeline_events.len(), 1);
        let second = client.sync(&first.next_batch, 0).expect("page 2");
        assert_eq!(second.next_batch, "s2");
        assert_eq!(
            second.joined_rooms[0].timeline_events[0]["event_id"].as_str(),
            Some("$2")
        );
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert!(query(&calls[0].request, "since").is_none());
        assert_eq!(query(&calls[0].request, "timeout"), Some("0"));
        assert_eq!(query(&calls[1].request, "since"), Some("s1"));
    }

    #[test]
    fn token_never_leaks_and_unbound_scope_refuses_before_the_seam() {
        let fake = Rc::new(FakeHttp::new(Reply::Fail));
        let (client, index) = client(fake.clone(), vec![Some(TOKEN.to_string()), None], config());
        let err = client
            .send_message(ROOM, &json!({"msgtype": "m.text", "body": "hello"}))
            .expect_err("transport fails");
        assert!(!err.to_string().contains(TOKEN));
        assert!(!err.to_string().contains(ROOM));
        assert!(!err.to_string().contains("hello"));
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].token, TOKEN);
        assert!(!calls[0].request.url.contains(TOKEN));
        assert!(!String::from_utf8_lossy(&calls[0].request.body).contains(TOKEN));

        // The second provider value is None: refuse closed, do not touch the seam.
        let err = client.sync("s0", 0).expect_err("unbound token");
        assert_eq!(err, MatrixError::TransportRefused);
        assert!(!err.to_string().contains(TOKEN));
        assert_eq!(fake.calls().len(), 1);
        assert_eq!(*index.borrow(), 2);
    }

    #[test]
    fn retry_is_bounded_by_the_injected_attempt_count() {
        let mut cfg = config();
        cfg.max_attempts = 3;
        cfg.retry_statuses = vec![503];
        let fake = Rc::new(FakeHttp::new(Reply::Status(503, json!({}))));
        let (client, _) = client(fake.clone(), vec![Some(TOKEN.to_string())], cfg);
        assert_eq!(client.join_room(ROOM), Err(MatrixError::TransportRefused));
        assert_eq!(fake.calls().len(), 3);
    }

    #[test]
    fn malformed_sync_cursor_is_refused_without_advancing() {
        let fake = Rc::new(FakeHttp::ok(json!({"rooms": {"join": {}}})));
        let (client, _) = client(fake.clone(), vec![Some(TOKEN.to_string())], config());
        assert_eq!(client.sync("s0", 0), Err(MatrixError::TransportRefused));
    }
}
