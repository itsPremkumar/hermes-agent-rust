//! F-gateway transport **skeleton**: the wire layer a Rust-native `/api/ws`
//! listener needs, expressed as pure functions over injected bytes and facts.
//!
//! This is Phase 1 of the native gateway wiring. It owns:
//!
//! * the HTTP upgrade handshake (`GET /api/ws?...` -> `101 Switching Protocols`)
//!   with a self-contained SHA-1 / Base64 implementation and no new dependency;
//! * a WebSocket frame codec for masked client text frames, ping/pong and close;
//! * JSON-RPC 2.0 envelope helpers and a six-method, read-only boot table;
//! * builder / serve-plan decisions (bind address, ticket requirement).
//!
//! Nothing here opens a socket, reads a clock, the environment, a config file or
//! a profile home. Frames, requests and every result value are supplied by the
//! caller; the module only classifies and shapes them. `hermes_contracts` is a
//! *dev*-dependency of `hermes_backend`, so the wire structs below are a local
//! mirror of `hermes_contracts::{RpcRequest,RpcResponse,RpcError}`. The parity
//! gate `tests/gateway_transport_parity.rs` replays
//! `migration/fixtures/gateway_transport.json` and cross-checks the envelope
//! shapes against the real crate.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * No listener, TLS, origin check, ticket redemption or profile binding.
//!   [`build_serve_plan`] decides the bind address / ticket requirement; the
//!   caller must bind the owning profile scope and redeem tickets.
//! * `config.get`, `tools.list` and the session listing return *injected*
//!   projections, not live config / tool / session services. No state is read.
//! * `sessions.list` is the spelling requested by the skeleton; the pinned wire
//!   spells it `session.list`. Both names are in the table and share one handler.
//! * Only single, FIN=1 text frames are accepted: fragmented and binary frames
//!   are typed errors, not silently concatenated.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

// --------------------------------------------------------------------------- #
// Wire constants
// --------------------------------------------------------------------------- #

/// Path the native transport listens on (`gateway/run_api.py`, `gateway_client.gateway_ws_target`).
pub const UPGRADE_PATH: &str = "/api/ws";
/// RFC 6455 §4.2.1 concatenation suffix for `Sec-WebSocket-Accept`.
pub const WEBSOCKET_MAGIC_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// The only WebSocket version this skeleton accepts.
pub const WEBSOCKET_VERSION: &str = "13";
/// RFC 6455 requires a client key to decode to exactly 16 bytes.
pub const WEBSOCKET_KEY_BYTES: usize = 16;
/// `gateway.session_contract.CANONICAL_GATEWAY_PROTOCOL`.
pub const GATEWAY_WS_PROTOCOL: &str = "hermes-gateway-v1";
/// `hermes_cli.gateway_client.GATEWAY_WS_TICKET_PREFIX`.
pub const GATEWAY_WS_TICKET_PREFIX: &str = "hermes-gateway-ticket.";
/// `gateway/run_api.py::start_gateway_api` default bind host.
pub const DEFAULT_BIND_HOST: &str = "127.0.0.1";
/// Gateway publishes a dynamically-bound port via discovery; `0` means ephemeral.
pub const DEFAULT_BIND_PORT: u16 = 0;
/// Largest single frame accepted by the codec (`hermes_cli.gateway_client.EVENT_OVERFLOW_BYTES`).
pub const MAX_FRAME_BYTES: u64 = 8 * 1024 * 1024;

/// JSON-RPC version stamped on every envelope.
pub const JSONRPC_VERSION: &str = "2.0";
/// JSON-RPC method-not-found code (also `tui_gateway.contracts.registry.unknown_method_message` route).
pub const JSONRPC_METHOD_NOT_FOUND: i32 = -32601;
pub const JSONRPC_METHOD_NOT_FOUND_MESSAGE: &str = "Method not found";
/// JSON-RPC invalid-params code (`tui_gateway` unknown param keys answer `4001`/`-32602` family).
pub const JSONRPC_INVALID_PARAMS: i32 = -32602;

