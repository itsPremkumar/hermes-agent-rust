// Live Discord gateway (WebSocket) + REST transport behind `DiscordTransport`.
//
// This is the impure edge the `live_discord_adapter.rs` shell deliberately leaves
// to its host. The adapter owns every admission decision; this module owns only
// wire mechanics. It is additive: no branch constructs it until the parent wires
// it, and no real network call is made by any unit test here.
//
// Invariants carried over from `gateway/AGENTS.md` (token locks / profile scope):
// - The bot token is NEVER stored in a field, never formatted into an error,
//   a Debug output or a log line. It is pulled from an injected closure at the
//   exact moment it is needed (IDENTIFY / RESUME / Authorization header) and the
//   owned String is dropped as soon as the write returns. Every error variant is
//   a static sentence with no dynamic payload, so a hostile peer cannot smuggle
//   a token into a refusal.
// - The host binds the owning profile scope and acquires the credential's
//   scoped lock before constructing this client; this module reads no env var,
//   profile home, clock, config file or secret store of its own. "Now" comes
//   from an injected clock closure; session id / sequence / reconnect policy are
//   injected values, never process-global reads.
// - Fail closed: no token -> NoToken/NotConfigured; non-`ws://` URL (including
//   `wss://`, which needs a TLS dep this crate does not have) -> typed refusal;
//   malformed/oversized frames -> typed refusal; server 401/403 -> static
//   Declined; reconnect attempts are bounded by injected facts.
//
// HOST WIRING (done by the parent, not here):
// * add `pub mod live_discord_client;` to `src/lib.rs`;
// * construct with `LiveDiscordClient::new(...)` inside the owning profile's
//   bound activity scope, after `acquire_scoped_lock()` for the bot credential;
// * pass `Rc<client>` to `DiscordAdapter::with_transport(...)` as the
//   `DiscordTransport`, and drive `client.run_gateway().await` on the host's
//   runtime (never `Handle::block_on` from inside a runtime worker);
// * the injected `HttpFn` is where reqwest lives. The host captures the token
//   source in that closure and bridges reqwest's async call off the runtime
//   onto a dedicated thread if the trait's synchronous seam requires it.
//
// E2E seam: this build cannot run cargo, so the parent compiles and wires.
// Until then the module is inert: no frame, no socket and no HTTP request is
// produced by any code path outside an explicit host call.

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::cell::RefCell;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::gateway_transport::{MAX_FRAME_BYTES, base64_encode, sec_websocket_accept};
use crate::live_discord_adapter::{DiscordError, DiscordTransport};

// Discord gateway opcode numbers (discord.com/developers/docs/topics/opcodes).
pub const OP_DISPATCH: u8 = 0;
pub const OP_HEARTBEAT: u8 = 1;
pub const OP_IDENTIFY: u8 = 2;
pub const OP_RESUME: u8 = 6;
pub const OP_RECONNECT: u8 = 7;
pub const OP_INVALID_SESSION: u8 = 9;
pub const OP_HELLO: u8 = 10;
pub const OP_HEARTBEAT_ACK: u8 = 11;

// WebSocket data opcodes used on the wire.
pub const WS_TEXT: u8 = 0x1;
pub const WS_CLOSE: u8 = 0x8;
pub const WS_PING: u8 = 0x9;
pub const WS_PONG: u8 = 0xA;

// Fail-closed bounds. An injected HELLO interval outside this range is refused
// rather than silently clamped, so a hostile gateway cannot steer the loop.
pub const MIN_HEARTBEAT_INTERVAL_MS: u64 = 1_000;
pub const MAX_HEARTBEAT_INTERVAL_MS: u64 = 120_000;
pub const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
pub const MAX_GATEWAY_PAYLOAD_BYTES: usize = 256 * 1024;

// --------------------------------------------------------------------------- //
// Closed error vocabulary: static sentences, no token / peer text / URL
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayError {
    NoToken,
    BadConfig,
    TlsUnavailable,
    BadHandshake,
    Socket,
    Closed,
    MalformedFrame,
    MalformedHello,
    FrameTooLarge,
    UnsupportedOpcode,
    HeartbeatTimeout,
    Reconnect,
    ReconnectExhausted,
}

impl GatewayError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoToken => "no_token",
            Self::BadConfig => "bad_config",
            Self::TlsUnavailable => "tls_unavailable",
            Self::BadHandshake => "bad_handshake",
            Self::Socket => "socket",
            Self::Closed => "closed",
            Self::MalformedFrame => "malformed_frame",
            Self::MalformedHello => "malformed_hello",
            Self::FrameTooLarge => "frame_too_large",
            Self::UnsupportedOpcode => "unsupported_opcode",
            Self::HeartbeatTimeout => "heartbeat_timeout",
            Self::Reconnect => "reconnect",
            Self::ReconnectExhausted => "reconnect_exhausted",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoToken => "refused: Discord bot token is unavailable",
            Self::BadConfig => "refused: Discord gateway configuration is invalid",
            Self::TlsUnavailable => "refused: secure gateway transport is unavailable",
            Self::BadHandshake => "refused: gateway upgrade handshake failed",
            Self::Socket => "refused: gateway socket failure",
            Self::Closed => "refused: gateway closed the connection",
            Self::MalformedFrame => "refused: gateway frame is malformed",
            Self::MalformedHello => "refused: gateway HELLO is malformed",
            Self::FrameTooLarge => "refused: gateway frame exceeds the configured cap",
            Self::UnsupportedOpcode => "refused: gateway opcode is unsupported",
            Self::HeartbeatTimeout => "refused: gateway heartbeat was not acknowledged",
            Self::Reconnect => "refused: gateway requested a reconnect",
            Self::ReconnectExhausted => "refused: gateway reconnect budget is exhausted",
        }
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for GatewayError {}

