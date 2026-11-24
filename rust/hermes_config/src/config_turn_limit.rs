//! F1 config-turn-limit **pure helpers**: turn-budget normalization, unlimited
//! spelling handling, clamping and on-screen label decisions over injected facts.
//!
//! The pinned module `hermes_cli/config_turn_limit.py` contains one real helper
//! ([`turn_limit_label`]); the validation/clamping core it renders is the real
//! `hermes_cli/config.py::resolve_turn_limit` (with `TURN_LIMIT_UNLIMITED` and
//! `_UNLIMITED_SPELLINGS`). The optional ceiling is the clamp used by
//! `gateway/hosted_room_execution_policy.py::execution_policy_mapping`:
//! `min(resolve_turn_limit(agent.get("max_turns")), MAX_POLICY_ITERATIONS)`.
//! Only pure helpers are ported — no config file, `.env`, process environment,
//! clock, network, logger or plugin discovery is read.
//!
//! Python is unbounded-int; this port uses `i64` (`sys.maxsize` is `i64::MAX` on
//! the pinned 64-bit host). Out-of-`i64` numeric inputs saturate to the sentinel,
//! which is the same "unlimited" decision for every realistic config value.
//! Fixtures: `migration/fixtures/config_turn_limit.json` (generator
//! `migration/gen_config_turn_limit_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `hermes_cli.config.TURN_LIMIT_UNLIMITED` (`sys.maxsize` on the pinned host).
pub const TURN_LIMIT_UNLIMITED: i64 = i64::MAX;

/// `hermes_cli.config._UNLIMITED_SPELLINGS` (compared lowercased + trimmed).
pub const UNLIMITED_SPELLINGS: &[&str] = &[
    "none",
    "null",
    "unlimited",
    "infinite",
    "infinity",
    "inf",
    "∞",
    "-1",
    "0",
];

/// Every external fact the turn-limit decisions read. `raw` is the user value
/// (`agent.max_turns` from YAML or the `HERMES_MAX_ITERATIONS` bridge string);
/// `default` is the Python `default=` argument; `ceiling` is the injected upper
/// clamp (`None` = no hosted-room policy cap).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnLimitFacts {
    /// Raw value, kept as JSON so every Python input shape (bool, list, dict,
    /// float, string, `None`) can be exercised.
    pub raw: Value,
    /// Python `resolve_turn_limit(..., default=...)`.
    pub default: i64,
    /// Python `min(resolved, ceiling)` clamp, when a policy ceiling applies.
    pub ceiling: Option<i64>,
}

/// Full verdict of the pure turn-limit decision over [`TurnLimitFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnLimitVerdict {
    /// `resolve_turn_limit(raw, default)` — always >= 1 (or the sentinel).
    pub resolved: i64,
    /// `turn_limit_label(resolved)` — `"unlimited"` for the sentinel.
    pub label: String,
    /// `min(resolved, ceiling)` when a ceiling is injected, else `resolved`.
    pub clamped: i64,
    /// `resolved == TURN_LIMIT_UNLIMITED`.
    pub unlimited: bool,
}

/// Python `int(raw)` truncation for finite floats. Non-finite values are a
/// `ValueError` in Python (→ `default`); out-of-range values saturate to the
/// sentinel, matching the "unlimited" decision.
fn from_f64(value: f64) -> Option<i64> {
    if !value.is_finite() {
        return None;
    }
    if value >= i64::MAX as f64 || value <= i64::MIN as f64 {
        return Some(TURN_LIMIT_UNLIMITED);
    }
    Some(value.trunc() as i64)
}

/// Python `int(str)`: decimal digits with optional sign and underscores between
/// digits. Does not attempt float spellings — that is the second Python step.
fn parse_int(text: &str) -> Option<i64> {
    if let Ok(value) = text.parse::<i64>() {
        return Some(value);
    }
    if !text.contains('_') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut cleaned = String::with_capacity(text.len());
    for (index, byte) in bytes.iter().copied().enumerate() {
        if byte == b'_' {
            let before = index.checked_sub(1).and_then(|i| bytes.get(i)).copied();
            let after = bytes.get(index + 1).copied();
            if !before.is_some_and(|b| b.is_ascii_digit())
                || !after.is_some_and(|b| b.is_ascii_digit())
            {
                return None;
            }
            continue;
        }
        cleaned.push(char::from(byte));
    }
    cleaned.parse::<i64>().ok()
}

/// The Python `n <= 0 → TURN_LIMIT_UNLIMITED` floor.
fn normalize(n: i64) -> i64 {
    if n <= 0 { TURN_LIMIT_UNLIMITED } else { n }
}

/// Faithful port of `hermes_cli.config.resolve_turn_limit`:
/// `None`/bool/unsupported types → `default`; unlimited spellings → sentinel;
/// ints and numeric strings truncate toward zero; `<= 0` → sentinel.
pub fn resolve_turn_limit(raw: &Value, default: i64) -> i64 {
    match raw {
        Value::Null | Value::Bool(_) => default,
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                normalize(value)
            } else if number.as_u64().is_some() {
                TURN_LIMIT_UNLIMITED
            } else {
                number
                    .as_f64()
                    .and_then(from_f64)
                    .map_or(default, normalize)
            }
        }
        Value::String(text) => {
            let lowered = text.trim().to_lowercase();
            if lowered.is_empty() {
                return default;
            }
            if UNLIMITED_SPELLINGS.contains(&lowered.as_str()) {
                return TURN_LIMIT_UNLIMITED;
            }
            if let Some(value) = parse_int(&lowered) {
                return normalize(value);
            }
            lowered
                .parse::<f64>()
                .ok()
                .and_then(from_f64)
                .map_or(default, normalize)
        }
        Value::Array(_) | Value::Object(_) => default,
    }
}

/// `hermes_cli.config_turn_limit.turn_limit_label`: how a resolved limit reads
/// on screen in the CLI and TUI status lines.
pub fn turn_limit_label(limit: i64) -> String {
    if limit == TURN_LIMIT_UNLIMITED {
        "unlimited".to_string()
    } else {
        limit.to_string()
    }
}

/// Compose the normalization, the label and the hosted-room ceiling over one
/// injected fact bundle.
pub fn turn_limit_verdict(facts: &TurnLimitFacts) -> TurnLimitVerdict {
    let resolved = resolve_turn_limit(&facts.raw, facts.default);
    TurnLimitVerdict {
        clamped: facts
            .ceiling
            .map_or(resolved, |ceiling| resolved.min(ceiling)),
        label: turn_limit_label(resolved),
        resolved,
        unlimited: resolved == TURN_LIMIT_UNLIMITED,
    }
}