pub const METHOD_PING: &str = "ping";
pub const METHOD_CONFIG_GET: &str = "config.get";
pub const METHOD_TOOLS_LIST: &str = "tools.list";
/// Skeleton spelling; the pinned wire calls this `session.list`.
pub const METHOD_SESSIONS_LIST: &str = "sessions.list";
pub const METHOD_SESSION_LIST: &str = "session.list";
pub const METHOD_CLIENT_CAPABILITIES: &str = "client.capabilities";
pub const METHOD_GATEWAY_CAPABILITIES: &str = "gateway.capabilities";
/// Heartbeat sent by the canonical clients; distinct from the `ping` method.
pub const METHOD_GATEWAY_PING: &str = "gateway.ping";

const OPCODE_TEXT: u8 = 0x1;
const OPCODE_CLOSE: u8 = 0x8;
const OPCODE_PING: u8 = 0x9;
const OPCODE_PONG: u8 = 0xA;
const FIN_BIT: u8 = 0x80;
const MASK_BIT: u8 = 0x80;

// --------------------------------------------------------------------------- #
// Small, dependency-free SHA-1 / Base64 (RFC 3174, RFC 4648)
// --------------------------------------------------------------------------- #

/// SHA-1 of `data`, as 20 big-endian bytes. No crate dependency, no I/O.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_length = (data.len() as u64).wrapping_mul(8);
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_be_bytes());

    for block in message.chunks_exact(64) {
        let mut words = [0u32; 80];
        for (index, word) in words.iter_mut().enumerate().take(16) {
            let offset = index * 4;
            *word = u32::from_be_bytes([
                block[offset],
                block[offset + 1],
                block[offset + 2],
                block[offset + 3],
            ]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) =
            (state[0], state[1], state[2], state[3], state[4]);
        for (index, word) in words.iter().enumerate() {
            let (function, constant) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(function)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut digest = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn base64_digit(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Standard Base64 with padding. Used for the SHA-1 digest and for key validation.
pub fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let first = chunk[0] as u32;
        let second = chunk.get(1).copied().unwrap_or(0) as u32;
        let third = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (first << 16) | (second << 8) | third;
        out.push(ALPHABET[((triple >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Strict Base64 decode: padded quadruples, no whitespace, `None` on any oddity.
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    if let Some(first_pad) = bytes.iter().position(|byte| *byte == b'=') {
        if first_pad < bytes.len() - 2 || bytes[first_pad..].iter().any(|byte| *byte != b'=') {
            return None;
        }
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for quad in bytes.chunks_exact(4) {
        let first = base64_digit(quad[0])?;
        let second = base64_digit(quad[1])?;
        if quad[2] == b'=' {
            if quad[3] != b'=' {
                return None;
            }
            let triple = ((first as u32) << 18) | ((second as u32) << 12);
            out.push((triple >> 16) as u8);
            continue;
        }
        let third = base64_digit(quad[2])?;
        if quad[3] == b'=' {
            let triple = ((first as u32) << 18) | ((second as u32) << 12) | ((third as u32) << 6);
            out.push((triple >> 16) as u8);
            out.push((triple >> 8) as u8);
            continue;
        }
        let fourth = base64_digit(quad[3])?;
        let triple = ((first as u32) << 18)
            | ((second as u32) << 12)
            | ((third as u32) << 6)
            | (fourth as u32);
        out.push((triple >> 16) as u8);
        out.push((triple >> 8) as u8);
        out.push(triple as u8);
    }
    Some(out)
}

/// RFC 6455 §4.2.1: `Base64(SHA-1(key + GUID))`.
pub fn sec_websocket_accept(key: &str) -> String {
    let mut material = Vec::with_capacity(key.len() + WEBSOCKET_MAGIC_GUID.len());
    material.extend_from_slice(key.as_bytes());
    material.extend_from_slice(WEBSOCKET_MAGIC_GUID.as_bytes());
    base64_encode(&sha1(&material))
}

// --------------------------------------------------------------------------- #
// HTTP upgrade (pure parse + decision + response bytes)
// --------------------------------------------------------------------------- #

/// Why an upgrade was refused. Kept typed so no caller hedges with a 200 response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeReject {
    MalformedRequestLine,
    WrongMethod(String),
    WrongPath(String),
    MissingHeader(&'static str),
    InvalidHeader(&'static str),
    MissingTicket,
}

impl UpgradeReject {
    pub fn status(&self) -> u16 {
        match self {
            Self::WrongPath(_) => 404,
            Self::WrongMethod(_) => 405,
            _ => 400,
        }
    }

    pub fn reason_phrase(&self) -> &'static str {
        match self.status() {
            404 => "Not Found",
            405 => "Method Not Allowed",
            _ => "Bad Request",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::MalformedRequestLine => "malformed request line".to_string(),
            Self::WrongMethod(method) => format!("unsupported method: {method}"),
            Self::WrongPath(path) => format!("unknown path: {path}"),
            Self::MissingHeader(name) => format!("missing header: {name}"),
            Self::InvalidHeader(name) => format!("invalid header: {name}"),
            Self::MissingTicket => "missing session ticket".to_string(),
        }
    }
}

/// Query values the skeleton uses. Unknown keys are ignored, never trusted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// A validated `GET /api/ws?...` request, without any socket attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeRequest {
    pub path: String,
    pub query: GatewayQuery,
    pub key: String,
    pub subprotocol: Option<String>,
}

/// The subprotocol(s) the owner will echo on a successful upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedUpgrade {
    pub accept_key: String,
    pub protocol: String,
    /// Echo the subprotocol header only when the client requested one.
    /// Explicit-URL clients send no subprotocol; emitting one anyway is an
    /// RFC violation and makes undici-based clients reject the handshake.
    pub echo_protocol: bool,
}

/// The single outcome of an upgrade decision: accept with headers, or reject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeDecision {
    Accept(AcceptedUpgrade),
    Reject(UpgradeReject),
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let high = hex_digit(bytes[index + 1])?;
                let low = hex_digit(bytes[index + 2])?;
                out.push((high << 4) | low);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Parse a `key=value&...` query into the two known fields (percent-decoded).
pub fn parse_query(query: &str) -> GatewayQuery {
    let mut parsed = GatewayQuery::default();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((raw_key, raw_value)) = pair.split_once('=') else {
            continue;
        };
        let Some(value) = percent_decode(raw_value) else {
            continue;
        };
        match raw_key {
            "ticket" => parsed.ticket = Some(value),
            "profile" => parsed.profile = Some(value),
            _ => {}
        }
    }
    parsed
}

/// Validate the raw HTTP request head. Header names are case-insensitive; the
/// three RFC-required headers plus the version must be present and well-formed.
pub fn parse_upgrade_request(raw: &str) -> Result<UpgradeRequest, UpgradeReject> {
    let mut lines = raw.split("\r\n");
    let request_line = lines.next().ok_or(UpgradeReject::MalformedRequestLine)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or(UpgradeReject::MalformedRequestLine)?;
    let target = parts.next().ok_or(UpgradeReject::MalformedRequestLine)?;
    if parts.next().is_none() {
        return Err(UpgradeReject::MalformedRequestLine);
    }
    if method != "GET" {
        return Err(UpgradeReject::WrongMethod(method.to_string()));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != UPGRADE_PATH {
        return Err(UpgradeReject::WrongPath(path.to_string()));
    }

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(UpgradeReject::MalformedRequestLine);
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
    }

    match headers.get("upgrade") {
        Some(value) if value.eq_ignore_ascii_case("websocket") => {}
        Some(_) => return Err(UpgradeReject::InvalidHeader("upgrade")),
        None => return Err(UpgradeReject::MissingHeader("upgrade")),
    }
    match headers.get("connection") {
        Some(value)
            if value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade")) => {}
        Some(_) => return Err(UpgradeReject::InvalidHeader("connection")),
        None => return Err(UpgradeReject::MissingHeader("connection")),
    }
    match headers.get("sec-websocket-version") {
        Some(value) if value == WEBSOCKET_VERSION => {}
        Some(_) => return Err(UpgradeReject::InvalidHeader("sec-websocket-version")),
        None => return Err(UpgradeReject::MissingHeader("sec-websocket-version")),
    }
    let key = headers
        .get("sec-websocket-key")
        .ok_or(UpgradeReject::MissingHeader("sec-websocket-key"))?
        .clone();
    if base64_decode(&key).is_none_or(|bytes| bytes.len() != WEBSOCKET_KEY_BYTES) {
        return Err(UpgradeReject::InvalidHeader("sec-websocket-key"));
    }
    let subprotocol = headers
        .get("sec-websocket-protocol")
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    Ok(UpgradeRequest {
        path: path.to_string(),
        query: parse_query(query),
        key,
        subprotocol,
    })
}

/// The exact `101 Switching Protocols` head the skeleton emits.
pub fn switching_protocols_response(accepted: &AcceptedUpgrade) -> String {
    let mut out = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n",
        accepted.accept_key
    );
    if accepted.echo_protocol {
        out.push_str(&format!(
            "Sec-WebSocket-Protocol: {}\r\n",
            accepted.protocol
        ));
    }
    out.push_str("\r\n");
    out
}

/// An empty-body refusal with the status derived from the typed reason.
pub fn rejection_response(reject: &UpgradeReject) -> String {
    format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        reject.status(),
        reject.reason_phrase()
    )
}

// --------------------------------------------------------------------------- #
// WebSocket frame codec (masked client -> parsed, parsed -> unmasked server)
// --------------------------------------------------------------------------- #

/// One supported client-to-server frame. No fragmentation, no binary payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientFrame {
    Text(String),
    Ping(Vec<u8>),
    Close { code: Option<u16>, reason: Vec<u8> },
}

/// Every way a client frame can fail validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    Truncated,
    TooLarge { len: u64 },
    Fragmented,
    UnmaskedClientFrame,
    UnsupportedOpcode(u8),
    InvalidUtf8,
    InvalidCloseCode,
}

/// Decode one complete client frame. Extra bytes after the frame are ignored by
/// the caller's streaming loop; this function sees exactly one frame.
pub fn parse_client_frame(bytes: &[u8]) -> Result<ClientFrame, FrameError> {
    if bytes.len() < 2 {
        return Err(FrameError::Truncated);
    }
    let fin = bytes[0] & FIN_BIT != 0;
    let opcode = bytes[0] & 0x0F;
    let masked = bytes[1] & MASK_BIT != 0;
    let mut length = (bytes[1] & 0x7F) as u64;
    let mut cursor = 2usize;
    if length == 126 {
        if bytes.len() < 4 {
            return Err(FrameError::Truncated);
        }
        length = u16::from_be_bytes([bytes[2], bytes[3]]) as u64;
        cursor = 4;
    } else if length == 127 {
        if bytes.len() < 10 {
            return Err(FrameError::Truncated);
        }
        length = u64::from_be_bytes([
            bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
        ]);
        cursor = 10;
    }
    if !fin {
        return Err(FrameError::Fragmented);
    }
    if !masked {
        return Err(FrameError::UnmaskedClientFrame);
    }
    if length > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge { len: length });
    }
    let length = length as usize;
    if bytes.len() < cursor + 4 + length {
        return Err(FrameError::Truncated);
    }
    let mask = [
        bytes[cursor],
        bytes[cursor + 1],
        bytes[cursor + 2],
        bytes[cursor + 3],
    ];
    let payload: Vec<u8> = bytes[cursor + 4..cursor + 4 + length]
        .iter()
        .enumerate()
        .map(|(index, byte)| *byte ^ mask[index % 4])
        .collect();

    match opcode {
        OPCODE_TEXT => Ok(ClientFrame::Text(
            String::from_utf8(payload).map_err(|_| FrameError::InvalidUtf8)?,
        )),
        OPCODE_PING => Ok(ClientFrame::Ping(payload)),
        OPCODE_CLOSE => {
            if payload.len() == 1 {
                return Err(FrameError::InvalidCloseCode);
            }
            let code = if payload.len() >= 2 {
                Some(u16::from_be_bytes([payload[0], payload[1]]))
            } else {
                None
            };
            let reason = if payload.len() >= 2 {
                payload[2..].to_vec()
            } else {
                Vec::new()
            };
            Ok(ClientFrame::Close { code, reason })
        }
        other => Err(FrameError::UnsupportedOpcode(other)),
    }
}

