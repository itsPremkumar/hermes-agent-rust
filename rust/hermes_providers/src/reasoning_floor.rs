//! Pure auxiliary reasoning-floor decisions (F3), ported from
//! `agent/auxiliary_reasoning_floor.py`.
//!
//! This module covers the decisions *other* than
//! [`crate::aux_fallback_recovery::with_reasoning_floor`] (which already lifts a
//! whole wire request and must not be duplicated here): the disabled-effort
//! threshold, the config step-up, the endpoint route key, and the two
//! model/route gates that decide whether a disabled config is lifted up front.
//!
//! Three collaborators from the Python source are deliberately injected instead
//! of reached: `urlparse` (a local, dependency-free mirror of the two fields it
//! reads), the route's `/v1/models` catalog lookup ([`ReasoningFloorFacts::catalog_caps`])
//! and the in-process set written by `remember_reasoning_floor`
//! ([`ReasoningFloorFacts::floor_learned`]). The catalog warm is a background
//! side effect that never changes the return value, so it has no fact here.
//! No clock, env, filesystem, network, credentials or LLM read occurs.
//!
//! Fixture parity lives in `tests/reasoning_floor_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// Python `_DISABLED_EFFORTS` (the "thinking OFF" wire values).
const DISABLED_EFFORTS: [&str; 5] = ["none", "off", "disabled", "false", "0"];

/// Python `_NOUS_PROVIDERS`.
const NOUS_PROVIDERS: [&str; 3] = ["nous", "nous-portal", "nousresearch"];

/// Declared facts standing in for everything the Python helpers read from the
/// route or from process state. Nothing here is discovered by this crate.
#[derive(Debug, Clone, PartialEq)]
pub struct ReasoningFloorFacts {
    /// The caller's `reasoning_config` (Python's `Any`, carried as a JSON value).
    pub reasoning_config: Value,
    /// Python `provider`, already the caller's value.
    pub provider: Option<String>,
    /// Python `base_url`, already the caller's value.
    pub base_url: Option<String>,
    /// Python `model`, used in the remembered `(route, model)` key.
    pub model: Option<String>,
    /// Membership of [`floor_pair_key`] in the set `remember_reasoning_floor`
    /// writes, i.e. an earlier stepped-up retry on this route/model succeeded.
    pub floor_learned: bool,
    /// Result of the route's cache-only `lookup(model)`; `None` covers both a
    /// missing entry and a lookup failure (which Python treats identically).
    pub catalog_caps: Option<Value>,
}

/// The branch `known_reasoning_floor` took, carrying the config it returned.
#[derive(Debug, Clone, PartialEq)]
pub enum FloorVerdict {
    /// The config was not a disabled one; returned unchanged.
    NotDisabled(Value),
    /// Disabled, but neither learned nor catalog-mandatory; returned unchanged.
    NotKnown(Value),
    /// Lifted because this `(route, model)` was remembered from an earlier 400.
    LearnedFloor(Value),
    /// Lifted because the route catalog flags the model `reasoning.mandatory`.
    CatalogMandatory(Value),
}

impl FloorVerdict {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotDisabled(_) => "not_disabled",
            Self::NotKnown(_) => "not_known",
            Self::LearnedFloor(_) => "learned_floor",
            Self::CatalogMandatory(_) => "catalog_mandatory",
        }
    }

    /// The config Python returned from `known_reasoning_floor`.
    pub fn config(&self) -> &Value {
        match self {
            Self::NotDisabled(value)
            | Self::NotKnown(value)
            | Self::LearnedFloor(value)
            | Self::CatalogMandatory(value) => value,
        }
    }

    /// True when the disabled config was stepped up to the floor.
    pub fn lifts_floor(&self) -> bool {
        matches!(self, Self::LearnedFloor(_) | Self::CatalogMandatory(_))
    }
}

// ── the two fields of `urlparse` this module reads ────────────────────────────

/// Python `urlparse(input).netloc` (empty when there is no `//` authority),
/// with CPython's removal of ASCII tab/newline/carriage-return first.
fn url_netloc(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .filter(|c| *c != '\t' && *c != '\r' && *c != '\n')
        .collect();
    let trimmed = cleaned.trim();
    let mut rest = trimmed;
    if let Some(colon) = rest.find(':') {
        let scheme = &rest[..colon];
        let valid = !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'-' || c == b'.');
        if valid {
            rest = &rest[colon + 1..];
        }
    }
    let Some(after) = rest.strip_prefix("//") else {
        return String::new();
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    after[..end].to_string()
}

