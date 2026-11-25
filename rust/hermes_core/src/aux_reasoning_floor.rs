//! Pure auxiliary reasoning-effort floor decisions (F4), ported from
//! `agent/auxiliary_reasoning_floor.py`.
//!
//! Every one of the seven real defs is represented here as a decision over the
//! injected facts in [`ReasoningFloorFacts`]:
//!
//! * [`route_key`] — `_route_key` (`:33-36`): endpoint `host:port` when a base
//!   URL has an authority, else the stripped/lowercased provider name.
//! * [`is_disabled`] / [`floor_reasoning_config`] — `_is_disabled` (`:39-40`) and
//!   `floor_reasoning_config` (`:43-47`): only the boolean `False` is a disabled
//!   config (integer `0` is not), and it is lifted to
//!   `{"enabled": true, "effort": "low"}`; anything else is returned as-is.
//! * [`with_reasoning_floor`] — `with_reasoning_floor` (`:50-71`): the three
//!   thinking-OFF wire encodings (top-level `reasoning_effort`, private
//!   `_reasoning_config`, `extra_body.reasoning`) lifted to the floor; `None`
//!   when nothing changed, so a ladder never re-sends an unchanged request.
//! * [`remember_pair`] — the decision core of `remember_reasoning_floor`
//!   (`:74-79`): the `(route, model)` pair that would be added to the process
//!   memo. `model` comes from `rejected_kwargs["model"]`, not the `model`
//!   argument — the memo itself is an injected, sorted fact, never written here.
//! * [`catalog_marks_mandatory`] — `_catalog_marks_mandatory` (`:85-106`): the
//!   OpenRouter/Nous `/v1/models` gate, with the cache-only `lookup(model)`
//!   result injected; the background warm never changes the return value.
//! * [`known_reasoning_floor`] — `known_reasoning_floor` (`:109-126`): the
//!   learn/mandatory composition; `task` is log-only in Python and has no
//!   effect on the verdict.
//!
//! No clock, env, config, filesystem, network, credentials, LLM, catalog warm
//! or process-global memo write occurs here. Set-derived memo rows are sorted
//! in [`ReasoningFloorFacts::from_value`] so replay is byte-stable.
//!
//! # PARTIAL by design
//!
//! Only the pure decision surface is ported. The `urlparse` call, the model
//! catalog lookup/warm and the `_FLOORED_ROUTES` process memo are injected facts;
//! the logger is dropped. Python's `str()` on JSON containers uses its own
//! spacing (`[1, 2]` vs compact serde output) — irrelevant for the disabled-effort
//! membership test, which only compares scalar strings.
//!
//! # OVERLAP (reported honestly)
//!
//! This is the same Python surface already partly ported by
//! `hermes_providers::reasoning_floor` (route key, config step-up, catalog gate,
//! learn gate) and `hermes_providers::aux_fallback_recovery::with_reasoning_floor`
//! (request lift). This module is a self-contained `hermes_core` replay of all
//! seven defs together; it does not replace or call those crates.
//!
//! Fixture parity lives in `tests/aux_reasoning_floor_parity.rs`.

use serde::Serialize;
use serde_json::{Map, Value};

/// Python `REASONING_FLOOR_EFFORT` — the lowest effort every reasoning wire accepts.
pub const REASONING_FLOOR_EFFORT: &str = "low";

/// Python `_DISABLED_EFFORTS` (the "thinking OFF" wire values).
const DISABLED_EFFORTS: [&str; 5] = ["none", "off", "disabled", "false", "0"];

/// Python `_NOUS_PROVIDERS` — the providers whose catalog is consulted for the
/// `reasoning.mandatory` flag.
const NOUS_PROVIDERS: [&str; 3] = ["nous", "nous-portal", "nousresearch"];

/// Every external fact the decision layer reads. Nothing here is discovered
/// from process state, the environment or a provider registry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReasoningFloorFacts {
    /// Caller's `reasoning_config` (Python `Any`, carried as a JSON value).
    pub reasoning_config: Value,
    /// The `kwargs` dict handed to `with_reasoning_floor`.
    pub kwargs: Value,
    /// Python `provider` (`Optional[str]`), already resolved by the caller.
    pub provider: Option<String>,
    /// Python `base_url` (`Optional[str]`), already resolved by the caller.
    pub base_url: Option<String>,
    /// Python `model` argument of `known_reasoning_floor` (`Optional[str]`).
    pub model: Option<String>,
    /// Python `task`, log-only; accepted for signature parity.
    pub task: Option<String>,
    /// The `rejected_kwargs` dict whose `model` the memo writer records.
    pub rejected_kwargs: Value,
    /// Injected rows of the `_FLOORED_ROUTES` set, sorted; membership drives the
    /// learned-floor branch of `known_reasoning_floor`.
    pub floor_routes: Vec<[String; 2]>,
    /// Injected cache-only `lookup(model)` result; `None` covers a missing entry
    /// and a lookup failure (Python treats both identically).
    pub catalog_caps: Option<Value>,
}

