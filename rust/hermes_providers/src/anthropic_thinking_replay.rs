//! Durable request-local suppression decisions for Anthropic signed thinking (F3).
//!
//! Source of truth: `agent/anthropic_thinking_replay.py` — all 12 real defs are
//! ported here as pure *decision cores* over injected facts:
//! `_fingerprint`, `tracks_rejected_thinking`, `rejected_thinking_fingerprints`,
//! `session_rejected_thinking`, `_bind`, `_rejected`, `_persist`,
//! `_mirrored_readable_thinking`, `strip_rejected_thinking`,
//! `apply_rejected_thinking_suppression`, `remember_rejected_thinking` and
//! `carry_rejected_thinking_to_session`.
//!
//! The Python module is a turn-loop concern: it reads agent/session attributes,
//! calls a persistence writer, installs attributes on the agent and compressor,
//! clears a usage anchor and consults endpoint/redaction helpers from sibling
//! modules. Every one of those observations is an injected fact in
//! [`ReplayFacts`]; this module performs no network, env, clock, filesystem,
//! credential or LLM access and never reads a real secret. Byte-parity fixtures
//! live in `migration/fixtures/anthropic_thinking_replay.json`.
//!
//! # PARTIAL — intentionally not ported
//!
//! * The side effects themselves (persisting model-config, binding attributes
//!   on the agent/compressor, clearing the usage anchor) stay Python-owned.
//!   Each helper returns the *decision* those side effects apply.
//! * `agent.anthropic_message_convert.assistant_replay_carrier` and
//!   `agent.redact.redact_sensitive_text` are sibling-module helpers, not defs
//!   of this module: their results are injected as `carrier` and the two
//!   `mirror_redacted` strings.
//! * Python's `repr` for arbitrary JSON values is approximated for the shapes
//!   the fixtures record (null/bool/int/str/list/dict); Python bytes values
//!   (`b""`) have no JSON representation and are not recorded. Floats that
//!   render differently from Rust's `Display` are outside the wire slice.
//! * `messages` is typed as a `Vec`, so Python's `isinstance(..., list)` guards
//!   are structurally true here; a non-list request copy cannot be represented.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::anthropic_thinking_policy::SIGNED_REPLAY_ROUTES;
use crate::auth::sha256_digest;

/// `agent/anthropic_thinking_replay.py::_MODEL_CONFIG_KEY`.
pub const MODEL_CONFIG_KEY: &str = "_anthropic_rejected_thinking";
const THINKING_TYPES: [&str; 2] = ["thinking", "redacted_thinking"];
const CARRIERS: [&str; 3] = [
    "reasoning_details",
    "anthropic_content_blocks",
    "_anthropic_content_blocks",
];

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

/// A recorded `_anthropic_rejected_thinking` tuple. `session_id: None` is a
/// tuple whose first element is Python `None` (it still compares equal to a
/// `None` caller session); absence of the tuple is `None` at the outer level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheBinding {
    pub session_id: Option<String>,
    pub rejected: Vec<String>,
}

impl CacheBinding {
    fn from_value(value: &Value) -> Self {
        Self {
            session_id: optional_text(value, "session_id"),
            rejected: strings(value.get("rejected")),
        }
    }
}

/// One request message plus the sibling-module facts its mirror needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageFacts {
    pub message: Value,
    pub carrier: Vec<Value>,
}

