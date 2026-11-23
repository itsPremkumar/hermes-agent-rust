//! Pure auxiliary-wire decisions (F3).
//!
//! Ports the real, pure half of `agent/auxiliary_wire.py`:
//!   * `prepare_chat_messages` — the `isinstance(client, (OpenAI, AsyncOpenAI))`
//!     and `"messages" in kwargs` gates, `str(getattr(client, "base_url", "") or "")`,
//!     and the `{**kwargs, "messages": messages}` rewrite.
//!   * `relay_chat_metadata` — the `{**metadata, "api_mode": "chat_completions"}`
//!     stamp, which overrides any pre-existing `api_mode`.
//!
//! The two cross-module shaping transforms the Python function composes
//! (`agent/reasoning_carriers.py::shape_wire_carriers` and
//! `agent/transports/chat_completions.py::ChatCompletionsTransport.convert_messages`)
//! are injected as `WireFacts::shaped_messages`: they belong to those modules,
//! not to this one. This is the same seam convention `aux_hooks.rs` uses for
//! `_usage_summary`. No SDK client, network, clock, env, filesystem or
//! credential is read here — the client kind, base_url value and transform
//! result are all supplied by the caller.
//!
//! Fixture parity lives in `tests/auxiliary_wire_parity.rs`, replaying
//! `migration/fixtures/auxiliary_wire.json` (written by
//! `migration/gen_auxiliary_wire_fixtures.py`).

#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// Injected model of the `isinstance(client, (OpenAI, AsyncOpenAI))` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientKind {
    /// A sync `openai.OpenAI` client.
    ChatCompletionsSync,
    /// An `openai.AsyncOpenAI` client.
    ChatCompletionsAsync,
    /// Any other object (native adapter client, replay stub, ...).
    Other,
}

/// The real wire-shaping verdict of `agent/auxiliary_wire.py`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireVerdict {
    /// A gate failed: the caller's kwargs are returned unchanged.
    Passthrough,
    /// Both gates passed: `messages` is replaced by the injected shaped copy.
    Sanitized,
    /// `relay_chat_metadata` stamped `api_mode: chat_completions`.
    Relay,
}

impl WireVerdict {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::Sanitized => "sanitized",
            Self::Relay => "relay",
        }
    }
}

/// Injected facts for [`prepare_chat_messages`].
#[derive(Debug, Clone, PartialEq)]
pub struct WireFacts<'a> {
    /// Result of the injected `isinstance(client, (OpenAI, AsyncOpenAI))` fact.
    pub client_kind: ClientKind,
    /// The injected `getattr(client, "base_url", ...)` value. `None` means the
    /// attribute is absent, so Python's `getattr` default (`""`) applies.
    pub base_url: Option<&'a Value>,
    /// The request kwargs injected into `prepare_chat_messages`.
    pub kwargs: &'a Value,
    /// Result of the injected carrier/transport shaping seam.
    pub shaped_messages: &'a Value,
}

/// Every observable decision of `prepare_chat_messages`.
#[derive(Debug, Clone, PartialEq)]
pub struct WireOutcome {
    pub verdict: WireVerdict,
    /// The returned mapping: the input clone on passthrough, a copy with
    /// `messages` replaced on sanitize.
    pub kwargs: Value,
    /// `str(getattr(client, "base_url", "") or "")`, forwarded to the shaping
    /// seam; empty when the gate short-circuits.
    pub base_url: String,
    /// `kwargs.get("model")`, forwarded to the shaping seam; `None` when the
    /// gate short-circuits or the key is absent/null.
    pub requested_model: Option<Value>,
    /// Whether the injected shaping seam is invoked.
    pub shaping_called: bool,
}

/// Outcome of `relay_chat_metadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct RelayOutcome {
    pub verdict: WireVerdict,
    pub metadata: Value,
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Null => String::new(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

/// The real `isinstance(client, (OpenAI, AsyncOpenAI))` gate.
pub fn is_chat_completions_client(kind: ClientKind) -> bool {
    matches!(
        kind,
        ClientKind::ChatCompletionsSync | ClientKind::ChatCompletionsAsync
    )
}

/// The real `"messages" not in kwargs` gate: key presence, not truthiness.
pub fn has_messages(kwargs: &Value) -> bool {
    kwargs.get("messages").is_some()
}

/// `str(getattr(client, "base_url", "") or "")` for an injected attribute value.
pub fn coerce_base_url(raw: Option<&Value>) -> String {
    match raw {
        Some(value) if is_truthy(value) => py_str(value),
        _ => String::new(),
    }
}

/// Port of `agent.auxiliary_wire.prepare_chat_messages`. The shaping seam's
/// result is injected, so this records the gate, the forwarded model/base_url
/// and the kwargs rewrite without calling any SDK or transport.
pub fn prepare_chat_messages(facts: &WireFacts<'_>) -> WireOutcome {
    if !is_chat_completions_client(facts.client_kind) || !has_messages(facts.kwargs) {
        return WireOutcome {
            verdict: WireVerdict::Passthrough,
            kwargs: facts.kwargs.clone(),
            base_url: String::new(),
            requested_model: None,
            shaping_called: false,
        };
    }
    let mut kwargs = facts.kwargs.clone();
    if let Some(object) = kwargs.as_object_mut() {
        object.insert("messages".to_string(), facts.shaped_messages.clone());
    }
    WireOutcome {
        verdict: WireVerdict::Sanitized,
        kwargs,
        base_url: coerce_base_url(facts.base_url),
        requested_model: facts
            .kwargs
            .get("model")
            .cloned()
            .filter(|value| !value.is_null()),
        shaping_called: true,
    }
}

/// Port of `agent.auxiliary_wire.relay_chat_metadata`: the stamp wins over a
/// pre-existing `api_mode`, and every other metadata key is preserved.
pub fn relay_chat_metadata(metadata: &Value) -> RelayOutcome {
    let mut stamped = match metadata.as_object() {
        Some(object) => object.clone(),
        None => Map::new(),
    };
    stamped.insert(
        "api_mode".to_string(),
        Value::String("chat_completions".to_string()),
    );
    RelayOutcome {
        verdict: WireVerdict::Relay,
        metadata: Value::Object(stamped),
    }
}