// --------------------------------------------------------------------------- //
// Injected seams and config. No default supplies a token or a network path.
// --------------------------------------------------------------------------- //

// Returned token is owned by the caller of the closure and dropped by this
// module as soon as the IDENTIFY / RESUME / HTTP write completes.
pub type TokenFn = Box<dyn Fn() -> Option<String>>;
// The host captures its own secret source here. The first argument is a token
// slice borrowed for the duration of the call; it never enters an error.
pub type HttpFn = Box<dyn Fn(&str, HttpRequest) -> Result<HttpResponse, DiscordError>>;
// Monotonic milliseconds in the owning profile's activity scope.
pub type ClockFn = Box<dyn Fn() -> i64>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectFacts {
    pub max_attempts: u32,
    pub base_delay_ms: i64,
    pub max_delay_ms: i64,
}

impl ReconnectFacts {
    pub fn bounded() -> Self {
        Self {
            max_attempts: 5,
            base_delay_ms: 1_000,
            max_delay_ms: 30_000,
        }
    }
}

impl Default for ReconnectFacts {
    fn default() -> Self {
        Self::bounded()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDiscordConfig {
    // Plain `ws://` only. `wss://` is refused (no TLS crate is available).
    pub ws_url: String,
    pub rest_base: String,
    pub intents: u64,
    // Injected 16-byte nonce for the upgrade Sec-WebSocket-Key and frame mask.
    // Must be non-zero; the host supplies random bytes from a trusted source.
    pub handshake_key: [u8; 16],
    pub reconnect: ReconnectFacts,
}

impl LiveDiscordConfig {
    pub fn new(ws_url: impl Into<String>, rest_base: impl Into<String>) -> Self {
        Self {
            ws_url: ws_url.into(),
            rest_base: rest_base.into(),
            intents: 0,
            handshake_key: [0u8; 16],
            reconnect: ReconnectFacts::bounded(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Parsed URL target and wire frames
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsTarget {
    pub host: String,
    pub port: u16,
    pub path: String,
}

// Parse an injected `ws://host[:port][/path[?query]]`. Rejects TLS schemes,
// CRLF injection, bracketed hosts and non-numeric ports without any DNS or IO.
pub fn parse_ws_url(url: &str) -> Result<WsTarget, GatewayError> {
    if url.starts_with("wss://") || url.starts_with("WSS://") {
        return Err(GatewayError::TlsUnavailable);
    }
    let rest = url
        .strip_prefix("ws://")
        .or_else(|| url.strip_prefix("WS://"))
        .ok_or(GatewayError::BadConfig)?;
    if rest.chars().any(|c| c == '\r' || c == '\n') {
        return Err(GatewayError::BadConfig);
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('[') || authority.contains(']') {
        return Err(GatewayError::BadConfig);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, raw_port)) if !host.is_empty() && !raw_port.is_empty() => {
            let port = raw_port
                .parse::<u16>()
                .map_err(|_| GatewayError::BadConfig)?;
            (host.to_string(), port)
        }
        _ => (authority.to_string(), 80u16),
    };
    if host
        .chars()
        .any(|c| c.is_whitespace() || c == '?' || c == '#')
    {
        return Err(GatewayError::BadConfig);
    }
    Ok(WsTarget {
        host,
        port,
        path: path.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireFrame {
    Text(Value),
    Ping(Vec<u8>),
    Pong,
    Close,
}

// --------------------------------------------------------------------------- //
// Gateway payload classification (pure)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayFrame {
    Hello {
        heartbeat_interval_ms: u64,
    },
    Dispatch {
        seq: Option<i64>,
        event: String,
        session_id: Option<String>,
    },
    HeartbeatRequest,
    HeartbeatAck,
    Reconnect,
    InvalidSession {
        resumable: bool,
    },
}

// Classify one Discord gateway payload. Only the six opcodes this client owns
// are admitted; every other opcode is a typed refusal, never a guess.
pub fn parse_frame(value: &Value) -> Result<GatewayFrame, GatewayError> {
    let raw_op = value
        .get("op")
        .and_then(Value::as_u64)
        .ok_or(GatewayError::MalformedFrame)?;
    let op = u8::try_from(raw_op).map_err(|_| GatewayError::UnsupportedOpcode)?;
    match op {
        OP_DISPATCH => {
            let event = value
                .get("t")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let seq = value.get("s").and_then(Value::as_i64);
            let session_id = value
                .get("d")
                .and_then(|data| data.get("session_id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            Ok(GatewayFrame::Dispatch {
                seq,
                event,
                session_id,
            })
        }
        OP_HEARTBEAT => Ok(GatewayFrame::HeartbeatRequest),
        OP_RECONNECT => Ok(GatewayFrame::Reconnect),
        OP_INVALID_SESSION => Ok(GatewayFrame::InvalidSession {
            resumable: value.get("d").and_then(Value::as_bool).unwrap_or(false),
        }),
        OP_HELLO => {
            let interval = value
                .get("d")
                .and_then(|data| data.get("heartbeat_interval"))
                .and_then(Value::as_u64)
                .ok_or(GatewayError::MalformedHello)?;
            if !(MIN_HEARTBEAT_INTERVAL_MS..=MAX_HEARTBEAT_INTERVAL_MS).contains(&interval) {
                return Err(GatewayError::MalformedHello);
            }
            Ok(GatewayFrame::Hello {
                heartbeat_interval_ms: interval,
            })
        }
        OP_HEARTBEAT_ACK => Ok(GatewayFrame::HeartbeatAck),
        _ => Err(GatewayError::UnsupportedOpcode),
    }
}

// --------------------------------------------------------------------------- //
// Session state machine
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayAction {
    None,
    Identify,
    Resume { session_id: String, seq: i64 },
    Heartbeat,
    Reconnect { resumable: bool },
    Event { name: String, seq: Option<i64> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySession {
    pub session_id: Option<String>,
    pub seq: Option<i64>,
    heartbeat_interval_ms: u64,
    heartbeat_sent_at_ms: i64,
    awaiting_ack: bool,
}

impl GatewaySession {
    pub fn new(session_id: Option<String>, seq: Option<i64>) -> Self {
        Self {
            session_id,
            seq,
            heartbeat_interval_ms: 0,
            heartbeat_sent_at_ms: 0,
            awaiting_ack: false,
        }
    }
}

// Advance the session by one classified frame. `now_ms` is injected by the
// host clock; no clock is read here.
pub fn apply_frame(
    session: &mut GatewaySession,
    frame: GatewayFrame,
    now_ms: i64,
) -> GatewayAction {
    match frame {
        GatewayFrame::Hello {
            heartbeat_interval_ms,
        } => {
            session.heartbeat_interval_ms = heartbeat_interval_ms;
            session.heartbeat_sent_at_ms = now_ms;
            session.awaiting_ack = false;
            match (session.session_id.clone(), session.seq) {
                (Some(session_id), Some(seq)) if !session_id.is_empty() => {
                    GatewayAction::Resume { session_id, seq }
                }
                _ => GatewayAction::Identify,
            }
        }
        GatewayFrame::Dispatch {
            seq,
            event,
            session_id,
        } => {
            if let Some(seq) = seq {
                session.seq = Some(seq);
            }
            if event == "READY" {
                if let Some(session_id) = session_id {
                    session.session_id = Some(session_id);
                }
            } else if event == "RESUMED" {
                session.awaiting_ack = false;
            }
            GatewayAction::Event {
                name: event,
                seq: session.seq,
            }
        }
        GatewayFrame::HeartbeatRequest => GatewayAction::Heartbeat,
        GatewayFrame::HeartbeatAck => {
            session.awaiting_ack = false;
            GatewayAction::None
        }
        GatewayFrame::Reconnect => GatewayAction::Reconnect {
            resumable: session.session_id.is_some() && session.seq.is_some(),
        },
        GatewayFrame::InvalidSession { resumable } => {
            if !resumable {
                session.session_id = None;
                session.seq = None;
            }
            GatewayAction::Reconnect {
                resumable: resumable && session.session_id.is_some() && session.seq.is_some(),
            }
        }
    }
}

pub fn mark_heartbeat_sent(session: &mut GatewaySession, now_ms: i64) {
    session.heartbeat_sent_at_ms = now_ms;
    session.awaiting_ack = true;
}

pub fn heartbeat_due(session: &GatewaySession, now_ms: i64) -> bool {
    if session.heartbeat_interval_ms == 0 || session.awaiting_ack {
        return false;
    }
    now_ms.saturating_sub(session.heartbeat_sent_at_ms)
        >= i64::try_from(session.heartbeat_interval_ms).unwrap_or(i64::MAX)
}

pub fn heartbeat_timed_out(session: &GatewaySession, now_ms: i64) -> bool {
    if !session.awaiting_ack || session.heartbeat_interval_ms == 0 {
        return false;
    }
    now_ms.saturating_sub(session.heartbeat_sent_at_ms)
        >= i64::try_from(session.heartbeat_interval_ms).unwrap_or(i64::MAX)
}

// Exponential, jitter-free backoff from injected facts, hard-capped and bounded
// by `max_attempts`. `None` means "give up", never "retry forever".
pub fn reconnect_delay_ms(facts: &ReconnectFacts, attempt: u32) -> Option<i64> {
    if attempt >= facts.max_attempts {
        return None;
    }
    let base = facts.base_delay_ms.max(1);
    let cap = facts.max_delay_ms.max(1);
    let shift = attempt.min(20);
    Some(base.saturating_mul(1i64 << shift).min(cap))
}

// --------------------------------------------------------------------------- //
// Outbound payload builders. The token appears only in the returned `Value`,
// which the caller serializes immediately; no error path formats these Values.
// --------------------------------------------------------------------------- //

pub fn identify_payload(token: &str, intents: u64) -> Value {
    json!({
        "op": OP_IDENTIFY,
        "d": {
            "token": token,
            "intents": intents,
            "properties": {
                "$os": "hermes",
                "$browser": "hermes_backend",
                "$device": "hermes_backend"
            }
        }
    })
}

pub fn resume_payload(token: &str, session_id: &str, seq: i64) -> Value {
    json!({
        "op": OP_RESUME,
        "d": {
            "token": token,
            "session_id": session_id,
            "seq": seq
        }
    })
}

pub fn heartbeat_payload(seq: Option<i64>) -> Value {
    json!({ "op": OP_HEARTBEAT, "d": seq })
}

// --------------------------------------------------------------------------- //
// RFC 6455 client-side framing (masked client -> server, unmasked server ->
// client). Length decoding mirrors `gateway_transport::parse_client_frame` but
// without the client-mask requirement, which does not apply to server frames.
// --------------------------------------------------------------------------- //

pub fn encode_client_frame(
    opcode: u8,
    payload: &[u8],
    mask: [u8; 4],
) -> Result<Vec<u8>, GatewayError> {
    let len = payload.len() as u64;
    if len > MAX_FRAME_BYTES {
        return Err(GatewayError::FrameTooLarge);
    }
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0f));
    match payload.len() {
        0..=125 => out.push(0x80 | payload.len() as u8),
        126..=65535 => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            out.push(0x80 | 127);
            out.extend_from_slice(&len.to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    for (index, byte) in payload.iter().enumerate() {
        out.push(*byte ^ mask[index % 4]);
    }
    Ok(out)
}

async fn fill<R: AsyncRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    needed: usize,
) -> Result<(), GatewayError> {
    let mut chunk = [0u8; 4096];
    while buffer.len() < needed {
        let read = reader
            .read(&mut chunk)
            .await
            .map_err(|_| GatewayError::Socket)?;
        if read == 0 {
            return Err(GatewayError::Socket);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Ok(())
}

pub async fn read_wire_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> Result<WireFrame, GatewayError> {
    fill(reader, buffer, 2).await?;
    let first = buffer[0];
    let second = buffer[1];
    if first & 0x80 == 0 {
        return Err(GatewayError::MalformedFrame);
    }
    if second & 0x80 != 0 {
        return Err(GatewayError::MalformedFrame);
    }
    let opcode = first & 0x0f;
    let mut len = (second & 0x7f) as u64;
    let mut header = 2usize;
    if len == 126 {
        fill(reader, buffer, 4).await?;
        len = u16::from_be_bytes([buffer[2], buffer[3]]) as u64;
        header = 4;
    } else if len == 127 {
        fill(reader, buffer, 10).await?;
        len = u64::from_be_bytes([
            buffer[2], buffer[3], buffer[4], buffer[5], buffer[6], buffer[7], buffer[8], buffer[9],
        ]);
        header = 10;
    }
    if len > MAX_FRAME_BYTES {
        return Err(GatewayError::FrameTooLarge);
    }
    let total = header.saturating_add(len as usize);
    fill(reader, buffer, total).await?;
    let frame: Vec<u8> = buffer.drain(..total).collect();
    let body = &frame[header..];
    if body.len() > MAX_GATEWAY_PAYLOAD_BYTES {
        return Err(GatewayError::FrameTooLarge);
    }
    match opcode {
        WS_TEXT => Ok(WireFrame::Text(
            serde_json::from_slice(body).map_err(|_| GatewayError::MalformedFrame)?,
        )),
        WS_PING => Ok(WireFrame::Ping(body.to_vec())),
        WS_PONG => Ok(WireFrame::Pong),
        WS_CLOSE => Ok(WireFrame::Close),
        _ => Err(GatewayError::UnsupportedOpcode),
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
    mask: [u8; 4],
) -> Result<(), GatewayError> {
    let bytes = encode_client_frame(opcode, payload, mask)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|_| GatewayError::Socket)?;
    writer.flush().await.map_err(|_| GatewayError::Socket)
}

pub async fn write_json_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &Value,
    mask: [u8; 4],
) -> Result<(), GatewayError> {
    let text = serde_json::to_string(value).map_err(|_| GatewayError::MalformedFrame)?;
    write_frame(writer, WS_TEXT, text.as_bytes(), mask).await
}

// --------------------------------------------------------------------------- //
// Upgrade handshake helpers (pure bytes; socket IO is in `gateway_once`)
// --------------------------------------------------------------------------- //

pub fn upgrade_request(host: &str, path: &str, key: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )
}

async fn read_response_head<S: AsyncRead + Unpin>(stream: &mut S) -> Result<String, GatewayError> {
    let mut bytes = Vec::new();
    let mut one = [0u8; 1];
    loop {
        if bytes.len() > MAX_HANDSHAKE_BYTES {
            return Err(GatewayError::BadHandshake);
        }
        let read = stream
            .read(&mut one)
            .await
            .map_err(|_| GatewayError::Socket)?;
        if read == 0 {
            return Err(GatewayError::BadHandshake);
        }
        bytes.push(one[0]);
        if bytes.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8(bytes).map_err(|_| GatewayError::BadHandshake)
}

pub fn validate_upgrade(head: &str, expected_key: &str) -> Result<(), GatewayError> {
    let mut lines = head.split("\r\n");
    let status = lines.next().ok_or(GatewayError::BadHandshake)?;
    if !status.starts_with("HTTP/1.1 101") {
        return Err(GatewayError::BadHandshake);
    }
    let mut accepted = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
                accepted = Some(value.trim());
            }
        }
    }
    let expected = sec_websocket_accept(expected_key);
    if accepted != Some(expected.as_str()) {
        return Err(GatewayError::BadHandshake);
    }
    Ok(())
}

// --------------------------------------------------------------------------- //
// The client
// --------------------------------------------------------------------------- //

pub struct LiveDiscordClient {
    config: LiveDiscordConfig,
    token: TokenFn,
    http: HttpFn,
    clock: ClockFn,
    session: RefCell<GatewaySession>,
}

impl LiveDiscordClient {
    pub fn new(
        config: LiveDiscordConfig,
        token: TokenFn,
        http: HttpFn,
        clock: ClockFn,
        session_id: Option<String>,
        seq: Option<i64>,
    ) -> Self {
        Self {
            config,
            token,
            http,
            clock,
            session: RefCell::new(GatewaySession::new(session_id, seq)),
        }
    }

    // Session facts survive reconnects so a later HELLO turns into RESUME.
    pub fn session_facts(&self) -> (Option<String>, Option<i64>) {
        let session = self.session.borrow();
        (session.session_id.clone(), session.seq)
    }

    fn token_value(&self) -> Result<String, GatewayError> {
        let Some(token) = (self.token)() else {
            return Err(GatewayError::NoToken);
        };
        if token.trim().is_empty() {
            return Err(GatewayError::NoToken);
        }
        Ok(token)
    }

    fn session_snapshot(&self) -> GatewaySession {
        self.session.borrow().clone()
    }

    fn rest_url(&self, path: &str) -> String {
        format!(
            "{}{}",
            self.config.rest_base.trim().trim_end_matches('/'),
            path
        )
    }

    fn frame_mask(&self) -> [u8; 4] {
        let key = self.config.handshake_key;
        [key[0] | 1, key[1] | 1, key[2] | 1, key[3] | 1]
    }

    // One injected REST call. The token is borrowed only for this call; every
    // failure is mapped to a static DiscordError sentence, never to a body.
    fn request(&self, method: &'static str, path: String, body: Value) -> Result<(), DiscordError> {
        if path.is_empty() {
            return Err(DiscordError::MalformedEvent);
        }
        let Some(token) = (self.token)() else {
            return Err(DiscordError::NotConfigured);
        };
        if token.trim().is_empty() {
            return Err(DiscordError::NotConfigured);
        }
        let response = (self.http)(
            token.trim(),
            HttpRequest {
                method,
                url: self.rest_url(&path),
                body,
            },
        )?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else if response.status == 401 || response.status == 403 {
            Err(DiscordError::Declined)
        } else {
            Err(DiscordError::SendFailed)
        }
    }

    // Drive one gateway connection until it closes or asks for a reconnect.
    async fn gateway_once(&self) -> Result<(), GatewayError> {
        let token = self.token_value()?;
        let target = parse_ws_url(&self.config.ws_url)?;
        if self.config.handshake_key == [0u8; 16] {
            return Err(GatewayError::BadConfig);
        }
        let key = base64_encode(&self.config.handshake_key);
        let mut stream = TcpStream::connect((target.host.as_str(), target.port))
            .await
            .map_err(|_| GatewayError::Socket)?;
        let request = upgrade_request(&target.host, &target.path, &key);
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|_| GatewayError::Socket)?;
        let head = read_response_head(&mut stream).await?;
        validate_upgrade(&head, &key)?;

        let (mut reader, mut writer) = tokio::io::split(stream);
        let mask = self.frame_mask();
        let snapshot = self.session_snapshot();
        let mut session = GatewaySession::new(snapshot.session_id, snapshot.seq);
        let mut buffer = Vec::new();

        loop {
            let now = (self.clock)();
            if heartbeat_timed_out(&session, now) {
                return Err(GatewayError::HeartbeatTimeout);
            }
            if heartbeat_due(&session, now) {
                mark_heartbeat_sent(&mut session, now);
                write_json_frame(&mut writer, &heartbeat_payload(session.seq), mask).await?;
            }

            let elapsed = now.saturating_sub(session.heartbeat_sent_at_ms).max(0) as u64;
            let remaining = if session.heartbeat_interval_ms == 0 {
                MIN_HEARTBEAT_INTERVAL_MS
            } else {
                session
                    .heartbeat_interval_ms
                    .saturating_sub(elapsed)
                    .clamp(1, MAX_HEARTBEAT_INTERVAL_MS)
            };
            let wire = match tokio::time::timeout(
                Duration::from_millis(remaining),
                read_wire_frame(&mut reader, &mut buffer),
            )
            .await
            {
                Ok(result) => result?,
                Err(_) => continue,
            };
            match wire {
                WireFrame::Ping(payload) => {
                    write_frame(&mut writer, WS_PONG, &payload, mask).await?;
                }
                WireFrame::Pong => {}
                WireFrame::Close => return Err(GatewayError::Closed),
                WireFrame::Text(value) => {
                    let frame = parse_frame(&value)?;
                    let action = apply_frame(&mut session, frame, (self.clock)());
                    match action {
                        GatewayAction::None => {}
                        GatewayAction::Identify => {
                            let payload = identify_payload(token.trim(), self.config.intents);
                            write_json_frame(&mut writer, &payload, mask).await?;
                        }
                        GatewayAction::Resume { session_id, seq } => {
                            let payload = resume_payload(token.trim(), &session_id, seq);
                            write_json_frame(&mut writer, &payload, mask).await?;
                        }
                        GatewayAction::Heartbeat => {
                            mark_heartbeat_sent(&mut session, (self.clock)());
                            write_json_frame(&mut writer, &heartbeat_payload(session.seq), mask)
                                .await?;
                        }
                        GatewayAction::Reconnect { .. } => return Err(GatewayError::Reconnect),
                        GatewayAction::Event { .. } => {
                            *self.session.borrow_mut() =
                                GatewaySession::new(session.session_id.clone(), session.seq);
                        }
                    }
                }
            }
        }
    }

    // Bounded reconnect loop. Configuration/token/TLS failures are terminal;
    // transient socket and gateway failures retry within the injected budget.
    pub async fn run_gateway(&self) -> Result<(), GatewayError> {
        let mut attempt = 0u32;
        loop {
            match self.gateway_once().await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if matches!(
                        error,
                        GatewayError::NoToken
                            | GatewayError::BadConfig
                            | GatewayError::TlsUnavailable
                            | GatewayError::BadHandshake
                    ) {
                        return Err(error);
                    }
                    let Some(delay) = reconnect_delay_ms(&self.config.reconnect, attempt) else {
                        return Err(GatewayError::ReconnectExhausted);
                    };
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(Duration::from_millis(delay.max(0) as u64)).await;
                }
            }
        }
    }
}

impl DiscordTransport for LiveDiscordClient {
    fn send_message(&self, channel_id: &str, text: &str) -> Result<(), DiscordError> {
        if channel_id.trim().is_empty() {
            return Err(DiscordError::MalformedEvent);
        }
        self.request(
            "POST",
            format!("/channels/{channel_id}/messages"),
            json!({ "content": text }),
        )
    }

    fn send_embed(
        &self,
        channel_id: &str,
        title: &str,
        description: &str,
    ) -> Result<(), DiscordError> {
        if channel_id.trim().is_empty() {
            return Err(DiscordError::MalformedEvent);
        }
        self.request(
            "POST",
            format!("/channels/{channel_id}/messages"),
            json!({ "embeds": [{ "title": title, "description": description }] }),
        )
    }

    fn react(&self, channel_id: &str, message_id: &str, emoji: &str) -> Result<(), DiscordError> {
        if channel_id.trim().is_empty() || message_id.trim().is_empty() || emoji.trim().is_empty() {
            return Err(DiscordError::MalformedEvent);
        }
        self.request(
            "PUT",
            format!("/channels/{channel_id}/messages/{message_id}/reactions/{emoji}/@me"),
            json!({}),
        )
    }

    fn create_thread(
        &self,
        channel_id: &str,
        message_id: &str,
        name: &str,
    ) -> Result<(), DiscordError> {
        if channel_id.trim().is_empty() || name.trim().is_empty() {
            return Err(DiscordError::MalformedEvent);
        }
        let path = if message_id.trim().is_empty() {
            format!("/channels/{channel_id}/threads")
        } else {
            format!("/channels/{channel_id}/messages/{message_id}/threads")
        };
        self.request("POST", path, json!({ "name": name }))
    }
}

// --------------------------------------------------------------------------- //
// Tests: fake frame / clock / HTTP seams only. No socket and no network.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const TOKEN: &str = "s3cr3t-token-value";

    fn token(value: Option<&'static str>) -> TokenFn {
        Box::new(move || value.map(str::to_string))
    }

    fn clock(value: i64) -> ClockFn {
        Box::new(move || value)
    }

    fn config() -> LiveDiscordConfig {
        let mut config = LiveDiscordConfig::new(
            "ws://127.0.0.1:8443/gateway?v=10&encoding=json",
            "https://discord.test/api/v10",
        );
        config.intents = 513;
        config.handshake_key = [1u8; 16];
        config.reconnect = ReconnectFacts {
            max_attempts: 3,
            base_delay_ms: 10,
            max_delay_ms: 35,
        };
        config
    }

    fn ok_http() -> HttpFn {
        Box::new(|_, _| {
            Ok(HttpResponse {
                status: 200,
                body: json!({}),
            })
        })
    }

    #[test]
    fn hello_becomes_identify_and_the_token_is_not_in_errors() {
        let hello = parse_frame(&json!({ "op": 10, "d": { "heartbeat_interval": 41250 } }))
            .expect("HELLO parses");
        let mut session = GatewaySession::new(None, None);
        assert_eq!(
            apply_frame(&mut session, hello, 1_000),
            GatewayAction::Identify
        );

        let payload = identify_payload(TOKEN, 513);
        assert_eq!(payload["op"].as_u64(), Some(u64::from(OP_IDENTIFY)));
        assert_eq!(payload["d"]["token"].as_str(), Some(TOKEN));
        assert_eq!(payload["d"]["intents"].as_u64(), Some(513));

        for error in [
            GatewayError::NoToken,
            GatewayError::BadHandshake,
            GatewayError::Socket,
            GatewayError::ReconnectExhausted,
        ] {
            assert!(!error.message().contains(TOKEN));
            assert!(!error.as_str().contains(TOKEN));
            assert!(!format!("{error:?}").contains(TOKEN));
        }
    }

    #[test]
    fn resume_uses_the_injected_session_id_and_sequence() {
        let mut session = GatewaySession::new(Some("sess-1".into()), Some(41));
        let hello = parse_frame(&json!({ "op": 10, "d": { "heartbeat_interval": 1000 } }))
            .expect("HELLO parses");
        assert_eq!(
            apply_frame(&mut session, hello, 0),
            GatewayAction::Resume {
                session_id: "sess-1".into(),
                seq: 41,
            }
        );
        let payload = resume_payload(TOKEN, "sess-1", 41);
        assert_eq!(payload["op"].as_u64(), Some(u64::from(OP_RESUME)));
        assert_eq!(payload["d"]["session_id"].as_str(), Some("sess-1"));
        assert_eq!(payload["d"]["seq"].as_i64(), Some(41));
        assert_eq!(payload["d"]["token"].as_str(), Some(TOKEN));
    }

    #[test]
    fn dispatch_routes_events_and_pins_session_facts() {
        let mut session = GatewaySession::new(None, None);
        let ready = parse_frame(&json!({
            "op": 0, "s": 1, "t": "READY",
            "d": { "session_id": "sess-1", "user": { "id": "bot-1" } }
        }))
        .expect("READY parses");
        assert_eq!(
            apply_frame(&mut session, ready, 2_000),
            GatewayAction::Event {
                name: "READY".into(),
                seq: Some(1),
            }
        );
        assert_eq!(session.session_id.as_deref(), Some("sess-1"));
        assert_eq!(session.seq, Some(1));

        let message = parse_frame(&json!({
            "op": 0, "s": 2, "t": "MESSAGE_CREATE", "d": { "id": "m1" }
        }))
        .expect("dispatch parses");
        assert_eq!(
            apply_frame(&mut session, message, 2_001),
            GatewayAction::Event {
                name: "MESSAGE_CREATE".into(),
                seq: Some(2),
            }
        );
        assert_eq!(session.seq, Some(2));
        assert_eq!(session.session_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn heartbeat_ack_and_injected_clock_drive_the_interval() {
        let mut session = GatewaySession::new(None, None);
        let hello = parse_frame(&json!({ "op": 10, "d": { "heartbeat_interval": 1000 } }))
            .expect("HELLO parses");
        apply_frame(&mut session, hello, 0);
        assert!(heartbeat_due(&session, 1000));

        mark_heartbeat_sent(&mut session, 1000);
        assert!(!heartbeat_due(&session, 1050));
        assert!(heartbeat_timed_out(&session, 2000));

        let ack = parse_frame(&json!({ "op": 11, "d": null })).expect("ACK parses");
        assert_eq!(apply_frame(&mut session, ack, 1050), GatewayAction::None);
        assert!(!heartbeat_timed_out(&session, 2000));
        assert!(heartbeat_due(&session, 2000));

        let request = parse_frame(&json!({ "op": 1, "d": 2 })).expect("heartbeat parses");
        assert_eq!(
            apply_frame(&mut session, request, 2010),
            GatewayAction::Heartbeat
        );
        assert_eq!(
            heartbeat_payload(Some(2))["op"].as_u64(),
            Some(u64::from(OP_HEARTBEAT))
        );
    }

    #[test]
    fn reconnect_backoff_is_bounded_and_invalid_session_clears_state() {
        let facts = ReconnectFacts {
            max_attempts: 3,
            base_delay_ms: 10,
            max_delay_ms: 35,
        };
        assert_eq!(reconnect_delay_ms(&facts, 0), Some(10));
        assert_eq!(reconnect_delay_ms(&facts, 1), Some(20));
        assert_eq!(reconnect_delay_ms(&facts, 2), Some(35));
        assert_eq!(reconnect_delay_ms(&facts, 3), None);

        let mut session = GatewaySession::new(Some("sess-1".into()), Some(7));
        assert_eq!(
            apply_frame(&mut session, GatewayFrame::Reconnect, 0),
            GatewayAction::Reconnect { resumable: true }
        );
        let mut fresh = GatewaySession::new(None, None);
        assert_eq!(
            apply_frame(&mut fresh, GatewayFrame::Reconnect, 0),
            GatewayAction::Reconnect { resumable: false }
        );
        assert_eq!(
            apply_frame(
                &mut session,
                GatewayFrame::InvalidSession { resumable: false },
                0
            ),
            GatewayAction::Reconnect { resumable: false }
        );
        assert!(session.session_id.is_none() && session.seq.is_none());
    }

    #[test]
    fn rest_methods_route_through_the_injected_http_seam() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        let http: HttpFn = Box::new(move |token, request| {
            sink.borrow_mut().push((
                token.to_string(),
                request.method.to_string(),
                request.url.clone(),
                request.body.clone(),
            ));
            Ok(HttpResponse {
                status: 200,
                body: json!({}),
            })
        });
        let client =
            LiveDiscordClient::new(config(), token(Some(TOKEN)), http, clock(0), None, None);

        client.send_message("c1", "hi").expect("message sends");
        client.send_embed("c1", "t", "d").expect("embed sends");
        client.react("c1", "m1", "rocket").expect("reaction sends");
        client
            .create_thread("c1", "m1", "th")
            .expect("thread creates");
        client
            .send_components("c1", "fallback", "l", &[], "p")
            .expect("components fall back to text");

        let rows = seen.borrow();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].1, "POST");
        assert_eq!(
            rows[0].2,
            "https://discord.test/api/v10/channels/c1/messages"
        );
        assert_eq!(rows[0].3["content"].as_str(), Some("hi"));
        assert_eq!(rows[1].3["embeds"][0]["title"].as_str(), Some("t"));
        assert_eq!(rows[2].1, "PUT");
        assert!(rows[2].2.contains("/messages/m1/reactions/rocket/@me"));
        assert_eq!(rows[3].1, "POST");
        assert!(rows[3].2.ends_with("/channels/c1/messages/m1/threads"));
        assert_eq!(rows[3].3["name"].as_str(), Some("th"));
        assert_eq!(rows[4].3["content"].as_str(), Some("fallback"));
        for row in rows.iter() {
            assert_eq!(row.0, TOKEN);
        }
    }

    #[test]
    fn unauthorized_status_is_a_static_refusal_with_no_token_echo() {
        let echo_http: HttpFn = Box::new(|_, request| {
            Ok(HttpResponse {
                status: 401,
                body: json!({
                    "message": format!("invalid token {TOKEN}"),
                    "url": request.url,
                }),
            })
        });
        let client = LiveDiscordClient::new(
            config(),
            token(Some(TOKEN)),
            echo_http,
            clock(0),
            None,
            None,
        );
        let error = client.send_message("c1", "hello").expect_err("401 refuses");
        assert_eq!(error, DiscordError::Declined);
        assert_eq!(error.as_str(), "declined");
        assert!(!error.message().contains(TOKEN));
        assert!(!format!("{error:?}").contains(TOKEN));
    }

    #[test]
    fn missing_or_blank_token_refuses_closed() {
        let none = LiveDiscordClient::new(config(), token(None), ok_http(), clock(0), None, None);
        assert_eq!(
            none.send_message("c1", "hi"),
            Err(DiscordError::NotConfigured)
        );
        let blank = LiveDiscordClient::new(
            config(),
            token(Some("   ")),
            ok_http(),
            clock(0),
            None,
            None,
        );
        assert_eq!(
            blank.send_embed("c1", "t", "d"),
            Err(DiscordError::NotConfigured)
        );
    }

    #[test]
    fn malformed_and_unsupported_inputs_fail_closed() {
        assert_eq!(parse_frame(&json!({})), Err(GatewayError::MalformedFrame));
        assert_eq!(
            parse_frame(&json!({ "op": 42 })),
            Err(GatewayError::UnsupportedOpcode)
        );
        assert_eq!(
            parse_frame(&json!({ "op": 10, "d": {} })),
            Err(GatewayError::MalformedHello)
        );
        assert_eq!(
            parse_frame(&json!({ "op": 10, "d": { "heartbeat_interval": 1 } })),
            Err(GatewayError::MalformedHello)
        );
        assert_eq!(
            parse_ws_url("wss://gateway.discord.gg/?v=10").unwrap_err(),
            GatewayError::TlsUnavailable
        );
        assert!(parse_ws_url("http://gateway").is_err());
        assert!(parse_ws_url("ws://host\r\nX: y").is_err());
        let target = parse_ws_url("ws://localhost:8443/gateway?v=10").expect("ws parses");
        assert_eq!(target.host, "localhost");
        assert_eq!(target.port, 8443);
        assert_eq!(target.path, "/gateway?v=10");
    }

    #[test]
    fn client_frames_are_masked_and_handshake_is_validated() {
        let bytes = encode_client_frame(WS_TEXT, b"{}", [1, 2, 3, 4]).expect("frame encodes");
        assert_eq!(bytes[0], 0x80 | WS_TEXT);
        assert_eq!(bytes[1], 0x80 | 2);
        assert_eq!(&bytes[2..6], &[1u8, 2, 3, 4]);
        let decoded: Vec<u8> = bytes[6..]
            .iter()
            .enumerate()
            .map(|(index, byte)| *byte ^ [1u8, 2, 3, 4][index % 4])
            .collect();
        assert_eq!(decoded, vec![b'{', b'}']);

        let request = upgrade_request("localhost", "/gateway", "dGhlIHNhbXBsZSBub25jZQ==");
        assert!(request.starts_with("GET /gateway HTTP/1.1\r\n"));
        assert!(request.contains("Sec-WebSocket-Version: 13\r\n"));
        assert!(
            validate_upgrade(
                "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
                "dGhlIHNhbXBsZSBub25jZQ=="
            )
            .is_ok()
        );
        assert_eq!(
            validate_upgrade(
                "HTTP/1.1 400 Bad Request\r\n\r\n",
                "dGhlIHNhbXBsZSBub25jZQ=="
            ),
            Err(GatewayError::BadHandshake)
        );
    }

    #[test]
    fn session_facts_survive_construction() {
        let client = LiveDiscordClient::new(
            config(),
            token(Some(TOKEN)),
            ok_http(),
            clock(0),
            Some("sess-9".into()),
            Some(12),
        );
        assert_eq!(
            client.session_facts(),
            (Some("sess-9".to_string()), Some(12))
        );
    }
}