/// Encode one unmasked server frame. Lengths 0..=125, 126 and 127 are RFC-shaped.
pub fn encode_server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(FIN_BIT | (opcode & 0x0F));
    match payload.len() {
        0..=125 => out.push(payload.len() as u8),
        126..=65535 => {
            out.push(126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            out.push(127);
            out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

/// A JSON-RPC answer is always an unmasked text frame.
pub fn server_text_frame(text: &str) -> Vec<u8> {
    encode_server_frame(OPCODE_TEXT, text.as_bytes())
}

/// Ping answer: same payload, opcode `0xA`, no mask.
pub fn pong_frame(payload: &[u8]) -> Vec<u8> {
    encode_server_frame(OPCODE_PONG, payload)
}

/// Server-initiated close (or echo of a client close).
pub fn close_frame(code: u16, reason: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(reason.len() + 2);
    payload.extend_from_slice(&code.to_be_bytes());
    payload.extend_from_slice(reason);
    encode_server_frame(OPCODE_CLOSE, &payload)
}

/// Control-frame answer: pong for ping, close echo for close, nothing for text.
/// Text frames are for the JSON-RPC dispatcher, not for this codec.
pub fn reply_to_client_frame(frame: &ClientFrame) -> Option<Vec<u8>> {
    match frame {
        ClientFrame::Ping(payload) => Some(pong_frame(payload)),
        ClientFrame::Close { code, reason } => Some(close_frame(code.unwrap_or(1000), reason)),
        ClientFrame::Text(_) => None,
    }
}

// --------------------------------------------------------------------------- #
// JSON-RPC envelopes (local mirror of hermes_contracts wire structs)
// --------------------------------------------------------------------------- #

/// Local mirror of `hermes_contracts::RpcRequest` (`params` defaults to null).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayRpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Local mirror of `hermes_contracts::RpcError` with `data: None` omitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayRpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Local mirror of `hermes_contracts::RpcResponse` (result XOR error).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<GatewayRpcError>,
}

/// Typed request-shape failure. Serde's prose is deliberately not retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcRequestError {
    InvalidJson,
    NotObject,
    InvalidVersion(String),
    MissingId,
}

/// Parse and validate one JSON-RPC request frame (version and id are mandatory).
pub fn parse_rpc_request(text: &str) -> Result<GatewayRpcRequest, RpcRequestError> {
    let value: Value = serde_json::from_str(text).map_err(|_| RpcRequestError::InvalidJson)?;
    let object = value.as_object().ok_or(RpcRequestError::NotObject)?;
    match object.get("jsonrpc").and_then(Value::as_str) {
        Some(JSONRPC_VERSION) => {}
        other => {
            return Err(RpcRequestError::InvalidVersion(
                other.unwrap_or_default().to_string(),
            ));
        }
    }
    if !object.contains_key("id") {
        return Err(RpcRequestError::MissingId);
    }
    serde_json::from_value(value).map_err(|_| RpcRequestError::InvalidJson)
}

/// Success envelope: `{"jsonrpc":"2.0","id":...,"result":...}`.
pub fn success_envelope(id: &Value, result: Value) -> GatewayRpcResponse {
    GatewayRpcResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: id.clone(),
        result: Some(result),
        error: None,
    }
}