impl MessageFacts {
    fn from_value(value: &Value) -> Self {
        Self {
            message: value.get("message").cloned().unwrap_or(Value::Null),
            carrier: value
                .get("carrier")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// Every fact the 12 helpers need, supplied by the embedding host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayFacts {
    pub fingerprint_block: Option<Value>,
    pub api_mode: Option<String>,
    pub route: String,
    pub session_id: Option<String>,
    pub cached: Option<CacheBinding>,
    pub persisted_raw: Option<Value>,
    pub old_session_id: Option<String>,
    pub old_cached: Option<CacheBinding>,
    pub old_persisted_raw: Option<Value>,
    pub persist_disabled: bool,
    pub patcher_available: bool,
    pub has_compressor: bool,
    pub bind_rejected: Vec<String>,
    pub strip_rejected: Option<Vec<String>>,
    pub messages: Vec<MessageFacts>,
    pub mirror_redacted: Option<String>,
    pub mirror_redacted_forced: Option<String>,
}

fn optional_text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn text(value: &Value, key: &str) -> String {
    optional_text(value, key).unwrap_or_default()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn raw(value: &Value, key: &str) -> Option<Value> {
    value.get(key).filter(|item| !item.is_null()).cloned()
}

fn cached_binding(value: &Value, key: &str) -> Option<CacheBinding> {
    value
        .get(key)
        .filter(|item| item.is_object())
        .map(CacheBinding::from_value)
}

impl ReplayFacts {
    /// Parse injected facts from a compact JSON fixture object. Missing/null
    /// optionals match Python defaults: `api_mode`/`session_id` stay `None`,
    /// `route` becomes `""`, `strip_rejected: null` means "strip all" (while
    /// `[]` means "strip none"), absent tuples/raws are `None`, and every
    /// missing boolean is `false`. No `unwrap`/`expect` on a production path.
    pub fn from_value(value: &Value) -> Self {
        Self {
            fingerprint_block: raw(value, "fingerprint_block"),
            api_mode: optional_text(value, "api_mode"),
            route: text(value, "route"),
            session_id: optional_text(value, "session_id"),
            cached: cached_binding(value, "cached"),
            persisted_raw: raw(value, "persisted_raw"),
            old_session_id: optional_text(value, "old_session_id"),
            old_cached: cached_binding(value, "old_cached"),
            old_persisted_raw: raw(value, "old_persisted_raw"),
            persist_disabled: flag(value, "persist_disabled"),
            patcher_available: flag(value, "patcher_available"),
            has_compressor: flag(value, "has_compressor"),
            bind_rejected: strings(value.get("bind_rejected")),
            strip_rejected: value
                .get("strip_rejected")
                .filter(|item| !item.is_null())
                .map(|item| strings(Some(item))),
            messages: value
                .get("messages")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(MessageFacts::from_value).collect())
                .unwrap_or_default(),
            mirror_redacted: optional_text(value, "mirror_redacted"),
            mirror_redacted_forced: optional_text(value, "mirror_redacted_forced"),
        }
    }
}

// ---------------------------------------------------------------------------
// Python repr + hex (for `_fingerprint`)
// ---------------------------------------------------------------------------

const HEX: &[u8; 16] = b"0123456789abcdef";

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn py_string_repr(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Python `repr` for the JSON value shapes recorded by the generator.
fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_string_repr(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", py_string_repr(key), py_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

// ---------------------------------------------------------------------------
// The 12 real helpers
// ---------------------------------------------------------------------------

/// Literal port of `_fingerprint`: sha256 of `"<kind>\0<payload>"` for signed
/// thinking blocks, `None` for anything unsigned or blank.
pub fn fingerprint(block: &Value) -> Option<String> {
    let object = block.as_object()?;
    let kind = object.get("type").and_then(Value::as_str)?;
    if !THINKING_TYPES.contains(&kind) {
        return None;
    }
    let key = if kind == "thinking" {
        "signature"
    } else {
        "data"
    };
    let value = object.get(key)?;
    if value.is_null() {
        return None;
    }
    let payload = match value {
        Value::String(text) => {
            if text.is_empty() {
                return None;
            }
            text.clone()
        }
        other => py_repr(other),
    };
    let raw = format!("{kind}\0{payload}");
    Some(to_hex(&sha256_digest(raw.as_bytes())))
}

/// Literal port of `tracks_rejected_thinking`: only `anthropic_messages` on a
/// signed-replay route (native/MiniMax); the route is injected from
/// `anthropic_thinking_policy` instead of re-derived from a live base URL.
pub fn tracks_rejected_thinking(api_mode: Option<&str>, route: &str) -> bool {
    api_mode == Some("anthropic_messages") && SIGNED_REPLAY_ROUTES.contains(&route)
}

/// Literal port of `rejected_thinking_fingerprints`: the persisted model-config
/// value is injected as `raw`; a missing session or non-list value yields the
/// empty set, and only non-empty strings are kept.
pub fn rejected_thinking_fingerprints(
    session_id: Option<&str>,
    raw: Option<&Value>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if session_id.is_none_or(str::is_empty) {
        return out;
    }
    let Some(Value::Array(items)) = raw else {
        return out;
    };
    for item in items {
        if let Some(text) = item.as_str().filter(|text| !text.is_empty()) {
            out.insert(text.to_string());
        }
    }
    out
}

/// Literal port of `session_rejected_thinking`: the in-memory tuple is
/// authoritative when its session matches; otherwise the persisted set wins.
pub fn session_rejected_thinking(
    cached: Option<&CacheBinding>,
    session_id: Option<&str>,
    persisted: &BTreeSet<String>,
) -> BTreeSet<String> {
    if let Some(binding) = cached.filter(|binding| binding.session_id.as_deref() == session_id) {
        return binding.rejected.iter().cloned().collect();
    }
    persisted.clone()
}

/// Decision core of `_bind`: the `(session_id, rejected)` tuple the host must
/// install on both the agent and (when present) its compressor. Installing it
/// is a side effect and stays Python-owned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Binding {
    pub session_id: Option<String>,
    pub rejected: Vec<String>,
    pub compressor_shared: bool,
}

pub fn bind(
    session_id: Option<&str>,
    rejected: &BTreeSet<String>,
    compressor_shared: bool,
) -> Binding {
    Binding {
        session_id: session_id.map(str::to_string),
        rejected: rejected.iter().cloned().collect(),
        compressor_shared,
    }
}

/// Decision core of `_rejected`: the session-keyed set plus the binding that
/// `_bind` would install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectedState {
    pub session_id: Option<String>,
    pub rejected: Vec<String>,
    pub binding: Binding,
}

pub fn rejected(
    session_id: Option<&str>,
    cached: Option<&CacheBinding>,
    persisted: &BTreeSet<String>,
    compressor_shared: bool,
) -> RejectedState {
    let set = session_rejected_thinking(cached, session_id, persisted);
    RejectedState {
        session_id: session_id.map(str::to_string),
        rejected: set.iter().cloned().collect(),
        binding: bind(session_id, &set, compressor_shared),
    }
}

/// Decision core of `_persist`: whether to patch, for which session, and the
/// exact `{_anthropic_rejected_thinking: sorted(...)}` config payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersistDecision {
    pub write: bool,
    pub session_id: Option<String>,
    pub config: Option<Value>,
}

pub fn persist(
    persist_disabled: bool,
    session_id: Option<&str>,
    patcher_available: bool,
    rejected: &BTreeSet<String>,
) -> PersistDecision {
    let has_session = session_id.is_some_and(|id| !id.is_empty());
    if persist_disabled || !has_session || !patcher_available {
        return PersistDecision {
            write: false,
            session_id: session_id.map(str::to_string),
            config: None,
        };
    }
    let mut config = Map::new();
    config.insert(
        MODEL_CONFIG_KEY.to_string(),
        Value::Array(rejected.iter().cloned().map(Value::String).collect()),
    );
    PersistDecision {
        write: true,
        session_id: session_id.map(str::to_string),
        config: Some(Value::Object(config)),
    }
}

/// Literal port of `_mirrored_readable_thinking` over the injected carrier
/// (`assistant_replay_carrier`'s result): non-empty string `thinking` blocks
/// joined by `"\n\n"`, or `None`.
pub fn mirrored_readable_thinking(carrier: &[Value]) -> Option<String> {
    let readable: Vec<&str> = carrier
        .iter()
        .filter_map(|block| {
            let object = block.as_object()?;
            if object.get("type").and_then(Value::as_str) != Some("thinking") {
                return None;
            }
            object
                .get("thinking")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        })
        .collect();
    if readable.is_empty() {
        None
    } else {
        Some(readable.join("\n\n"))
    }
}

/// Literal port of `strip_rejected_thinking`: rebinding the three carrier keys
/// on `message` only, then (when a mirror was dropped) masking matching
/// `reasoning`/`reasoning_content` fields. `rejected: None` strips every signed
/// block. Returns the removed-block count.
pub fn strip_rejected_thinking(
    message: &mut Value,
    rejected: Option<&BTreeSet<String>>,
    carrier: &[Value],
    redacted: Option<&str>,
    redacted_forced: Option<&str>,
) -> usize {
    let Some(object) = message.as_object_mut() else {
        return 0;
    };
    let mirror = if object.get("role").and_then(Value::as_str) == Some("assistant") {
        mirrored_readable_thinking(carrier)
    } else {
        None
    };

    let mut removed = 0usize;
    for key in CARRIERS {
        let Some(blocks) = object.get(key).and_then(Value::as_array).cloned() else {
            continue;
        };
        let mut kept = Vec::with_capacity(blocks.len());
        for block in blocks {
            let signed = block
                .as_object()
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|kind| THINKING_TYPES.contains(&kind));
            let hit =
                fingerprint(&block).is_some_and(|fp| rejected.is_some_and(|set| set.contains(&fp)));
            let drop = signed && (rejected.is_none() || hit);
            if drop {
                removed += 1;
            } else {
                kept.push(block);
            }
        }
        if kept.is_empty() {
            object.remove(key);
        } else {
            object.insert(key.to_string(), Value::Array(kept));
        }
    }

