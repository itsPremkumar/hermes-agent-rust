//! Pure decision core for the RELAY / WS BRIDGE transport (gateway <-> connector).
//!
//! Source of truth, read through `ast` by `migration/gen_gateway_relay_fixtures.py`:
//!   - `gateway/relay/ws_transport.py` — frame dispatch table, upgrade auth, 4401
//!     expired-vs-revoked ladder, fresh-token generation, reconnect backoff,
//!     go-idle/drain ordering, ambiguous reader-exit settlement.
//!   - `gateway/relay/auth.py` — the bearer token shape (`base64url(payload:exp:sig)`).
//!   - `gateway/relay/descriptor.py` — capability negotiation defaults (`LEGACY_OPS`,
//!     max-length clamp, additive ops).
//!   - `gateway/relay/adapter.py` — inbound replay dedupe, admission lanes, per-chat
//!     capability resolution, egress gating, shutdown order.
//!   - `gateway/relay/egress.py` — fail-closed target attestation / delivery routing.
//!   - `tui_gateway/methods_bot_relay.py` — cross-connection deliver refusals.
//!
//! No socket, clock, env, config, timers, credentials or store is read here: every
//! fact is injected so the Python mirror in `migration/` can replay the same cases.
//! The relay response codec already lives in `hermes_providers::relay` and is NOT
//! duplicated here. This module never emits a token or a secret: the bearer input is
//! reduced to shape/payload/expiry facts and is never copied into a verdict.
//!
//! PARTIAL: HMAC signature verification, the connector's edge authorization, the
//! Discord command-manifest hello enrichment, and all asyncio task lifecycle stay
//! Python-owned; only the pure decisions over wire-representable facts are ported.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Pinned Python defaults.
// ---------------------------------------------------------------------------

/// `gateway/relay/ws_transport.py::_RELAY_UNAUTHORIZED_CLOSE_CODE`.
pub const UNAUTHORIZED_CLOSE_CODE: u64 = 4401;
/// `gateway/relay/ws_transport.py::_RELAY_EXPIRED_CLOSE_REASON`.
pub const EXPIRED_CLOSE_REASON: &str = "expired";
/// `gateway/relay/auth.py::_DEFAULT_UPGRADE_TTL_SECONDS`.
pub const DEFAULT_UPGRADE_TTL_SECONDS: u64 = 300;
/// `gateway/relay/descriptor.py::CONTRACT_VERSION`.
pub const CONTRACT_VERSION: u64 = 1;
/// `gateway/relay/descriptor.py::CapabilityDescriptor.LEGACY_OPS`.
pub const LEGACY_OPS: [&str; 4] = ["send", "edit", "typing", "follow_up"];
/// `CapabilityDescriptor.from_json`'s clamp for non-positive/garbage lengths.
pub const DEFAULT_MAX_MESSAGE_LENGTH: u64 = 4096;
/// `gateway/relay/adapter.py::RelayAdapter._SEEN_INBOUND_MAX`.
pub const SEEN_INBOUND_MAX: usize = 512;
/// Seconds; `ws_transport.py` constants, kept as whole-second facts.
pub const HANDSHAKE_TIMEOUT_S: u64 = 30;
pub const OUTBOUND_TIMEOUT_S: u64 = 30;
pub const TEARDOWN_AWAIT_TIMEOUT_S: u64 = 1;
pub const DISCONNECT_DRAIN_GRACE_S: u64 = 5;
pub const GO_IDLE_ON_DISCONNECT_TIMEOUT_S: u64 = 2;
pub const REDIAL_HOLD_MAX_S: u64 = 60;
/// Connector->gateway frame types with a registered handler.
pub const FRAME_HANDLER_TYPES: [&str; 6] = [
    "descriptor",
    "inbound",
    "going_idle_ack",
    "outbound_result",
    "interrupt_inbound",
    "passthrough_forward",
];
/// Gateway->connector frame types echoed on the socket; `_handle_frame` ignores them.
pub const ECHOED_FRAME_TYPES: [&str; 5] = [
    "hello",
    "outbound",
    "interrupt",
    "inbound_ack",
    "going_idle",
];
/// `gateway/relay/adapter.py::_PERMANENT_REFUSALS`.
pub const PERMANENT_REFUSALS: [&str; 5] = [
    "permission_denied",
    "invalid_params",
    "admission_conflict",
    "profile_mismatch",
    "not_found",
];
/// `ws_transport.py::_AMBIGUOUS_ON_READER_EXIT_OPS`.
pub const AMBIGUOUS_READER_EXIT_OPS: [&str; 1] = ["send_media"];
/// `tui_gateway/methods_bot_relay.py::TURN_MAX_ATTEMPTS`.
pub const BOT_RELAY_TURN_MAX_ATTEMPTS: u64 = 2;

// ---------------------------------------------------------------------------
// Total JSON / string helpers.
// ---------------------------------------------------------------------------