/// Error envelope: `{"jsonrpc":"2.0","id":...,"error":{"code":...,"message":...}}`.
pub fn error_envelope(id: &Value, code: i32, message: &str) -> GatewayRpcResponse {
    GatewayRpcResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: id.clone(),
        result: None,
        error: Some(GatewayRpcError {
            code,
            message: message.to_string(),
            data: None,
        }),
    }
}

/// The typed error an unknown method always produces — never a fabricated result.
pub fn method_not_found_envelope(id: &Value, method: &str) -> GatewayRpcResponse {
    error_envelope(
        id,
        JSONRPC_METHOD_NOT_FOUND,
        &format!("{JSONRPC_METHOD_NOT_FOUND_MESSAGE}: {method}"),
    )
}

// --------------------------------------------------------------------------- #
// Injected read-only boot facts + table-driven dispatch
// --------------------------------------------------------------------------- #

/// One `config.get` projection: getter key -> the result object it answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigGetFact {
    pub key: String,
    pub result: Value,
}

/// One `tools.list` row (`ToolsetsListResult.toolsets[]` in the OpenRPC catalog).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolsetFact {
    pub name: String,
    pub description: String,
    pub tool_count: usize,
    pub enabled: bool,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
}

/// One `session.list` row plus the caller-invisible `include_hidden` flag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionFact {
    pub id: String,
    #[serde(default)]
    pub resolved_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub started_at: f64,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub live_message_count: Option<i64>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub lineage_root_id: Option<String>,
    #[serde(default)]
    pub hidden: bool,
}