    if removed == 0 {
        return removed;
    }
    if let Some(mirror) = mirror.as_deref() {
        let mut mirrors = vec![mirror.to_string()];
        if let Some(text) = redacted {
            mirrors.push(text.to_string());
        }
        if let Some(text) = redacted_forced {
            mirrors.push(text.to_string());
        }
        for key in ["reasoning", "reasoning_content"] {
            let masked = object
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|text| mirrors.iter().any(|candidate| candidate.as_str() == text));
            if masked {
                object.remove(key);
            }
        }
    }
    removed
}

/// Result of `strip_rejected_thinking` on one request copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StripResult {
    pub removed: usize,
    pub message: Value,
}

/// Literal port of `apply_rejected_thinking_suppression` over injected `tracks`
/// and the session's rejected set; a non-replaying route or empty set is a
/// no-op.
pub fn apply_rejected_thinking_suppression(
    tracks: bool,
    rejected: &BTreeSet<String>,
    messages: &mut [MessageFacts],
    redacted: Option<&str>,
    redacted_forced: Option<&str>,
) -> usize {
    if !tracks || rejected.is_empty() {
        return 0;
    }
    messages
        .iter_mut()
        .map(|item| {
            strip_rejected_thinking(
                &mut item.message,
                Some(rejected),
                &item.carrier,
                redacted,
                redacted_forced,
            )
        })
        .sum()
}