impl ReasoningFloorFacts {
    /// Build the facts from a compact JSON fixture object. Missing/wrong-typed
    /// optional fields take Python's defaults: `provider`/`base_url`/`model`/
    /// `task`/`catalog_caps` become `None`, the dict facts become `{}`, a missing
    /// `reasoning_config` becomes `null` (not disabled), and a missing memo set
    /// becomes empty. Set-derived memo rows are sorted; no `unwrap`/`expect`.
    pub fn from_value(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let object = |key: &str| -> Value {
            value
                .get(key)
                .filter(|entry| entry.is_object())
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()))
        };
        let mut floor_routes: Vec<[String; 2]> = value
            .get("floor_routes")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let cells = row.as_array()?;
                        let [route, model] = cells.as_slice() else {
                            return None;
                        };
                        Some([route.as_str()?.to_string(), model.as_str()?.to_string()])
                    })
                    .collect()
            })
            .unwrap_or_default();
        floor_routes.sort();
        Self {
            reasoning_config: value
                .get("reasoning_config")
                .cloned()
                .unwrap_or(Value::Null),
            kwargs: object("kwargs"),
            provider: text("provider"),
            base_url: text("base_url"),
            model: text("model"),
            task: text("task"),
            rejected_kwargs: object("rejected_kwargs"),
            floor_routes,
            catalog_caps: value
                .get("catalog_caps")
                .filter(|entry| !entry.is_null())
                .cloned(),
        }
    }
}

/// The composed output of one reasoning-floor decision over
/// [`ReasoningFloorFacts`]. Field names are the fixture's `expected` keys, so
/// `serde_json::to_value` of this struct is directly comparable to the recorded
/// Python outcome.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReasoningFloorVerdict {
    /// `_route_key(provider, base_url)`.
    pub route_key: String,
    /// `_is_disabled(reasoning_config)`.
    pub is_disabled: bool,
    /// `floor_reasoning_config(reasoning_config)`.
    pub floored_config: Value,
    /// `with_reasoning_floor(kwargs)`; `None` is Python's "nothing changed".
    pub with_floor: Option<Value>,
    /// The `(route, model)` pair the memo writer would add.
    pub remember_pair: [String; 2],
    /// `_catalog_marks_mandatory(provider, base_url, model)`.
    pub catalog_mandatory: bool,
    /// `known_reasoning_floor(reasoning_config, provider, base_url, model, task)`.
    pub known_floor: Value,
}

// ── small Python-semantics helpers ────────────────────────────────────────────

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`,
/// `null` are falsy), used by `bool(caps and caps.get("mandatory"))`.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str(value)` for the scalar shapes the effort test coerces.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// Python `str(value or "")` — falsy values become the empty string.
fn py_str_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if py_truthy(value) => py_str(value),
        _ => String::new(),
    }
}

fn is_scheme_prefix(prefix: &str) -> bool {
    let mut chars = prefix.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {
            chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        _ => false,
    }
}

/// The authority of `urllib.parse.urlparse(url).netloc`: only a leading `//`
/// after an optional valid scheme introduces a netloc; it ends at the first
/// `/`, `?` or `#`. CPython first strips ASCII tab/newline/carriage-return.
fn url_netloc(url: &str) -> String {
    let cleaned: String = url
        .chars()
        .filter(|c| !matches!(*c, '\t' | '\r' | '\n'))
        .collect();
    let trimmed = cleaned.trim();
    let rest = match trimmed.find(':') {
        Some(idx) if is_scheme_prefix(&trimmed[..idx]) => &trimmed[idx + 1..],
        _ => trimmed,
    };
    let Some(authority) = rest.strip_prefix("//") else {
        return String::new();
    };
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    authority[..end].to_string()
}

/// Python `urlparse(...).hostname` on a netloc: userinfo dropped, port dropped,
/// IPv6 brackets removed, lowercased (a trailing FQDN dot is kept, as Python does).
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

// ── the seven ported helpers ──────────────────────────────────────────────────

/// Literal port of `_route_key`.
pub fn route_key(provider: Option<&str>, base_url: Option<&str>) -> String {
    let netloc = url_netloc(base_url.unwrap_or("")).to_lowercase();
    if !netloc.is_empty() {
        netloc
    } else {
        provider.unwrap_or("").trim().to_lowercase()
    }
}

/// The key `remember_reasoning_floor` writes:
/// `(route_key(provider, base_url), str(rejected_kwargs.get("model") or ""))`.
pub fn floor_pair_key(
    provider: Option<&str>,
    base_url: Option<&str>,
    rejected_kwargs: &Value,
) -> [String; 2] {
    [
        route_key(provider, base_url),
        py_str_or_empty(rejected_kwargs.get("model")),
    ]
}

/// Literal port of `_is_disabled`: identity check, so an integer `0` is NOT a
/// disabled config (only the boolean `false` is).
pub fn is_disabled(value: &Value) -> bool {
    matches!(value, Value::Object(map) if map.get("enabled") == Some(&Value::Bool(false)))
}

fn floored_config() -> Value {
    let mut config = Map::new();
    config.insert("enabled".to_string(), Value::Bool(true));
    config.insert(
        "effort".to_string(),
        Value::String(REASONING_FLOOR_EFFORT.to_string()),
    );
    Value::Object(config)
}