/// Every fact the six boot methods read. The caller injects all of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GatewayFacts {
    #[serde(default)]
    pub pong: bool,
    #[serde(default)]
    pub per_session_exclusive_submit: bool,
    #[serde(default)]
    pub server_requests: Vec<String>,
    #[serde(default)]
    pub declines_not_shown: bool,
    #[serde(default)]
    pub canonical_clarify_batch: bool,
    /// Desktop's `client.capabilities` probe; native desktop sessions require true.
    #[serde(default)]
    pub desktop_local: bool,
    #[serde(default)]
    pub config_get: Vec<ConfigGetFact>,
    #[serde(default)]
    pub toolsets: Vec<ToolsetFact>,
    #[serde(default)]
    pub sessions: Vec<SessionFact>,
}

/// Typed reason a boot method did not answer with a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    MethodNotFound(String),
    InvalidParams(String),
}

impl DispatchError {
    pub fn code(&self) -> i32 {
        match self {
            Self::MethodNotFound(_) => JSONRPC_METHOD_NOT_FOUND,
            Self::InvalidParams(_) => JSONRPC_INVALID_PARAMS,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::MethodNotFound(method) => {
                format!("{JSONRPC_METHOD_NOT_FOUND_MESSAGE}: {method}")
            }
            Self::InvalidParams(detail) => format!("Invalid params: {detail}"),
        }
    }
}