/// Result of `remember_rejected_thinking`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RememberResult {
    pub current: Vec<String>,
    pub removed: usize,
    pub anchor_cleared: bool,
    pub persist: PersistDecision,
}

/// Literal port of `remember_rejected_thinking`: fingerprints the rejected
/// request's own carriers, clears the usage anchor, then either strips every
/// signed block (nothing to fingerprint) or unions the session set with the
/// new fingerprints, persists it and strips that union from the retry copy.
pub fn remember_rejected_thinking(
    messages: &mut [MessageFacts],
    rejected: &BTreeSet<String>,
    persist_disabled: bool,
    session_id: Option<&str>,
    patcher_available: bool,
    redacted: Option<&str>,
    redacted_forced: Option<&str>,
) -> RememberResult {
    let mut current = BTreeSet::new();
    for item in messages.iter() {
        let Some(object) = item.message.as_object() else {
            continue;
        };
        for key in CARRIERS {
            let Some(blocks) = object.get(key).and_then(Value::as_array) else {
                continue;
            };
            for block in blocks {
                if let Some(fp) = fingerprint(block) {
                    current.insert(fp);
                }
            }
        }
    }
    // Python unconditionally calls set_usage_anchor(agent, None) for a list
    // input; the call itself is injected (the anchor value stays Python-owned).
    let anchor_cleared = true;
    let current_vec: Vec<String> = current.iter().cloned().collect();
    if current.is_empty() {
        let removed: usize = messages
            .iter_mut()
            .map(|item| {
                strip_rejected_thinking(
                    &mut item.message,
                    None,
                    &item.carrier,
                    redacted,
                    redacted_forced,
                )
            })
            .sum();
        return RememberResult {
            current: current_vec,
            removed,
            anchor_cleared,
            persist: PersistDecision {
                write: false,
                session_id: session_id.map(str::to_string),
                config: None,
            },
        };
    }

    let mut union = rejected.clone();
    union.extend(current.iter().cloned());
    let removed: usize = messages
        .iter_mut()
        .map(|item| {
            strip_rejected_thinking(
                &mut item.message,
                Some(&union),
                &item.carrier,
                redacted,
                redacted_forced,
            )
        })
        .sum();
    RememberResult {
        current: current_vec,
        removed,
        anchor_cleared,
        persist: persist(persist_disabled, session_id, patcher_available, &union),
    }
}

