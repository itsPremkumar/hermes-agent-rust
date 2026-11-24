//! F8 runtime session child — pure spawn/guard decisions over injected facts.
//!
//! Source of truth: `agent/runtime_session_child.py`. Its four real defs are
//! `ChildSessionStore.reserved_session_id`, `ChildSessionStore.create_session`,
//! `ChildSessionStore.close` and the module-level `reserve_child_store`. Each
//! reaches outside the function: a scope dict, a `super()` call into the
//! lifecycle mixin, an outbox owner plus `finish`/`close`, and finally
//! `secrets.token_urlsafe`, the off-loop call and a fresh store construction.
//!
//! None of that state exists here. Every observation is injected through
//! [`ChildSessionFacts`]: scope rows, the caller's create fields, the outbox
//! guard, an opaque secret and the injected reply to the `child.reserve` call.
//! There is no process spawn, filesystem, environment, clock, network, LLM or
//! real secret access, and no exception can escape a decision.
//!
//! Honest mapping (`PARTIAL` — this is the decision core, not the child):
//! * [`reserved_session_id`] returns the injected `scope["session_id"]` value;
//!   a missing key yields [`ChildSessionVerdict::SessionIdMissing`] rather than
//!   Python's `KeyError`.
//! * [`create_session_call`] renders the exact `super().create_session(...,
//!   'subagent', ...)` call: the caller's `source` is ignored, `model_config`
//!   is filtered to the frozen `WORKER_CONSTRUCTOR_CONFIG_KEYS`, an empty
//!   result becomes `null` (`config or None`) and all other caller fields are
//!   dropped. A non-object config would raise `AttributeError` in Python; here
//!   it is treated as no config.
//! * [`close_action`] mirrors `if not outbox.closed and not failure: finish()`
//!   followed by an unconditional `super().close()`. JSON truthiness follows
//!   Python (`null`/`false`/`0`/`""`/empty containers are false).
//! * [`reserve_child`] mirrors refusal-message selection, scope merge and the
//!   outbox suffix from the execution id. A missing child/execution id, a
//!   missing `':'` or a child row carrying `secret` (Python's
//!   `dict(parent.scope, **child, secret=secret)` raises `TypeError`) yields
//!   [`ChildSessionVerdict::ReservationIncomplete`] instead of panicking. The
//!   off-loop call and store construction are injected, never performed.
//!
//! Fixtures: `migration/gen_runtime_session_child_fixtures.py` records
//! `migration/fixtures/runtime_session_child.json`; replay:
//! `rust/hermes_backend/tests/runtime_session_child_parity.rs`.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::{Map, Value};

/// The `model_config` keys a worker's constructor upsert accepts, mirrored
/// verbatim from `persistence.workers.vocabulary.WORKER_CONSTRUCTOR_CONFIG_KEYS`.
pub const WORKER_CONSTRUCTOR_CONFIG_KEYS: [&str; 4] = [
    "max_iterations",
    "max_tokens",
    "reasoning_config",
    "yolo_mode",
];

/// The two refusals with a dedicated message in `runtime_session_child._REFUSALS`.
pub const REFUSAL_DELEGATION_CAPACITY: &str = "delegation_capacity";
pub const REFUSAL_DELEGATION_DEPTH: &str = "delegation_depth_exceeded";
/// The off-loop operation the real helper asks the owner to apply.
pub const RESERVE_OPERATION: &str = "child.reserve";

const REFUSAL_CAPACITY_MESSAGE: &str = "the gateway owner refused another subagent: this execution already runs delegation.max_concurrent_children of them";
const REFUSAL_DEPTH_MESSAGE: &str =
    "the gateway owner refused a subagent this deep (delegation.max_spawn_depth)";
const REFUSAL_UNKNOWN_PREFIX: &str = "the gateway owner refused a subagent: ";

/// Every observation the child decisions read. Nothing here is derived from a
/// process, event loop, filesystem, environment, clock, network or secret store.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildSessionFacts {
    /// Injected scope used by `reserved_session_id` (JSON object).
    pub scope: Value,
    /// Injected first argument of `create_session`.
    pub create_session_id: String,
    /// Injected caller source; the real helper overrides it with `'subagent'`.
    pub create_source: String,
    /// Injected `**fields` of `create_session` (JSON object).
    pub create_fields: Value,
    /// Injected `self._outbox_owner.closed`.
    pub outbox_closed: bool,
    /// Injected `self.failure` (any JSON value; Python truthiness applies).
    pub failure: Value,
    /// Injected reply of `call_off_event_loop(parent._apply, 'child.reserve', ...)`.
    pub reserve_result: Value,
    /// Injected opaque secret; `secrets.token_urlsafe(32)` is never called.
    pub secret: String,
    /// Injected `parent.scope` used as the merge base of a reservation.
    pub parent_scope: Value,
    /// Injected `str(parent.path.parent)`; no filesystem operation is performed.
    pub outbox_parent: String,
}