/// One dispatch outcome: the ready-to-frame response and its typed error class.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchOutcome {
    pub response: GatewayRpcResponse,
    pub error: Option<DispatchError>,
}

impl DispatchOutcome {
    pub fn is_method_not_found(&self) -> bool {
        matches!(self.error, Some(DispatchError::MethodNotFound(_)))
    }
}

fn ping(_facts: &GatewayFacts, _request: &GatewayRpcRequest) -> Result<Value, DispatchError> {
    Ok(json!({ "pong": _facts.pong }))
}

fn gateway_capabilities(
    facts: &GatewayFacts,
    _request: &GatewayRpcRequest,
) -> Result<Value, DispatchError> {
    Ok(json!({ "per_session_exclusive_submit": facts.per_session_exclusive_submit }))
}

fn gateway_ping(
    _facts: &GatewayFacts,
    _request: &GatewayRpcRequest,
) -> Result<Value, DispatchError> {
    Ok(json!({ "ok": true }))
}

fn client_capabilities(
    facts: &GatewayFacts,
    _request: &GatewayRpcRequest,
) -> Result<Value, DispatchError> {
    Ok(json!({
        "server_requests": facts.server_requests,
        "declines_not_shown": facts.declines_not_shown,
        "canonical_clarify_batch": facts.canonical_clarify_batch,
        "desktop_local": facts.desktop_local,
    }))
}

