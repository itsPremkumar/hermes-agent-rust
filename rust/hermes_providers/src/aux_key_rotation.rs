//! Pure auxiliary main-key rotation decision (F3 auxiliary key-rotation).
//!
//! Side-effect-free port of the *decision* half of
//! `agent/auxiliary_key_rotation.py::rotate_runtime_main_api_key` and its
//! dependency `agent/auxiliary_custom_credentials.py::_normalize_api_key`.
//!
//! The Python original reads a `ContextVar` published runtime and mutates its
//! `api_key` in place. Here every external fact is injected through
//! [`AuxRotationFacts`]: the runtime is a JSON snapshot, `old` is the revoked
//! key, and `new` is the replacement. The function returns a
//! [`AuxRotationVerdict`] with the resulting snapshot instead of mutating
//! shared state. There are no ContextVars, env/fs reads, clock calls, HTTP or
//! real secrets. Fixture parity lives in `tests/aux_key_rotation_parity.rs`.
//!
//! The named Python source exposes no separate "schedule" helper; the only
//! real helpers are the eligibility guard (`isinstance(runtime, dict)` and
//! `runtime.get("api_key") == old`) and the swap decision made from them. No
//! schedule logic is invented here. JSON has no callable keys, so a non-string
//! `new` normalizes to `""` (the Python branch for "anything else").

#![forbid(unsafe_code)]

use serde_json::Value;

/// Injected facts for one rotation decision.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxRotationFacts {
    /// Snapshot of the published main runtime (a JSON object in production).
    pub runtime: Value,
    /// The revoked key value that the runtime must still be carrying.
    pub old: Value,
    /// The replacement key value (a string is stripped; anything else → "").
    pub new: Value,
}

impl AuxRotationFacts {
    /// Build the facts from a compact JSON fixture object.
    pub fn from_facts(facts: &Value) -> Self {
        Self {
            runtime: facts["runtime"].clone(),
            old: facts["old"].clone(),
            new: facts["new"].clone(),
        }
    }
}

/// Result of a rotation decision over injected facts.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxRotationVerdict {
    /// `true` when the runtime is an object whose `api_key` still equals `old`.
    pub eligible: bool,
    /// `true` when the swap was applied (always equal to `eligible` today).
    pub changed: bool,
    /// `_normalize_api_key(new)`, computed for both eligible and ineligible cases.
    pub normalized_new: String,
    /// Post-decision runtime snapshot; unchanged when ineligible.
    pub runtime: Value,
}

/// Pure `_normalize_api_key`: a string is stripped, anything else is `""`.
/// Python's callable passthrough branch is unreachable for JSON-injected keys.
pub fn normalize_api_key(raw: &Value) -> String {
    match raw {
        Value::String(s) => s.trim().to_string(),
        _ => String::new(),
    }
}

/// Eligibility guard from `rotate_runtime_main_api_key`:
/// `isinstance(runtime, dict) and runtime.get("api_key") == old`.
/// A missing `api_key` is `None` in Python, so it matches a null `old`.
pub fn rotation_eligible(runtime: &Value, old: &Value) -> bool {
    let Some(map) = runtime.as_object() else {
        return false;
    };
    match map.get("api_key") {
        Some(current) => current == old,
        None => old.is_null(),
    }
}

/// Pure `rotate_runtime_main_api_key` over injected facts: swap `api_key` to
/// `normalize_api_key(new)` when the runtime is an object still carrying
/// `old`; otherwise return the runtime snapshot untouched.
pub fn rotate_runtime_main_api_key(facts: &AuxRotationFacts) -> AuxRotationVerdict {
    let normalized_new = normalize_api_key(&facts.new);
    let eligible = rotation_eligible(&facts.runtime, &facts.old);
    if !eligible {
        return AuxRotationVerdict {
            eligible,
            changed: false,
            normalized_new,
            runtime: facts.runtime.clone(),
        };
    }
    let mut runtime = facts.runtime.clone();
    if let Some(map) = runtime.as_object_mut() {
        map.insert("api_key".to_string(), Value::String(normalized_new.clone()));
    }
    AuxRotationVerdict {
        eligible,
        changed: true,
        normalized_new,
        runtime,
    }
}