/// Stable decision names recorded in the parity fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildSessionVerdict {
    /// `scope['session_id']` was present.
    SessionIdFound,
    /// `scope['session_id']` was absent (Python would raise `KeyError`).
    SessionIdMissing,
    /// `create_session` forwarded only the four frozen constructor kwargs.
    SubagentCreate,
    /// `close` finished the execution and then closed the store.
    FinishThenClose,
    /// `close` skipped `finish` but still closed the store.
    CloseOnly,
    /// The owner returned a child row; scope and outbox were derived.
    ChildReserved,
    /// The owner refused because the delegation cap is full.
    RefusedDelegationCapacity,
    /// The owner refused because the delegation depth is too high.
    RefusedDelegationDepthExceeded,
    /// The owner refused for a reason without a dedicated message.
    RefusedUnknown,
    /// A malformed child reply has no usable execution-id suffix.
    ReservationIncomplete,
}

impl ChildSessionVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionIdFound => "session_id_found",
            Self::SessionIdMissing => "session_id_missing",
            Self::SubagentCreate => "subagent_create",
            Self::FinishThenClose => "finish_then_close",
            Self::CloseOnly => "close_only",
            Self::ChildReserved => "child_reserved",
            Self::RefusedDelegationCapacity => "refused_delegation_capacity",
            Self::RefusedDelegationDepthExceeded => "refused_delegation_depth_exceeded",
            Self::RefusedUnknown => "refused_unknown",
            Self::ReservationIncomplete => "reservation_incomplete",
        }
    }
}

/// Pure outcome of the `reserved_session_id` property.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionIdOutcome {
    pub verdict: ChildSessionVerdict,
    /// The injected value, or `null` when the key is absent.
    pub value: Value,
}

/// Pure render of the `super().create_session(...)` call.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CreateSessionCall {
    pub verdict: ChildSessionVerdict,
    pub session_id: String,
    /// Always `'subagent'`: the caller's source is deliberately discarded.
    pub source: String,
    pub model: Value,
    pub model_config: Option<Value>,
    pub system_prompt: Value,
}

/// Pure outcome of `ChildSessionStore.close`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CloseOutcome {
    pub verdict: ChildSessionVerdict,
    pub finish: bool,
    /// `super().close()` always runs, even when `finish` is skipped.
    pub close: bool,
}

/// Pure outcome of `reserve_child_store`'s spawn/guard decision.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReserveOutcome {
    pub verdict: ChildSessionVerdict,
    /// The injected `child.reserve` payload (`{"secret": ...}`).
    pub request: Value,
    /// The `ValueError` message for a refusal, `null` otherwise.
    pub message: Option<String>,
    /// The merged child scope for a successful reservation.
    pub scope: Option<Value>,
    /// The derived outbox path for a successful reservation.
    pub outbox: Option<String>,
}

/// Python truthiness over a JSON value, used by the `close` guard.
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(rows) => !rows.is_empty(),
    }
}

fn field_or_null(fields: &Value, key: &str) -> Value {
    fields.get(key).cloned().unwrap_or(Value::Null)
}

/// Pure port of the `reserved_session_id` property: read the injected scope.
pub fn reserved_session_id(facts: &ChildSessionFacts) -> SessionIdOutcome {
    match facts.scope.get("session_id") {
        Some(value) => SessionIdOutcome {
            verdict: ChildSessionVerdict::SessionIdFound,
            value: value.clone(),
        },
        None => SessionIdOutcome {
            verdict: ChildSessionVerdict::SessionIdMissing,
            value: Value::Null,
        },
    }
}