fn config_get(facts: &GatewayFacts, request: &GatewayRpcRequest) -> Result<Value, DispatchError> {
    let Some(key) = request.params.get("key").and_then(Value::as_str) else {
        return Err(DispatchError::InvalidParams("missing key".to_string()));
    };
    facts
        .config_get
        .iter()
        .find(|fact| fact.key == key)
        .map(|fact| fact.result.clone())
        .ok_or_else(|| DispatchError::InvalidParams(format!("unknown config key: {key}")))
}

fn toolset_row(fact: &ToolsetFact) -> Value {
    json!({
        "name": fact.name,
        "description": fact.description,
        "tool_count": fact.tool_count,
        "enabled": fact.enabled,
        "tools": fact.tools,
    })
}

fn tools_list(facts: &GatewayFacts, _request: &GatewayRpcRequest) -> Result<Value, DispatchError> {
    let toolsets: Vec<Value> = facts.toolsets.iter().map(toolset_row).collect();
    Ok(json!({ "toolsets": toolsets }))
}

fn session_row(fact: &SessionFact) -> Value {
    json!({
        "id": fact.id,
        "resolved_id": fact.resolved_id,
        "title": fact.title,
        "preview": fact.preview,
        "started_at": fact.started_at,
        "message_count": fact.message_count,
        "live_message_count": fact.live_message_count,
        "source": fact.source,
        "_lineage_root_id": fact.lineage_root_id,
    })
}

fn sessions_list(
    facts: &GatewayFacts,
    request: &GatewayRpcRequest,
) -> Result<Value, DispatchError> {
    let include_hidden = request
        .params
        .get("include_hidden")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = request.params.get("limit").and_then(Value::as_u64);
    let mut rows: Vec<&SessionFact> = facts
        .sessions
        .iter()
        .filter(|fact| include_hidden || !fact.hidden)
        .collect();
    if let Some(limit) = limit {
        rows.truncate(limit as usize);
    }
    Ok(json!({
        "sessions": rows.into_iter().map(session_row).collect::<Vec<_>>()
    }))
}

type Handler = fn(&GatewayFacts, &GatewayRpcRequest) -> Result<Value, DispatchError>;

/// The complete boot table. `sessions.list` is a skeleton alias of `session.list`.
const BOOT_METHODS: &[(&str, Handler)] = &[
    (METHOD_PING, ping),
    (METHOD_CONFIG_GET, config_get),
    (METHOD_TOOLS_LIST, tools_list),
    (METHOD_SESSIONS_LIST, sessions_list),
    (METHOD_SESSION_LIST, sessions_list),
    (METHOD_CLIENT_CAPABILITIES, client_capabilities),
    (METHOD_GATEWAY_CAPABILITIES, gateway_capabilities),
    (METHOD_GATEWAY_PING, gateway_ping),
];

/// All method names in the dispatch table, in table order.
pub fn boot_method_names() -> Vec<&'static str> {
    BOOT_METHODS.iter().map(|(name, _)| *name).collect()
}

