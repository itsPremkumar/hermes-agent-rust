//! Pure auxiliary profile-gate decisions (F3).
//!
//! Ports the decision layer of `agent/auxiliary_profile_gates.py` only. That
//! module has exactly two helpers and one constant (verified by grep):
//!   * `PROFILE_REASONING_KEYS` — the reasoning wire-control key set.
//!   * `contains_profile_reasoning_fields` — a recursive, dict-only membership
//!     test over that set (the "profile/task key check").
//!   * `profile_forwards_max_tokens` — a bool gate whose provider lookup is
//!     impure (lazy plugin discovery), so its outcome is injected as facts.
//!
//! No clock, env, filesystem, network, credential or LLM read happens here.
//! The one impure seam (`get_provider_profile(provider_norm)`) is modelled by
//! three injected booleans: `lookup_ok` (discovery did not raise),
//! `profile_present` (the profile is not `None`) and `forwards_max_tokens`
//! (the profile's declared attribute). Fixture parity is recorded by
//! `migration/gen_aux_profile_gates_fixtures.py` and replayed in
//! `tests/aux_profile_gates_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// `agent.auxiliary_profile_gates.PROFILE_REASONING_KEYS`.
pub const PROFILE_REASONING_KEYS: [&str; 10] = [
    "reasoning",
    "reasoning_effort",
    "thinking",
    "thinking_config",
    "thinkingconfig",
    "thinking_budget",
    "thinkingbudget",
    "enable_thinking",
    "think",
    "verbosity",
];

/// The inline rule in `contains_profile_reasoning_fields`:
/// `str(key).strip().lower() in PROFILE_REASONING_KEYS`.
pub fn is_profile_reasoning_key(key: &str) -> bool {
    let normalized = key.trim().to_lowercase();
    PROFILE_REASONING_KEYS.contains(&normalized.as_str())
}

/// Port of `contains_profile_reasoning_fields`: non-dicts are `False`; each dict
/// key is normalized against the reasoning-key set and nested values recurse.
pub fn contains_profile_reasoning_fields(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.iter().any(|(key, nested)| {
        is_profile_reasoning_key(key) || contains_profile_reasoning_fields(nested)
    })
}

/// Port of the pure outcome of `profile_forwards_max_tokens`:
/// `profile is not None and bool(profile.forwards_max_tokens)`, with the Python
/// `except Exception: return False` path folded into `lookup_ok == false`.
pub fn profile_forwards_max_tokens(lookup_ok: bool, profile_present: bool, forwards: bool) -> bool {
    lookup_ok && profile_present && forwards
}

/// All injected inputs for the combined gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxProfileFacts<'a> {
    /// The payload tested by `contains_profile_reasoning_fields`.
    pub payload: &'a Value,
    /// Provider name identity; recorded for fixture fidelity. The decision is
    /// fully injected through the three flags below.
    pub provider_norm: &'a str,
    /// `get_provider_profile(provider_norm)` did not raise.
    pub profile_lookup_ok: bool,
    /// The lookup returned a profile (not `None`).
    pub profile_present: bool,
    /// The profile declares `forwards_max_tokens = True`.
    pub profile_forwards_max_tokens: bool,
}

/// The two gate outcomes the Python module exposes, combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuxProfileVerdict {
    pub contains_reasoning_fields: bool,
    pub forwards_max_tokens: bool,
}

impl AuxProfileVerdict {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(self) -> &'static str {
        match (self.contains_reasoning_fields, self.forwards_max_tokens) {
            (false, false) => "none",
            (true, false) => "reasoning_only",
            (false, true) => "max_tokens_only",
            (true, true) => "both",
        }
    }
}

/// Evaluate both gates against the injected facts.
pub fn evaluate(facts: &AuxProfileFacts<'_>) -> AuxProfileVerdict {
    AuxProfileVerdict {
        contains_reasoning_fields: contains_profile_reasoning_fields(facts.payload),
        forwards_max_tokens: profile_forwards_max_tokens(
            facts.profile_lookup_ok,
            facts.profile_present,
            facts.profile_forwards_max_tokens,
        ),
    }
}