/// Result of `carry_rejected_thinking_to_session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CarryDecision {
    pub carried: bool,
    pub rejected: Vec<String>,
    pub binding: Option<Binding>,
    pub persist: PersistDecision,
}

/// Literal port of `carry_rejected_thinking_to_session`: an old-session tuple
/// (or the old session's persisted fingerprints) is unioned with the current
/// session set, then bound/persisted on the current session. An empty old set
/// is a no-op; the old session id must differ from the current one.
// Faithful port of the real helper's 8-input decision surface; regrouping it
// would obscure the one-to-one fact mapping the parity fixtures pin.
#[allow(clippy::too_many_arguments)]
pub fn carry_rejected_thinking_to_session(
    old_session_id: Option<&str>,
    old_cached: Option<&CacheBinding>,
    old_persisted_raw: Option<&Value>,
    current_rejected: &BTreeSet<String>,
    session_id: Option<&str>,
    persist_disabled: bool,
    patcher_available: bool,
    compressor_shared: bool,
) -> CarryDecision {
    let mut set = match old_cached {
        Some(binding) if binding.session_id.as_deref() == old_session_id => {
            binding.rejected.iter().cloned().collect()
        }
        _ => rejected_thinking_fingerprints(old_session_id, old_persisted_raw),
    };
    if set.is_empty() {
        return CarryDecision {
            carried: false,
            rejected: Vec::new(),
            binding: None,
            persist: PersistDecision {
                write: false,
                session_id: session_id.map(str::to_string),
                config: None,
            },
        };
    }
    set.extend(current_rejected.iter().cloned());
    let persist = persist(persist_disabled, session_id, patcher_available, &set);
    CarryDecision {
        carried: true,
        rejected: set.iter().cloned().collect(),
        binding: Some(bind(session_id, &set, compressor_shared)),
        persist,
    }
}

// ---------------------------------------------------------------------------
// Composed verdict for byte-parity replay
// ---------------------------------------------------------------------------