/// Literal port of `floor_reasoning_config`: a disabled config is replaced by
/// the floor config; anything else (including non-object values) is returned as-is.
pub fn floor_reasoning_config(value: &Value) -> Value {
    if is_disabled(value) {
        floored_config()
    } else {
        value.clone()
    }
}

/// Python `str(value).strip().lower() in _DISABLED_EFFORTS` — the exact
/// expression inside `with_reasoning_floor` (note: no `or ""`; `str(None)` is
/// `"None"`, `str(0)` is `"0"`).
fn effort_is_disabled(value: &Value) -> bool {
    let normalized = py_str(value).trim().to_lowercase();
    DISABLED_EFFORTS.contains(&normalized.as_str())
}

/// Standalone form of the disabled-effort threshold for direct callers. `None`
/// stands for Python's `.get("reasoning_effort", "")` default.
pub fn is_disabled_effort(value: Option<&str>) -> bool {
    DISABLED_EFFORTS.contains(&value.unwrap_or("").trim().to_lowercase().as_str())
}

/// Literal port of `with_reasoning_floor`: lift every thinking-OFF encoding to
/// the floor; return `None` when nothing was disabled. The three decisions are
/// computed before the single mutable pass, matching Python's copy-then-edit.
pub fn with_reasoning_floor(kwargs: &Value) -> Option<Value> {
    let mut retry = kwargs.clone();
    let top_disabled = retry
        .get("reasoning_effort")
        .is_some_and(effort_is_disabled);
    let lifted_private = retry
        .get("_reasoning_config")
        .filter(|value| is_disabled(value))
        .map(floor_reasoning_config);
    let lifted_extra = retry
        .get("extra_body")
        .and_then(Value::as_object)
        .and_then(|extra| {
            let reasoning = extra.get("reasoning");
            let hit = reasoning.is_some_and(is_disabled)
                || reasoning
                    .and_then(Value::as_object)
                    .and_then(|config| config.get("effort"))
                    .is_some_and(effort_is_disabled);
            if hit { Some(extra.clone()) } else { None }
        });

    let mut changed = false;
    if let Some(fields) = retry.as_object_mut() {
        if top_disabled {
            fields.insert(
                "reasoning_effort".to_string(),
                Value::String(REASONING_FLOOR_EFFORT.to_string()),
            );
            changed = true;
        }
        if let Some(config) = lifted_private {
            fields.insert("_reasoning_config".to_string(), config);
            changed = true;
        }
        if let Some(mut extra) = lifted_extra {
            extra.insert("reasoning".to_string(), floored_config());
            fields.insert("extra_body".to_string(), Value::Object(extra));
            changed = true;
        }
    }
    if changed { Some(retry) } else { None }
}

/// Decision core of `remember_reasoning_floor`: the `(route, model)` pair it
/// adds to `_FLOORED_ROUTES`. The set itself is injected, never mutated here.
pub fn remember_pair(facts: &ReasoningFloorFacts) -> [String; 2] {
    floor_pair_key(
        facts.provider.as_deref(),
        facts.base_url.as_deref(),
        &facts.rejected_kwargs,
    )
}

/// Literal port of `_catalog_marks_mandatory` with the catalog lookup result
/// injected. The background warm is omitted because Python returns `False`
/// before it could matter.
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
        .filter(|value| value.is_object() && py_truthy(value));
    caps.and_then(|value| value.get("mandatory"))
        .is_some_and(py_truthy)
}

/// Literal port of `known_reasoning_floor`: a disabled config is lifted when
/// this `(route, model)` was learned from an earlier 400 (checked first,
/// short-circuiting the catalog) or the route catalog flags the model
/// `reasoning.mandatory`; otherwise it is returned unchanged. `task` is log-only.
pub fn known_reasoning_floor(facts: &ReasoningFloorFacts) -> Value {
    if !is_disabled(&facts.reasoning_config) {
        return facts.reasoning_config.clone();
    }
    let learned_key = [
        route_key(facts.provider.as_deref(), facts.base_url.as_deref()),
        facts.model.as_deref().unwrap_or("").to_string(),
    ];
    let learned = facts.floor_routes.iter().any(|row| row == &learned_key);
    if learned || catalog_marks_mandatory(facts) {
        floor_reasoning_config(&facts.reasoning_config)
    } else {
        facts.reasoning_config.clone()
    }
}

/// Compose the full reasoning-floor verdict over one injected fact bundle.
pub fn reasoning_floor_verdict(facts: &ReasoningFloorFacts) -> ReasoningFloorVerdict {
    ReasoningFloorVerdict {
        route_key: route_key(facts.provider.as_deref(), facts.base_url.as_deref()),
        is_disabled: is_disabled(&facts.reasoning_config),
        floored_config: floor_reasoning_config(&facts.reasoning_config),
        with_floor: with_reasoning_floor(&facts.kwargs),
        remember_pair: remember_pair(facts),
        catalog_mandatory: catalog_marks_mandatory(facts),
        known_floor: known_reasoning_floor(facts),
    }
}