fn trim_lower(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

fn string_set(values: &[String]) -> std::collections::BTreeSet<String> {
    values.iter().cloned().collect()
}

fn field_string(raw: &Value, key: &str, default: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

// ---------------------------------------------------------------------------
// 1. Frame classification and routing (`ws_transport.py::_handle_frame`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameKind {
    Descriptor,
    Inbound,
    GoingIdleAck,
    OutboundResult,
    InterruptInbound,
    PassthroughForward,
    IgnoredEcho,
    IgnoredUnknown,
    #[default]
    Malformed,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameFacts {
    /// An already-decoded frame; a non-object or a missing string `type` is malformed.
    pub frame: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FrameVerdict {
    pub kind: FrameKind,
    pub handler: String,
    pub routed: bool,
}

fn handler_for(kind: FrameKind) -> &'static str {
    match kind {
        FrameKind::Descriptor => "_on_descriptor",
        FrameKind::Inbound => "_on_inbound",
        FrameKind::GoingIdleAck => "_on_going_idle_ack",
        FrameKind::OutboundResult => "_on_outbound_result",
        FrameKind::InterruptInbound => "_on_interrupt_inbound",
        FrameKind::PassthroughForward => "_on_passthrough_forward",
        FrameKind::IgnoredEcho | FrameKind::IgnoredUnknown | FrameKind::Malformed => "",
    }
}

/// Classify one decoded frame by its `type`. Unknown strings are ignored (the
/// Python handler table lookup returns None); non-objects and non-string types
/// are refused as malformed instead of raising into the reader loop.
pub fn classify_frame(facts: &FrameFacts) -> FrameVerdict {
    let Some(obj) = facts.frame.as_object() else {
        return FrameVerdict {
            kind: FrameKind::Malformed,
            handler: String::new(),
            routed: false,
        };
    };
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return FrameVerdict {
            kind: FrameKind::Malformed,
            handler: String::new(),
            routed: false,
        };
    };
    let kind = match kind {
        "descriptor" => FrameKind::Descriptor,
        "inbound" => FrameKind::Inbound,
        "going_idle_ack" => FrameKind::GoingIdleAck,
        "outbound_result" => FrameKind::OutboundResult,
        "interrupt_inbound" => FrameKind::InterruptInbound,
        "passthrough_forward" => FrameKind::PassthroughForward,
        other if ECHOED_FRAME_TYPES.contains(&other) => FrameKind::IgnoredEcho,
        _ => FrameKind::IgnoredUnknown,
    };
    FrameVerdict {
        kind,
        handler: handler_for(kind).to_string(),
        routed: kind != FrameKind::IgnoredEcho
            && kind != FrameKind::IgnoredUnknown
            && kind != FrameKind::Malformed,
    }
}

// ---------------------------------------------------------------------------
// 2. Upgrade token verification facts (`auth.py::make_token` / connector shape).
// ---------------------------------------------------------------------------

/// The bearer string is an INPUT only. It is never copied into `TokenVerdict`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenFacts {
    pub token: String,
    /// Injected `time.time()`; the clock is never read here.
    pub now: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TokenVerdict {
    pub well_formed: bool,
    /// The gateway_id the connector peeks to index its rotation list, if readable.
    pub payload: String,
    pub exp: u64,
    /// `exp == 0` means "never"; a token is expired only when `now >= exp > 0`.
    pub expired: bool,
    /// 64 lowercase hex chars — the shape of HMAC-SHA256 hexdigest.
    pub signature_shape_ok: bool,
}

/// Minimal unpadded base64url decoder. A bad alphabet or truncated tail refuses
/// the shape; no secret is needed and no HMAC is computed here.
fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len().saturating_mul(3) / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for c in s.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits).wrapping_sub(1);
        }
    }
    Some(out)
}

fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reduce one bearer to verification facts. `payload:exp:sig` is decoded from
/// `base64url`; the signature is only shape-checked, never emitted or verified.
pub fn verify_token_shape(facts: &TokenFacts) -> TokenVerdict {
    let raw = facts
        .token
        .strip_prefix("Bearer ")
        .unwrap_or(&facts.token)
        .trim();
    let mut verdict = TokenVerdict {
        well_formed: false,
        payload: String::new(),
        exp: 0,
        expired: false,
        signature_shape_ok: false,
    };
    let Some(bytes) = b64url_decode(raw) else {
        return verdict;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return verdict;
    };
    let mut parts = text.splitn(3, ':');
    let (Some(payload), Some(exp), Some(sig)) = (parts.next(), parts.next(), parts.next()) else {
        return verdict;
    };
    if payload.is_empty() || sig.is_empty() {
        return verdict;
    }
    let Ok(exp) = exp.parse::<u64>() else {
        return verdict;
    };
    verdict.well_formed = true;
    verdict.payload = payload.to_string();
    verdict.exp = exp;
    verdict.expired = exp > 0 && facts.now >= exp;
    verdict.signature_shape_ok = is_lower_hex64(sig);
    verdict
}