/// All 12 outputs over one injected fact bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayVerdict {
    pub fingerprint: Option<String>,
    pub tracks_rejected_thinking: bool,
    pub rejected_fingerprints: Vec<String>,
    pub session_rejected_thinking: Vec<String>,
    pub bind: Binding,
    pub rejected: RejectedState,
    pub persist: PersistDecision,
    pub mirrored_readable_thinking: Option<String>,
    pub strip: Vec<StripResult>,
    pub apply_suppression: usize,
    pub remember: RememberResult,
    pub carry: CarryDecision,
}

/// Evaluate every helper over the injected facts, each on its own copy of the
/// request messages (Python's `strip_rejected_thinking` mutates its argument).
pub fn evaluate(facts: &ReplayFacts) -> ReplayVerdict {
    let persisted =
        rejected_thinking_fingerprints(facts.session_id.as_deref(), facts.persisted_raw.as_ref());
    let session_set = session_rejected_thinking(
        facts.cached.as_ref(),
        facts.session_id.as_deref(),
        &persisted,
    );
    let bind_set: BTreeSet<String> = facts.bind_rejected.iter().cloned().collect();
    let strip_set: BTreeSet<String> = facts
        .strip_rejected
        .as_ref()
        .map(|items| items.iter().cloned().collect())
        .unwrap_or_default();
    let strip_rejected = facts.strip_rejected.as_ref().map(|_| &strip_set);
    let tracks = tracks_rejected_thinking(facts.api_mode.as_deref(), &facts.route);
    let redacted = facts.mirror_redacted.as_deref();
    let redacted_forced = facts.mirror_redacted_forced.as_deref();

    let first_carrier = facts
        .messages
        .first()
        .map(|item| item.carrier.as_slice())
        .unwrap_or(&[]);
    let mirror = mirrored_readable_thinking(first_carrier);

    let mut strip_work = facts.messages.clone();
    let strip: Vec<StripResult> = strip_work
        .iter_mut()
        .map(|item| {
            let removed = strip_rejected_thinking(
                &mut item.message,
                strip_rejected,
                &item.carrier,
                redacted,
                redacted_forced,
            );
            StripResult {
                removed,
                message: item.message.clone(),
            }
        })
        .collect();

    let mut apply_work = facts.messages.clone();
    let apply_suppression = apply_rejected_thinking_suppression(
        tracks,
        &session_set,
        &mut apply_work,
        redacted,
        redacted_forced,
    );

    let mut remember_work = facts.messages.clone();
    let remember = remember_rejected_thinking(
        &mut remember_work,
        &session_set,
        facts.persist_disabled,
        facts.session_id.as_deref(),
        facts.patcher_available,
        redacted,
        redacted_forced,
    );

    // The carry helper re-derives `_rejected(agent)` on its own (carry-time)
    // tuple, which may differ from the holder tuple used by apply/remember.
    let carry_current = session_rejected_thinking(
        facts.old_cached.as_ref(),
        facts.session_id.as_deref(),
        &persisted,
    );
    let carry = carry_rejected_thinking_to_session(
        facts.old_session_id.as_deref(),
        facts.old_cached.as_ref(),
        facts.old_persisted_raw.as_ref(),
        &carry_current,
        facts.session_id.as_deref(),
        facts.persist_disabled,
        facts.patcher_available,
        facts.has_compressor,
    );

    ReplayVerdict {
        fingerprint: facts.fingerprint_block.as_ref().and_then(fingerprint),
        tracks_rejected_thinking: tracks,
        rejected_fingerprints: persisted.iter().cloned().collect(),
        session_rejected_thinking: session_set.iter().cloned().collect(),
        bind: bind(facts.session_id.as_deref(), &bind_set, facts.has_compressor),
        rejected: rejected(
            facts.session_id.as_deref(),
            facts.cached.as_ref(),
            &persisted,
            facts.has_compressor,
        ),
        persist: persist(
            facts.persist_disabled,
            facts.session_id.as_deref(),
            facts.patcher_available,
            &bind_set,
        ),
        mirrored_readable_thinking: mirror,
        strip,
        apply_suppression,
        remember,
        carry,
    }
}