/// Pure decision core of `ChildSessionStore.create_session`: keep the owner's
/// `'subagent'` source, filter constructor config through the frozen key set,
/// and pass only `model`, `model_config` and `system_prompt` to the super call.
pub fn create_session_call(facts: &ChildSessionFacts) -> CreateSessionCall {
    let model_config = match facts.create_fields.get("model_config") {
        Some(Value::Object(rows)) => {
            let mut filtered = Map::new();
            for (key, value) in rows {
                if WORKER_CONSTRUCTOR_CONFIG_KEYS.contains(&key.as_str()) {
                    filtered.insert(key.clone(), value.clone());
                }
            }
            if filtered.is_empty() {
                None
            } else {
                Some(Value::Object(filtered))
            }
        }
        _ => None,
    };
    CreateSessionCall {
        verdict: ChildSessionVerdict::SubagentCreate,
        session_id: facts.create_session_id.clone(),
        source: "subagent".to_string(),
        model: field_or_null(&facts.create_fields, "model"),
        model_config,
        system_prompt: field_or_null(&facts.create_fields, "system_prompt"),
    }
}

/// Pure guard of `ChildSessionStore.close`: `finish` only while the outbox is
/// open and there is no failure; the super close is unconditional.
pub fn close_action(facts: &ChildSessionFacts) -> CloseOutcome {
    let finish = !facts.outbox_closed && !json_truthy(&facts.failure);
    CloseOutcome {
        verdict: if finish {
            ChildSessionVerdict::FinishThenClose
        } else {
            ChildSessionVerdict::CloseOnly
        },
        finish,
        close: true,
    }
}

/// Message the real helper raises for a refused reservation. Unknown reasons
/// use the generic prefix, exactly like `_REFUSALS.get(reason, prefix + reason)`.
pub fn refusal_message(reason: &str) -> Option<String> {
    match reason {
        REFUSAL_DELEGATION_CAPACITY => Some(REFUSAL_CAPACITY_MESSAGE.to_string()),
        REFUSAL_DELEGATION_DEPTH => Some(REFUSAL_DEPTH_MESSAGE.to_string()),
        other => Some(format!("{REFUSAL_UNKNOWN_PREFIX}{other}")),
    }
}

/// Pure spawn/guard core of `reserve_child_store`. The off-loop call has
/// already happened (its reply is injected) and the store is not constructed.
pub fn reserve_child(facts: &ChildSessionFacts) -> ReserveOutcome {
    let mut request = Map::new();
    request.insert("secret".to_string(), Value::String(facts.secret.clone()));
    let request = Value::Object(request);

    if let Some(reason) = facts.reserve_result.get("refused") {
        let reason = reason.as_str().unwrap_or_default();
        let verdict = match reason {
            REFUSAL_DELEGATION_CAPACITY => ChildSessionVerdict::RefusedDelegationCapacity,
            REFUSAL_DELEGATION_DEPTH => ChildSessionVerdict::RefusedDelegationDepthExceeded,
            _ => ChildSessionVerdict::RefusedUnknown,
        };
        return ReserveOutcome {
            verdict,
            request,
            message: refusal_message(reason),
            scope: None,
            outbox: None,
        };
    }

    let incomplete = ReserveOutcome {
        verdict: ChildSessionVerdict::ReservationIncomplete,
        request: request.clone(),
        message: None,
        scope: None,
        outbox: None,
    };
    let Some(child) = facts.reserve_result.get("child").and_then(Value::as_object) else {
        return incomplete;
    };
    // `dict(parent.scope, **child, secret=secret)` rejects a child that carries
    // the same keyword; report the malformed row instead of raising.
    if child.contains_key("secret") {
        return incomplete;
    }
    let Some(execution_id) = child.get("execution_id").and_then(Value::as_str) else {
        return incomplete;
    };
    let Some((_, suffix)) = execution_id.rsplit_once(':') else {
        return incomplete;
    };

    let mut scope = match &facts.parent_scope {
        Value::Object(rows) => rows.clone(),
        _ => Map::new(),
    };
    for (key, value) in child {
        scope.insert(key.clone(), value.clone());
    }
    scope.insert("secret".to_string(), Value::String(facts.secret.clone()));

    let outbox = if facts.outbox_parent.is_empty() {
        format!("child-{suffix}")
    } else {
        format!(
            "{}/child-{suffix}",
            facts.outbox_parent.trim_end_matches('/')
        )
    };
    ReserveOutcome {
        verdict: ChildSessionVerdict::ChildReserved,
        request,
        message: None,
        scope: Some(Value::Object(scope)),
        outbox: Some(outbox),
    }
}