/// Python `urlparse(...).hostname` on a netloc: userinfo dropped, port dropped,
/// IPv6 brackets removed, lowercased. Unlike `base_url_hostname` this keeps a
/// trailing FQDN dot, because the source compares the raw `.hostname`.
fn hostname_of(netloc: &str) -> String {
    let hostinfo = netloc
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(netloc);
    let token = match hostinfo.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or(bracketed),
        None => hostinfo.split(':').next().unwrap_or(hostinfo),
    };
    token.to_lowercase()
}

/// Python `str(value or "").strip().lower() in _DISABLED_EFFORTS`.
pub fn is_disabled_effort(value: Option<&str>) -> bool {
    let normalized = value.unwrap_or("").trim().to_lowercase();
    DISABLED_EFFORTS.contains(&normalized.as_str())
}

/// `agent.auxiliary_reasoning_floor._is_disabled`: identity check, so an integer
/// `0` is NOT a disabled config (only the boolean `false` is).
pub fn is_disabled(value: &Value) -> bool {
    matches!(value, Value::Object(map) if map.get("enabled") == Some(&Value::Bool(false)))
}

fn floored_config() -> Value {
    let mut config = serde_json::Map::new();
    config.insert("enabled".to_string(), Value::Bool(true));
    config.insert(
        "effort".to_string(),
        Value::String(crate::REASONING_FLOOR_EFFORT.to_string()),
    );
    Value::Object(config)
}

/// Python `floor_reasoning_config`: a disabled config is replaced by the floor
/// config; anything else is returned as-is (including non-object values).
pub fn floor_reasoning_config(value: &Value) -> Value {
    if is_disabled(value) {
        floored_config()
    } else {
        value.clone()
    }
}

/// Python `_route_key`: endpoint `host:port` when a base URL has an authority
/// (a base URL override turns a named provider into `custom`), else the provider
/// name; both lowercased.
pub fn route_key(provider: Option<&str>, base_url: Option<&str>) -> String {
    let netloc = url_netloc(base_url.unwrap_or("")).to_lowercase();
    if !netloc.is_empty() {
        return netloc;
    }
    provider.unwrap_or("").trim().to_lowercase()
}

/// The key `remember_reasoning_floor` adds to `_FLOORED_ROUTES`:
/// `(route_key(provider, base_url), str(model or ""))`.
pub fn floor_pair_key(
    provider: Option<&str>,
    base_url: Option<&str>,
    model: Option<&str>,
) -> (String, String) {
    (
        route_key(provider, base_url),
        model.unwrap_or("").to_string(),
    )
}

/// Python truthiness of a JSON value, used by the catalog's
/// `bool(caps and caps.get("mandatory"))`.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// `agent.auxiliary_reasoning_floor._catalog_marks_mandatory`: the cache-only
/// model/route gate, with the catalog lookup result injected. The background
/// warm is omitted because Python returns `False` before it could matter.
pub fn catalog_marks_mandatory(facts: &ReasoningFloorFacts) -> bool {
    let provider_norm = facts
        .provider
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let host = hostname_of(&url_netloc(facts.base_url.as_deref().unwrap_or("")));
    let openrouter = provider_norm == "openrouter"
        || host == "openrouter.ai"
        || host.ends_with(".openrouter.ai");
    if !openrouter && !NOUS_PROVIDERS.contains(&provider_norm.as_str()) {
        return false;
    }
    let caps = facts
        .catalog_caps
        .as_ref()
        .filter(|value| matches!(value, Value::Object(_)) && py_truthy(value));
    caps.and_then(|value| value.get("mandatory"))
        .is_some_and(py_truthy)
}

/// `agent.auxiliary_reasoning_floor.known_reasoning_floor`: a disabled config is
/// lifted to the floor when this route/model was remembered from an earlier 400
/// (checked first, short-circuiting the catalog) or the route catalog flags the
/// model `reasoning.mandatory`. `task` is log-only in Python and has no effect.
pub fn known_reasoning_floor(facts: &ReasoningFloorFacts) -> FloorVerdict {
    if !is_disabled(&facts.reasoning_config) {
        return FloorVerdict::NotDisabled(facts.reasoning_config.clone());
    }
    if facts.floor_learned {
        return FloorVerdict::LearnedFloor(floor_reasoning_config(&facts.reasoning_config));
    }
    if catalog_marks_mandatory(facts) {
        return FloorVerdict::CatalogMandatory(floor_reasoning_config(&facts.reasoning_config));
    }
    FloorVerdict::NotKnown(facts.reasoning_config.clone())
}