/// Dispatch one validated request. Unknown methods are a typed `-32601` error.
pub fn dispatch(facts: &GatewayFacts, request: &GatewayRpcRequest) -> DispatchOutcome {
    let handler = BOOT_METHODS
        .iter()
        .find(|(name, _)| *name == request.method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        let error = DispatchError::MethodNotFound(request.method.clone());
        return DispatchOutcome {
            response: error_envelope(&request.id, error.code(), &error.message()),
            error: Some(error),
        };
    };
    match handler(facts, request) {
        Ok(result) => DispatchOutcome {
            response: success_envelope(&request.id, result),
            error: None,
        },
        Err(error) => DispatchOutcome {
            response: error_envelope(&request.id, error.code(), &error.message()),
            error: Some(error),
        },
    }
}

// --------------------------------------------------------------------------- #
// Builder / serve-plan decisions (pure, no socket)
// --------------------------------------------------------------------------- #

/// Facts a caller supplies to decide how the listener would be built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServePlanFacts {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub ticket_required: bool,
    #[serde(default)]
    pub allow_wildcard_bind: bool,
}

/// The pure decision: where to bind, what to advertise, whether a ticket is owed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServePlan {
    pub bind_addr: String,
    pub advertised_host: String,
    pub require_ticket: bool,
    pub subprotocol: String,
}

/// Why a listener must not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeRefusal {
    EmptyHost,
    WildcardBindNotAllowed,
}

/// Loopback hosts recognized by the gateway's rendezvous (`host_rendezvous.py`).
pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "::1" | "localhost" | "ip6-localhost" | "ip6-loopback"
    )
}

fn is_wildcard_host(host: &str) -> bool {
    matches!(host, "0.0.0.0" | "::" | "*" | "")
}

/// A wildcard bind has no usable advertised address; publish loopback instead.
pub fn advertised_host(host: &str) -> &'static str {
    if host.eq_ignore_ascii_case("::1") || host.eq_ignore_ascii_case("ip6-loopback") {
        "::1"
    } else {
        "127.0.0.1"
    }
}

/// Decide the serve plan. A non-loopback bind always requires a ticket: the
/// fallback is fail-closed, never "public and unauthenticated".
pub fn build_serve_plan(facts: &ServePlanFacts) -> Result<ServePlan, ServeRefusal> {
    if facts.host.is_empty() {
        return Err(ServeRefusal::EmptyHost);
    }
    if is_wildcard_host(&facts.host) && !facts.allow_wildcard_bind {
        return Err(ServeRefusal::WildcardBindNotAllowed);
    }
    let require_ticket = facts.ticket_required || !is_loopback_host(&facts.host);
    Ok(ServePlan {
        bind_addr: format!("{}:{}", facts.host, facts.port),
        advertised_host: advertised_host(&facts.host).to_string(),
        require_ticket,
        subprotocol: GATEWAY_WS_PROTOCOL.to_string(),
    })
}

/// The extra subprotocol a client presents after minting a control-socket ticket.
pub fn ticket_subprotocol(ticket: &str) -> String {
    format!("{GATEWAY_WS_TICKET_PREFIX}{ticket}")
}

/// Apply the plan to a parsed upgrade: ticket gate first, then the accept key.
pub fn upgrade_for_plan(
    request: &UpgradeRequest,
    plan: &ServePlan,
) -> Result<AcceptedUpgrade, UpgradeReject> {
    if plan.require_ticket && request.query.ticket.is_none() {
        return Err(UpgradeReject::MissingTicket);
    }
    Ok(AcceptedUpgrade {
        accept_key: sec_websocket_accept(&request.key),
        protocol: plan.subprotocol.clone(),
        echo_protocol: request.subprotocol.is_some(),
    })
}

/// The one-entry convenience path used by callers with no streaming state.
pub fn upgrade_decision(request: &UpgradeRequest, plan: &ServePlan) -> UpgradeDecision {
    match upgrade_for_plan(request, plan) {
        Ok(accepted) => UpgradeDecision::Accept(accepted),
        Err(reject) => UpgradeDecision::Reject(reject),
    }
}