// ---------------------------------------------------------------------------
// 3. Auth close ladder and fresh-token generation (`ws_transport.py`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthAction {
    IntentionalClose,
    NonAuthClose,
    ExpiredToken,
    FreshTokenRefused,
    ProvisionalFreshTokenRetry,
    ColdStartRetryable,
    SupervisorReconnect,
    #[default]
    NoReconnect,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthCloseFacts {
    pub close_code: Option<u64>,
    pub close_reason: String,
    pub handshake_succeeded: bool,
    pub generation: u64,
    pub auth_retry_generation: Option<u64>,
    pub auth_retry_pending: bool,
    pub closing: bool,
    pub dialer_running: bool,
    pub reconnect: bool,
    pub already_revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthCloseVerdict {
    pub action: AuthAction,
    pub revoked: bool,
    pub fresh_token_retry: bool,
    pub supervisor: bool,
    pub retry_pending: bool,
}

/// Mirror of `_read_loop`'s close handling. A post-handshake 4401 is provisionally
/// an expired token (one immediate fresh-token re-dial); only a 4401 on the marked
/// retry generation latches revocation. `reason == "expired"` is never a revocation.
pub fn auth_close_verdict(facts: &AuthCloseFacts) -> AuthCloseVerdict {
    let may_supervise = facts.reconnect && !facts.already_revoked && !facts.dialer_running;
    let plain = AuthCloseVerdict {
        action: AuthAction::NoReconnect,
        revoked: facts.already_revoked,
        fresh_token_retry: false,
        supervisor: false,
        retry_pending: facts.auth_retry_pending,
    };
    if facts.closing {
        return AuthCloseVerdict {
            action: AuthAction::IntentionalClose,
            ..plain
        };
    }
    if facts.close_code == Some(UNAUTHORIZED_CLOSE_CODE) {
        if !facts.handshake_succeeded {
            return AuthCloseVerdict {
                action: AuthAction::ColdStartRetryable,
                revoked: false,
                fresh_token_retry: false,
                supervisor: may_supervise,
                retry_pending: facts.auth_retry_pending,
            };
        }
        if trim_lower(&facts.close_reason) == EXPIRED_CLOSE_REASON {
            return AuthCloseVerdict {
                action: AuthAction::ExpiredToken,
                revoked: false,
                fresh_token_retry: false,
                supervisor: may_supervise,
                retry_pending: facts.auth_retry_pending,
            };
        }
        if facts.auth_retry_generation == Some(facts.generation) {
            return AuthCloseVerdict {
                action: AuthAction::FreshTokenRefused,
                revoked: true,
                fresh_token_retry: false,
                supervisor: false,
                retry_pending: false,
            };
        }
        return AuthCloseVerdict {
            action: AuthAction::ProvisionalFreshTokenRetry,
            revoked: false,
            fresh_token_retry: !facts.dialer_running,
            supervisor: false,
            retry_pending: !facts.dialer_running,
        };
    }
    if may_supervise {
        AuthCloseVerdict {
            action: AuthAction::SupervisorReconnect,
            ..plain
        }
    } else {
        AuthCloseVerdict {
            action: AuthAction::NonAuthClose,
            ..plain
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthDialFacts {
    pub generation: u64,
    pub retry_pending: bool,
    pub auth_retry_generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthDialVerdict {
    /// The generation whose upgrade ACCEPTED a freshly minted token; a later 4401
    /// on this generation is the second strike.
    pub auth_retry_generation: Option<u64>,
    pub retry_pending: bool,
}

/// `_dial_and_start`: consume the pending marker only on an accepted upgrade, so a
/// network failure leaves it for the dial that actually reaches an auth outcome.
pub fn mark_fresh_token_dial(facts: &AuthDialFacts) -> AuthDialVerdict {
    if facts.retry_pending {
        AuthDialVerdict {
            auth_retry_generation: Some(facts.generation),
            retry_pending: false,
        }
    } else {
        AuthDialVerdict {
            auth_retry_generation: facts.auth_retry_generation,
            retry_pending: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthUpgradeFacts {
    pub close_code: Option<u64>,
    pub close_reason: String,
    pub retry_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthUpgradeVerdict {
    pub latched: bool,
    pub revoked: bool,
    pub retry_pending: bool,
}

/// `_latch_if_fresh_token_refused`: a 4401 at the UPGRADE surfaces as the dial
/// exception. "expired" consumes the marker without latching; any other reason on
/// a pending retry is the second strike; non-auth failures leave the marker set.
pub fn auth_upgrade_verdict(facts: &AuthUpgradeFacts) -> AuthUpgradeVerdict {
    if !facts.retry_pending || facts.close_code != Some(UNAUTHORIZED_CLOSE_CODE) {
        return AuthUpgradeVerdict {
            latched: false,
            revoked: false,
            retry_pending: facts.retry_pending,
        };
    }
    if trim_lower(&facts.close_reason) == EXPIRED_CLOSE_REASON {
        return AuthUpgradeVerdict {
            latched: false,
            revoked: false,
            retry_pending: false,
        };
    }
    AuthUpgradeVerdict {
        latched: true,
        revoked: true,
        retry_pending: false,
    }
}

// ---------------------------------------------------------------------------
// 4. Capability negotiation (`descriptor.py` / `adapter.py`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Identity {
    pub platform: String,
    pub bot_id: String,
}

/// `CapabilityDescriptor.from_json`: unknown keys dropped, missing keys default,
/// a non-positive/garbage length becomes 4096, and `supported_ops` keeps only
/// non-empty strings (or () for a legacy connector).
pub fn normalize_descriptor(raw: &Value) -> Value {
    let max_message_length = raw
        .get("max_message_length")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .map(|n| n as u64)
        .unwrap_or(DEFAULT_MAX_MESSAGE_LENGTH);
    let supported_ops: Vec<Value> = match raw.get("supported_ops") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|op| !op.is_empty())
            .map(|op| json!(op))
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Map::new();
    out.insert(
        "contract_version".to_string(),
        json!(
            raw.get("contract_version")
                .and_then(Value::as_u64)
                .unwrap_or(CONTRACT_VERSION)
        ),
    );
    out.insert(
        "platform".to_string(),
        json!(field_string(raw, "platform", "")),
    );
    out.insert("label".to_string(), json!(field_string(raw, "label", "")));
    out.insert("max_message_length".to_string(), json!(max_message_length));
    out.insert(
        "supports_draft_streaming".to_string(),
        json!(
            raw.get("supports_draft_streaming")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert(
        "supports_edit".to_string(),
        json!(
            raw.get("supports_edit")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert(
        "supports_threads".to_string(),
        json!(
            raw.get("supports_threads")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert(
        "markdown_dialect".to_string(),
        json!(field_string(raw, "markdown_dialect", "")),
    );
    let len_unit = field_string(raw, "len_unit", "chars");
    out.insert("len_unit".to_string(), json!(len_unit.clone()));
    out.insert(
        "emoji".to_string(),
        json!(field_string(raw, "emoji", "\u{1f50c}")),
    );
    out.insert(
        "platform_hint".to_string(),
        json!(field_string(raw, "platform_hint", "")),
    );
    out.insert(
        "pii_safe".to_string(),
        json!(
            raw.get("pii_safe")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert(
        "supports_context".to_string(),
        json!(
            raw.get("supports_context")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert(
        "supports_inchannel_continuable".to_string(),
        json!(
            raw.get("supports_inchannel_continuable")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert(
        "supports_block_formatting".to_string(),
        json!(
            raw.get("supports_block_formatting")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    out.insert("supported_ops".to_string(), Value::Array(supported_ops));
    Value::Object(out)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapabilityFacts {
    pub descriptor: Value,
    pub op: String,
    /// True when this is the first descriptor of the current dial generation.
    pub first: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CapabilityVerdict {
    pub platform: String,
    pub contract_version: u64,
    pub len_unit: String,
    pub max_message_length: u64,
    pub supports_op: bool,
    /// A NEW op never fails open: "draft" needs an explicit advertisement.
    pub supports_draft: bool,
    /// Same no-fail-open rule as "draft" (`supports_native_task_cards`).
    pub supports_task_card: bool,
    /// `stream_is_message_for_chat`: the fronted platform decides seal semantics.
    pub stream_is_message: bool,
    /// Later descriptors of one generation only populate the per-platform map.
    pub becomes_default: bool,
}

/// Resolve one advertised capability. `supports_op` falls back to LEGACY_OPS only
/// for ops that predate the field; new ops require explicit advertisement.
pub fn capability_verdict(facts: &CapabilityFacts) -> CapabilityVerdict {
    let desc = normalize_descriptor(&facts.descriptor);
    let ops: Vec<String> = desc["supported_ops"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let advertised = if ops.is_empty() {
        LEGACY_OPS
            .iter()
            .map(|op| (*op).to_string())
            .collect::<Vec<_>>()
    } else {
        ops.clone()
    };
    let platform = field_string(&desc, "platform", "");
    CapabilityVerdict {
        stream_is_message: trim_lower(&platform) == "slack",
        platform,
        contract_version: desc["contract_version"]
            .as_u64()
            .unwrap_or(CONTRACT_VERSION),
        len_unit: field_string(&desc, "len_unit", "chars"),
        max_message_length: desc["max_message_length"]
            .as_u64()
            .unwrap_or(DEFAULT_MAX_MESSAGE_LENGTH),
        supports_op: advertised.iter().any(|op| op == &facts.op),
        supports_draft: desc["supports_draft_streaming"].as_bool().unwrap_or(false)
            && ops.iter().any(|op| op == "draft"),
        supports_task_card: ops.iter().any(|op| op == "task_card"),
        becomes_default: facts.first,
    }
}

/// One `hello` per fronted identity, in declaration order (the first is the
/// session default). Discord's `command_manifest` enrichment is Python-owned.
pub fn hello_frames(identities: &[Identity]) -> Vec<Value> {
    identities
        .iter()
        .map(|identity| {
            json!({"type": "hello", "platform": identity.platform, "botId": identity.bot_id})
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 5. Replay dedupe and ordering (`adapter.py::_on_inbound`, `inbound_admission.py`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngressAction {
    #[default]
    Admit,
    DropReplay,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngressFacts {
    pub message_id: String,
    pub chat_id: String,
    /// Underlying platform VALUE (enum or string spellings already normalized).
    pub platform: String,
    /// Native admission lanes bypass the replay ledger.
    pub native: bool,
    /// Previously seen keys in insertion (FIFO) order.
    pub seen: Vec<String>,
    /// 0 means Python `_SEEN_INBOUND_MAX`.
    pub cap: usize,
    /// A teardown cancellation rolls the claim back so the connector replays it.
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IngressVerdict {
    pub action: IngressAction,
    /// Empty when the event has no stable identity and therefore never dedupes.
    pub key: String,
    pub seen_after: Vec<String>,
    pub evicted: usize,
}

/// Stable replay identity is `(platform, chat, message_id)`. An event without a
/// platform message id fails OPEN (a dropped real message is worse than a rerun).
pub fn ingress_dedupe(facts: &IngressFacts) -> IngressVerdict {
    let key = if facts.native
        || facts.message_id.is_empty()
        || facts.chat_id.is_empty()
        || facts.platform.is_empty()
    {
        String::new()
    } else {
        format!("{}:{}:{}", facts.platform, facts.chat_id, facts.message_id)
    };
    let mut seen = facts.seen.clone();
    if key.is_empty() {
        return IngressVerdict {
            action: IngressAction::Admit,
            key,
            seen_after: seen,
            evicted: 0,
        };
    }
    if facts.cancelled {
        seen.retain(|item| item != &key);
        return IngressVerdict {
            action: IngressAction::Admit,
            key,
            seen_after: seen,
            evicted: 0,
        };
    }
    if seen.iter().any(|item| item == &key) {
        return IngressVerdict {
            action: IngressAction::DropReplay,
            key,
            seen_after: seen,
            evicted: 0,
        };
    }
    seen.push(key.clone());
    let cap = if facts.cap == 0 {
        SEEN_INBOUND_MAX
    } else {
        facts.cap
    };
    let mut evicted = 0;
    while seen.len() > cap {
        seen.remove(0);
        evicted += 1;
    }
    IngressVerdict {
        action: IngressAction::Admit,
        key,
        seen_after: seen,
        evicted,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionOutcome {
    #[default]
    Committed,
    PermanentRefusal,
    Parked,
    TransientFailure,
    Cancelled,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AckFacts {
    /// Opaque replay cursor; empty means a live frame with no buffer position.
    pub buffer_id: String,
    pub admission: AdmissionOutcome,
    /// `gateway/relay/adapter.py::_PERMANENT_REFUSALS`, injected.
    pub permanent_refusals: Vec<String>,
    pub refusal_reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckDecision {
    SendAck,
    WithholdAck,
    NoAck,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AckVerdict {
    pub decision: AckDecision,
    /// The connector advances its buffer cursor only on a sent ACK.
    pub cursor_advance: bool,
}

/// ACK gating for a replayed buffered frame. A permanent refusal and a parked
/// target are ACKed (a replay cannot change them, and withholding stalls the
/// connector's ordered, ack-gated drain); transient failures and cancellations
/// withhold the ACK so the frame is redelivered.
pub fn ack_decision(facts: &AckFacts) -> AckVerdict {
    if facts.buffer_id.is_empty() {
        return AckVerdict {
            decision: AckDecision::NoAck,
            cursor_advance: false,
        };
    }
    let send = match facts.admission {
        AdmissionOutcome::Committed | AdmissionOutcome::Parked => true,
        AdmissionOutcome::PermanentRefusal => {
            string_set(&facts.permanent_refusals).contains(&trim_lower(&facts.refusal_reason))
        }
        AdmissionOutcome::TransientFailure | AdmissionOutcome::Cancelled => false,
    };
    AckVerdict {
        decision: if send {
            AckDecision::SendAck
        } else {
            AckDecision::WithholdAck
        },
        cursor_advance: send,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorFacts {
    pub last_acked_seq: u64,
    /// Buffer sequence numbers in arrival order (may repeat / arrive out of order).
    pub sequences: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CursorVerdict {
    /// Deduplicated, ascending, strictly-newer cursor positions to ACK.
    pub ack_sequences: Vec<u64>,
    /// Monotonic resume cursor after those ACKs.
    pub cursor: u64,
}

/// Deterministic resume-cursor projection: first-wins duplicates, ascending order,
/// nothing at or below the already-acked watermark.
pub fn replay_cursor(facts: &CursorFacts) -> CursorVerdict {
    let unique: std::collections::BTreeSet<u64> = facts
        .sequences
        .iter()
        .copied()
        .filter(|seq| *seq > facts.last_acked_seq)
        .collect();
    let ack_sequences: Vec<u64> = unique.iter().copied().collect();
    let cursor = unique
        .iter()
        .next_back()
        .copied()
        .unwrap_or(facts.last_acked_seq);
    CursorVerdict {
        ack_sequences,
        cursor: cursor.max(facts.last_acked_seq),
    }
}

// ---------------------------------------------------------------------------
// 6. Rate-limit / reconnect backoff verdicts (`ws_transport.py`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackoffFacts {
    /// Failure count; 0 is the first scheduled re-dial.
    pub attempt: u32,
    /// 0 means Python's 1.0s `reconnect_backoff_s` (millisecond projection).
    pub base_ms: u64,
    /// 0 means Python's 30.0s `reconnect_max_backoff_s`.
    pub max_ms: u64,
    pub dormant: bool,
    /// 0 means Python's 1.0s `_dormant_redial_s`.
    pub dormant_ms: u64,
    pub held: bool,
    pub hold_elapsed_ms: u64,
    /// 0 means Python's `REDIAL_HOLD_MAX_S` (60.0s).
    pub hold_max_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackoffVerdict {
    pub delay_ms: u64,
    pub next_attempt: u32,
    pub capped: bool,
    /// A brokered suspend keeps the supervisor parked until release or the cap.
    pub hold: bool,
}

/// Capped exponential re-dial. `go_dormant` starts from the dormant cadence and a
/// successful dial clears it; the hold is bounded so a lost suspend still reconnects.
pub fn backoff_verdict(facts: &BackoffFacts) -> BackoffVerdict {
    let base = if facts.dormant {
        if facts.dormant_ms == 0 {
            1_000
        } else {
            facts.dormant_ms
        }
    } else if facts.base_ms == 0 {
        1_000
    } else {
        facts.base_ms
    };
    let max = if facts.max_ms == 0 {
        30_000
    } else {
        facts.max_ms
    };
    let shifted = base.checked_shl(facts.attempt).unwrap_or(u64::MAX);
    let delay_ms = shifted.min(max);
    let hold_max = if facts.hold_max_ms == 0 {
        REDIAL_HOLD_MAX_S * 1_000
    } else {
        facts.hold_max_ms
    };
    BackoffVerdict {
        delay_ms,
        next_attempt: facts.attempt.saturating_add(1),
        capped: delay_ms == max,
        hold: facts.held && facts.hold_elapsed_ms < hold_max,
    }
}

// ---------------------------------------------------------------------------
// 7. Fan-out target resolution (`egress.py` / `ws_transport.py::_bot_id_for`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetDecision {
    #[default]
    Send,
    Refuse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    RouteUnknown,
    UnattestedTarget,
    UnattestedThread,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetFacts {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: String,
    /// The `platform:botId` identities hello'd on this socket, in order.
    pub identities: Vec<Identity>,
    /// Platforms the connected relay adapter fronts.
    pub fronted: Vec<String>,
    /// Platforms with a live native adapter in this process (which wins).
    pub native_platforms: Vec<String>,
    /// Chat ids and `chat:thread` origins this gateway can prove.
    pub attested: Vec<String>,
    /// A routing discovery fault — must fail closed, never "not relay-routed".
    pub route_unknown: bool,
    /// Telegram `@handle` deferred to the connector's egress floor.
    pub unresolved_telegram_handle: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TargetVerdict {
    pub decision: TargetDecision,
    pub reason: Option<RefusalReason>,
    /// Empty for a native send or a refusal — never a wrong-credential bot id.
    pub bot_id: String,
    pub routed: bool,
}

fn refuse(reason: RefusalReason) -> TargetVerdict {
    TargetVerdict {
        decision: TargetDecision::Refuse,
        reason: Some(reason),
        bot_id: String::new(),
        routed: false,
    }
}

/// Resolve one outbound destination. A relay frame must carry the bot id hello'd
/// for THAT platform; a platform we do not front refuses rather than borrowing the
/// session default bot. Routing faults and unattested destinations fail closed.
pub fn resolve_target(facts: &TargetFacts) -> TargetVerdict {
    let name = trim_lower(&facts.platform);
    if name.is_empty() || facts.route_unknown {
        return refuse(RefusalReason::RouteUnknown);
    }
    let fronted = string_set(
        &facts
            .fronted
            .iter()
            .map(|value| trim_lower(value))
            .collect::<Vec<_>>(),
    );
    let natives = string_set(
        &facts
            .native_platforms
            .iter()
            .map(|value| trim_lower(value))
            .collect::<Vec<_>>(),
    );
    let routed = name == "relay" || (fronted.contains(&name) && !natives.contains(&name));
    if !routed {
        return TargetVerdict {
            decision: TargetDecision::Send,
            reason: None,
            bot_id: String::new(),
            routed: false,
        };
    }
    let Some(bot_id) = facts
        .identities
        .iter()
        .find(|identity| trim_lower(&identity.platform) == name)
        .map(|identity| identity.bot_id.clone())
        .filter(|id| !id.is_empty())
    else {
        return refuse(RefusalReason::RouteUnknown);
    };
    let target = facts.chat_id.trim();
    if target.is_empty() {
        return TargetVerdict {
            decision: TargetDecision::Send,
            reason: None,
            bot_id,
            routed: true,
        };
    }
    let attested = string_set(&facts.attested);
    if !attested.contains(target)
        && !(name == "telegram" && target.starts_with('@') && facts.unresolved_telegram_handle)
    {
        return refuse(RefusalReason::UnattestedTarget);
    }
    let thread = facts.thread_id.trim();
    if !thread.is_empty()
        && thread != target
        && !attested.contains(&format!("{}:{}", target, thread))
    {
        return refuse(RefusalReason::UnattestedThread);
    }
    TargetVerdict {
        decision: TargetDecision::Send,
        reason: None,
        bot_id,
        routed: true,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryVerdict {
    /// The bot that received the event answers it.
    Receiving,
    /// Restored lane: the unique owner of `(platform, runtime_profile)`.
    Owner,
    /// Restored relay lane fronting that platform; never the default bot.
    FrontingRelay,
    #[default]
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeliveryFacts {
    pub platform: String,
    /// Live receiving adapter, when the source still has transport provenance.
    pub intake_adapter: Option<String>,
    /// Unique owning adapter for `(platform, runtime_profile)` on restored rows.
    pub owner_adapter: Option<String>,
    pub restored: bool,
    pub fronting_relay_adapter: Option<String>,
    pub fronting_relay_platforms: Vec<String>,
}

/// Intake vs delivery resolution from `gateway/AGENTS.md` § Profile scope. A source
/// with no live provenance never falls back to the default bot; transport_profile
/// differing from runtime_profile is normal and is NOT itself a gate.
pub fn resolve_delivery(facts: &DeliveryFacts) -> DeliveryVerdict {
    if let Some(adapter) = &facts.intake_adapter {
        if !adapter.is_empty() {
            return DeliveryVerdict::Receiving;
        }
    }
    if facts.restored {
        if let Some(adapter) = &facts.owner_adapter {
            if !adapter.is_empty() {
                return DeliveryVerdict::Owner;
            }
        }
        let name = trim_lower(&facts.platform);
        if let Some(relay) = &facts.fronting_relay_adapter {
            if !relay.is_empty()
                && facts
                    .fronting_relay_platforms
                    .iter()
                    .any(|value| trim_lower(value) == name)
            {
                return DeliveryVerdict::FrontingRelay;
            }
        }
    }
    DeliveryVerdict::Unavailable
}

// ---------------------------------------------------------------------------
// 8. Shutdown / drain ordering and outbound settlement.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownStep {
    CancelRevocationMonitor,
    GoIdle,
    DrainPending,
    CancelSupervisor,
    CancelReader,
    CloseSocket,
    FailPending,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShutdownFacts {
    /// Runner's remaining adapter-disconnect budget, in milliseconds.
    pub budget_ms: u64,
    /// Already spent on monitor teardown + go_idle before transport.disconnect.
    pub elapsed_ms: u64,
    pub monitor_present: bool,
    pub go_idle_available: bool,
    /// 0 means Python `_RELAY_GO_IDLE_ON_DISCONNECT_TIMEOUT_S` (2.0s).
    pub go_idle_timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShutdownVerdict {
    pub drain_grace_ms: u64,
    pub go_idle_attempt: bool,
    pub steps: Vec<ShutdownStep>,
    /// Always last, in a `finally`, so no waiter outlives its outbound timeout.
    pub fail_pending: bool,
}

/// Teardown order and budget apportionment. Three sequential 1s teardown awaits
/// plus a 0.5s margin are reserved before drain; `go_idle` runs before the socket
/// closes so inbound during the flip is buffered rather than lost.
pub fn shutdown_plan(facts: &ShutdownFacts) -> ShutdownVerdict {
    let remaining = facts.budget_ms.saturating_sub(facts.elapsed_ms);
    let reserved = TEARDOWN_AWAIT_TIMEOUT_S * 1_000 * 3 + 500;
    let grace = DISCONNECT_DRAIN_GRACE_S
        .saturating_mul(1_000)
        .min(remaining.saturating_sub(reserved));
    let idle_timeout = if facts.go_idle_timeout_ms == 0 {
        GO_IDLE_ON_DISCONNECT_TIMEOUT_S * 1_000
    } else {
        facts.go_idle_timeout_ms
    };
    let go_idle_attempt = facts.go_idle_available && idle_timeout > 0 && remaining > 0;
    let mut steps = Vec::new();
    if facts.monitor_present {
        steps.push(ShutdownStep::CancelRevocationMonitor);
    }
    if go_idle_attempt {
        steps.push(ShutdownStep::GoIdle);
    }
    if grace > 0 {
        steps.push(ShutdownStep::DrainPending);
    }
    steps.push(ShutdownStep::CancelSupervisor);
    steps.push(ShutdownStep::CancelReader);
    steps.push(ShutdownStep::CloseSocket);
    steps.push(ShutdownStep::FailPending);
    ShutdownVerdict {
        drain_grace_ms: grace,
        go_idle_attempt,
        steps,
        fail_pending: true,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettleFacts {
    pub op: String,
    /// Set only when `_send` returned; a write failure is definite non-delivery.
    pub frame_sent: bool,
    pub timed_out: bool,
    pub reader_exit: bool,
    pub closed: bool,
    pub not_connected: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SettleVerdict {
    pub success: bool,
    pub error: String,
    /// A lost ack means the frame MAY have been applied: never an authorization refusal.
    pub ambiguous: bool,
}

/// Reader-exit / timeout settlement of a pending outbound. Only `send_media` is
/// "possibly delivered" on reader exit; every other op is a definite loss.
pub fn settle_outbound(facts: &SettleFacts) -> SettleVerdict {
    if facts.closed {
        return SettleVerdict {
            success: false,
            error: "relay transport closed".to_string(),
            ambiguous: false,
        };
    }
    if facts.not_connected {
        return SettleVerdict {
            success: false,
            error: "relay transport not connected".to_string(),
            ambiguous: false,
        };
    }
    if facts.timed_out {
        return SettleVerdict {
            success: false,
            error: "relay outbound timed out".to_string(),
            ambiguous: true,
        };
    }
    if facts.reader_exit {
        return SettleVerdict {
            success: false,
            error: "relay transport connection lost".to_string(),
            ambiguous: AMBIGUOUS_READER_EXIT_OPS.contains(&facts.op.as_str()),
        };
    }
    SettleVerdict {
        success: false,
        error: "relay send failed".to_string(),
        ambiguous: facts.frame_sent,
    }
}

// ---------------------------------------------------------------------------
// 9. Fail-closed profile / generation gate.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateRefusal {
    UnboundProfile,
    UnknownProfile,
    ProfileMismatch,
    StaleGeneration,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileGateFacts {
    /// Connector-stamped `source.profile` / explicitly routed target.
    pub profile: String,
    /// Profile bound by the active scope; empty under multiplex is a fault.
    pub bound_profile: String,
    pub served_profiles: Vec<String>,
    pub generation: u64,
    /// 0 means "generation tracking unavailable" (no stale check).
    pub current_generation: u64,
    pub multiplex: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileGateVerdict {
    pub admitted: bool,
    pub reason: Option<GateRefusal>,
}

fn gate_refusal(reason: GateRefusal) -> ProfileGateVerdict {
    ProfileGateVerdict {
        admitted: false,
        reason: Some(reason),
    }
}

/// An unbound or foreign profile and a stale dial/identity generation are refused.
/// A transport_profile that merely differs from runtime_profile is normal and is
/// deliberately NOT refused here.
pub fn profile_gate(facts: &ProfileGateFacts) -> ProfileGateVerdict {
    let profile = trim_lower(&facts.profile);
    let bound = trim_lower(&facts.bound_profile);
    if facts.multiplex && (profile.is_empty() || bound.is_empty()) {
        return gate_refusal(GateRefusal::UnboundProfile);
    }
    if !bound.is_empty() && !profile.is_empty() && profile != bound {
        return gate_refusal(GateRefusal::ProfileMismatch);
    }
    if !profile.is_empty()
        && !string_set(
            &facts
                .served_profiles
                .iter()
                .map(|value| trim_lower(value))
                .collect::<Vec<_>>(),
        )
        .contains(&profile)
    {
        return gate_refusal(GateRefusal::UnknownProfile);
    }
    if facts.current_generation > 0 && facts.generation != facts.current_generation {
        return gate_refusal(GateRefusal::StaleGeneration);
    }
    ProfileGateVerdict {
        admitted: true,
        reason: None,
    }
}

// ---------------------------------------------------------------------------
// 10. Bot-relay cross-connection deliver (`tui_gateway/methods_bot_relay.py`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRelayAction {
    #[default]
    Deliver,
    InvalidParams,
    UnknownProfile,
    RuntimeUnavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotRelayFacts {
    /// 32-64 lowercase hex characters (`tools/bot_live_delivery.py::_delivery_id`).
    pub id: String,
    /// Handle matching `^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`.
    pub profile: String,
    pub known_profiles: Vec<String>,
    pub runtime_available: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BotRelayVerdict {
    pub action: BotRelayAction,
    /// Python RPC error code; 0 on success.
    pub error_code: u64,
    pub reason: String,
}

fn valid_hex_id(value: &str) -> bool {
    let len = value.len();
    (32..=64).contains(&len)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_handle(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

/// Typed refusal of a legacy cross-connection deliver. Sender fields are not
/// trusted; every way the target authority can be unreachable collapses to one
/// typed `runtime_unavailable` refusal the sender retries on.
pub fn bot_relay_deliver(facts: &BotRelayFacts) -> BotRelayVerdict {
    if !valid_hex_id(&facts.id) || !valid_handle(&facts.profile) {
        return BotRelayVerdict {
            action: BotRelayAction::InvalidParams,
            error_code: 4090,
            reason: "invalid_params".to_string(),
        };
    }
    let roster = string_set(&facts.known_profiles);
    let resolved = trim_lower(&facts.profile);
    if !roster.contains(&resolved) {
        return BotRelayVerdict {
            action: BotRelayAction::UnknownProfile,
            error_code: 4092,
            reason: "unknown_profile".to_string(),
        };
    }
    if !facts.runtime_available {
        return BotRelayVerdict {
            action: BotRelayAction::RuntimeUnavailable,
            error_code: 5094,
            reason: "runtime_unavailable".to_string(),
        };
    }
    BotRelayVerdict {
        action: BotRelayAction::Deliver,
        error_code: 0,
        reason: String::new(),
    }
}

// ---------------------------------------------------------------------------
// Unit tests (fixture parity lives in tests/gateway_relay_parity.rs).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_dispatch_table_is_total() {
        let verdict = classify_frame(&FrameFacts {
            frame: json!({"type": "inbound"}),
        });
        assert_eq!(verdict.kind, FrameKind::Inbound);
        assert_eq!(verdict.handler, "_on_inbound");
        assert!(verdict.routed);
        let echo = classify_frame(&FrameFacts {
            frame: json!({"type": "hello"}),
        });
        assert_eq!(echo.kind, FrameKind::IgnoredEcho);
        assert!(!echo.routed);
        let bad = classify_frame(&FrameFacts {
            frame: json!({"type": 7}),
        });
        assert_eq!(bad.kind, FrameKind::Malformed);
    }

    #[test]
    fn token_verdict_never_carries_the_token() {
        let signature = "a".repeat(64);
        let payload = format!("gid:{}:{}", DEFAULT_UPGRADE_TTL_SECONDS, signature);
        let token = format!(
            "Bearer {}",
            // unpadded base64url of an ASCII payload; written out by hand to keep this pure.
            b64url_encode(payload.as_bytes())
        );
        let verdict = verify_token_shape(&TokenFacts { token, now: 10 });
        assert!(verdict.well_formed);
        assert_eq!(verdict.payload, "gid");
        assert_eq!(verdict.exp, DEFAULT_UPGRADE_TTL_SECONDS);
        assert!(!verdict.expired);
        assert!(verdict.signature_shape_ok);
        let encoded = serde_json::to_string(&verdict).expect("serialize");
        assert!(!encoded.contains("gid:300:"));
    }

    fn b64url_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = ((chunk[0] as u32) << 16)
                | ((chunk.get(1).copied().unwrap_or(0) as u32) << 8)
                | chunk.get(2).copied().unwrap_or(0) as u32;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[((n >> 6) & 63) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(TABLE[(n & 63) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn auth_ladder_needs_two_strikes_to_revoke() {
        let provisional = auth_close_verdict(&AuthCloseFacts {
            close_code: Some(UNAUTHORIZED_CLOSE_CODE),
            handshake_succeeded: true,
            reconnect: true,
            ..AuthCloseFacts::default()
        });
        assert_eq!(provisional.action, AuthAction::ProvisionalFreshTokenRetry);
        assert!(!provisional.revoked);
        assert!(provisional.fresh_token_retry);
        let retry = mark_fresh_token_dial(&AuthDialFacts {
            generation: 4,
            retry_pending: true,
            auth_retry_generation: None,
        });
        assert_eq!(retry.auth_retry_generation, Some(4));
        let second = auth_close_verdict(&AuthCloseFacts {
            close_code: Some(UNAUTHORIZED_CLOSE_CODE),
            handshake_succeeded: true,
            generation: 4,
            auth_retry_generation: Some(4),
            reconnect: true,
            ..AuthCloseFacts::default()
        });
        assert_eq!(second.action, AuthAction::FreshTokenRefused);
        assert!(second.revoked);
        let expired = auth_close_verdict(&AuthCloseFacts {
            close_code: Some(UNAUTHORIZED_CLOSE_CODE),
            close_reason: EXPIRED_CLOSE_REASON.to_string(),
            handshake_succeeded: true,
            reconnect: true,
            ..AuthCloseFacts::default()
        });
        assert_eq!(expired.action, AuthAction::ExpiredToken);
        assert!(!expired.revoked);
    }

    #[test]
    fn draft_never_fails_open_and_first_descriptor_wins() {
        let verdict = capability_verdict(&CapabilityFacts {
            descriptor: json!({"platform": "slack", "supports_draft_streaming": true}),
            op: "draft".to_string(),
            first: true,
        });
        assert!(!verdict.supports_draft);
        assert!(!verdict.supports_op);
        assert!(verdict.stream_is_message);
        let explicit = capability_verdict(&CapabilityFacts {
            descriptor: json!({"supported_ops": ["draft", "task_card"],
                               "supports_draft_streaming": true, "max_message_length": 0}),
            op: "follow_up".to_string(),
            first: false,
        });
        assert!(explicit.supports_draft);
        assert!(explicit.supports_task_card);
        assert!(!explicit.supports_op);
        assert_eq!(explicit.max_message_length, DEFAULT_MAX_MESSAGE_LENGTH);
        assert!(!explicit.becomes_default);
    }

    #[test]
    fn replay_dedupe_is_fifo_and_rollback_aware() {
        let first = ingress_dedupe(&IngressFacts {
            message_id: "m1".to_string(),
            chat_id: "c1".to_string(),
            platform: "discord".to_string(),
            ..IngressFacts::default()
        });
        assert_eq!(first.key, "discord:c1:m1");
        assert_eq!(first.action, IngressAction::Admit);
        let replay = ingress_dedupe(&IngressFacts {
            message_id: "m1".to_string(),
            chat_id: "c1".to_string(),
            platform: "discord".to_string(),
            seen: first.seen_after.clone(),
            ..IngressFacts::default()
        });
        assert_eq!(replay.action, IngressAction::DropReplay);
        let rollback = ingress_dedupe(&IngressFacts {
            message_id: "m1".to_string(),
            chat_id: "c1".to_string(),
            platform: "discord".to_string(),
            seen: first.seen_after,
            cancelled: true,
            ..IngressFacts::default()
        });
        assert!(rollback.seen_after.is_empty());
        assert_eq!(rollback.action, IngressAction::Admit);
    }

    #[test]
    fn egress_fails_closed_on_unattested_and_wrong_bot() {
        let refused = resolve_target(&TargetFacts {
            platform: "discord".to_string(),
            chat_id: "unattested".to_string(),
            route_unknown: true,
            ..TargetFacts::default()
        });
        assert_eq!(refused.decision, TargetDecision::Refuse);
        assert_eq!(refused.reason, Some(RefusalReason::RouteUnknown));
        assert!(refused.bot_id.is_empty());
        let ok = resolve_target(&TargetFacts {
            platform: "telegram".to_string(),
            chat_id: "123".to_string(),
            identities: vec![Identity {
                platform: "telegram".to_string(),
                bot_id: "bot-t".to_string(),
            }],
            fronted: vec!["telegram".to_string()],
            attested: vec!["123".to_string()],
            ..TargetFacts::default()
        });
        assert_eq!(ok.bot_id, "bot-t");
        assert!(ok.routed);
    }

    #[test]
    fn shutdown_always_fails_pending_last() {
        let plan = shutdown_plan(&ShutdownFacts {
            budget_ms: 5_000,
            monitor_present: true,
            go_idle_available: true,
            ..ShutdownFacts::default()
        });
        assert_eq!(plan.drain_grace_ms, 1_500);
        assert_eq!(plan.steps.last(), Some(&ShutdownStep::FailPending));
        assert!(plan.fail_pending);
    }
}
