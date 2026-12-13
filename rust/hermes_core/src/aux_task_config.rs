//! Pure auxiliary-task config resolution (F4).
//!
//! Side-effect-free port of the decision layer in
//! `agent/auxiliary_task_config.py`: the read-time resolution of an
//! `auxiliary.<task>` block. Every external read is injected through
//! [`TaskConfigFacts`] — the auxiliary section, plugin-registered task entries,
//! the `inherit_from` results and the operator's `allow_task_override` grant.
//! There is no config loader, context var, filesystem, environment, clock,
//! network, logging or credential lookup here.
//!
//! # What is ported (with source citations)
//!
//! * [`authoritative_auxiliary_task`] — `authoritative_auxiliary_task`
//!   (`:41-42`). The Python marker wraps a `str`; its string value is unchanged,
//!   which is the only part that reaches the config lookup. The stripping of
//!   route fields happens in [`auxiliary_task_config`], matching `:54-56`.
//! * [`core_rooted`] — `_core_rooted` (`:93-102`): walks the injected plugin
//!   `inherit_from` chain to ask whether the base takes its route from a core
//!   `auxiliary.<block>`; cycles end the walk just as the Python `seen` set does.
//! * [`holds_task_override`] — `_holds_task_override` (`:105-109`): only a
//!   *string* plugin id can hold the operator's `allow_task_override` grant.
//!   The trust-policy lookup is injected as a boolean fact.
//! * [`route_is_pinned`] / [`layer_over_inherited`] — `_layer_over_inherited`
//!   (`:123-142`): an "auto"/empty route is a request to follow the base; a
//!   pinned provider/model/base_url takes the *whole* route from the task's own
//!   block. Non-route keys override per key, and only `""` is dropped.
//! * [`auxiliary_task_config`] / [`TaskConfigVerdict`] — the composed
//!   `_get_auxiliary_task_config` / `_task_config` cascade (`:45-90`): plugin
//!   defaults layer *under* the user block, `inherit_from` resolves against the
//!   base task's effective config, a core-rooted route is stripped unless the
//!   operator granted `allow_task_override`, and circular inheritance falls
//!   back to the task's own block (`:79-83`). The warning log is dropped.
//!
//! Fixture parity lives in `tests/aux_task_config_parity.rs`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

/// Route fields that travel as one unit (`:115-116`). A provider pinned on an
/// inheriting task must never pick up the base's `base_url`/`api_key`.
pub const AUX_ROUTE_KEYS: [&str; 8] = [
    "provider",
    "model",
    "base_url",
    "api_key",
    "api_mode",
    "key_env",
    "api_key_env",
    "reasoning_effort",
];

/// The route plus the steering fields a plugin task inherits only when the
/// operator granted `allow_task_override` (`:120`).
pub const INHERITED_ROUTE_KEYS: [&str; 10] = [
    "provider",
    "model",
    "base_url",
    "api_key",
    "api_mode",
    "key_env",
    "api_key_env",
    "reasoning_effort",
    "extra_body",
    "fallback_chain",
];

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// Python truthiness of a JSON value (empty containers/strings, `0`, `false`,
/// `null` are falsy).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str(value)` for the scalar shapes config keys use.
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value)
            .unwrap_or_default()
            .replace('"', "'"),
    }
}

/// Python `str(value or "")` — falsy values (including `None`) become `""`.
fn py_str_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if py_truthy(value) => py_str(value),
        _ => String::new(),
    }
}

/// One plugin-registered auxiliary task entry, as injected facts. Mirrors the
/// `get_plugin_auxiliary_tasks()` wire shape: `defaults`, `inherit_from`,
/// `plugin`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginEntryFacts {
    pub defaults: Value,
    pub inherit_from: Option<String>,
    /// Kept as `Value` so a non-string id (which cannot hold a grant) is
    /// representable, exactly as `isinstance(plugin_id, str)` requires.
    pub plugin: Value,
}

impl PluginEntryFacts {
    fn from_value(value: &Value) -> Self {
        let defaults = value
            .get("defaults")
            .filter(|entry| entry.is_object())
            .cloned()
            .unwrap_or_else(empty_object);
        let inherit_from = value
            .get("inherit_from")
            .and_then(Value::as_str)
            .map(str::to_string);
        let plugin = value.get("plugin").cloned().unwrap_or(Value::Null);
        Self {
            defaults,
            inherit_from,
            plugin,
        }
    }
}

/// Every external fact the cascade reads. Nothing is derived from process state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskConfigFacts {
    /// The task being resolved (Python's `task` argument; `""` short-circuits).
    pub task: String,
    /// Whether the task is an `AuthoritativeAuxiliaryTask` (`:54`).
    pub task_is_authoritative: bool,
    /// The already-loaded `auxiliary` section (the `session_auxiliary_scope`
    /// value or the loaded config's `auxiliary` block). Non-dict becomes `{}`.
    pub auxiliary: Value,
    /// Plugin-registered auxiliary task entries, keyed by task name.
    pub plugin_entries: BTreeMap<String, PluginEntryFacts>,
    /// Injected answer of `_holds_task_override`'s trust-policy lookup.
    pub allow_task_override: bool,
}

impl TaskConfigFacts {
    /// Build the facts from a compact JSON fixture object. Missing or wrong-typed
    /// fields fall back to Python's falsy/empty defaults; there is no
    /// `unwrap`/`expect` on a production path.
    pub fn from_value(value: &Value) -> Self {
        let auxiliary = value
            .get("auxiliary")
            .filter(|entry| entry.is_object())
            .cloned()
            .unwrap_or_else(empty_object);
        let mut plugin_entries = BTreeMap::new();
        if let Some(entries) = value.get("plugin_entries").and_then(Value::as_object) {
            for (key, entry) in entries {
                plugin_entries.insert(key.clone(), PluginEntryFacts::from_value(entry));
            }
        }
        Self {
            task: value
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            task_is_authoritative: value
                .get("task_is_authoritative")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            auxiliary,
            plugin_entries,
            allow_task_override: value
                .get("allow_task_override")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// Full verdict of one `auxiliary.<task>` read over [`TaskConfigFacts`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskConfigVerdict {
    /// The resolved config dict (`_get_auxiliary_task_config`'s return).
    pub config: Value,
    /// Whether the task's own block pins a route (drives the whole-route merge).
    pub pinned: bool,
    /// The injected `route_authoritative` marker (`getattr` at `:54`).
    pub route_authoritative: bool,
    /// The base task followed through `inherit_from`, if any.
    pub inherited_from: Option<String>,
    /// True if a circular `inherit_from` chain was detected (`:79-81`).
    pub circular_inheritance: bool,
    /// Whether the inherited route survived (core-rooted routes need a grant).
    pub inherited_route: bool,
    /// `_core_rooted(inherit_from, entries)` over the injected chain.
    pub core_rooted: bool,
    /// `_holds_task_override(entry.plugin)` over the injected grant.
    pub holds_override: bool,
    /// `str(authoritative_auxiliary_task(task))`.
    pub authoritative_name: String,
}

/// Literal port of `authoritative_auxiliary_task` (`:41-42`). The marker is a
/// `str` subclass, so its string value is exactly `task` in both branches; the
/// behavioural difference (stripping route fields) is in [`auxiliary_task_config`].
pub fn authoritative_auxiliary_task(task: &str) -> String {
    task.to_string()
}

/// Literal port of `_core_rooted` (`:93-102`). `base` walks the injected
/// `inherit_from` chain; a cycle (or a missing link) ends the walk. A base with
/// no chain entry is "core-rooted" — it names a built-in `auxiliary.<block>`.
pub fn core_rooted(base: &str, entries: &BTreeMap<String, PluginEntryFacts>) -> bool {
    let mut seen = BTreeSet::new();
    let mut current = base.to_string();
    while let Some(entry) = entries.get(&current) {
        if seen.contains(&current) {
            break;
        }
        seen.insert(current.clone());
        match entry.inherit_from.as_deref() {
            Some(next) if !next.is_empty() => current = next.to_string(),
            _ => return false,
        }
    }
    !seen.contains(&current)
}

/// Literal port of `_holds_task_override` (`:105-109`). Only a string plugin id
/// can carry the operator's `plugins.entries.<id>.llm.allow_task_override` grant.
/// The trust-policy lookup is the injected `allow_task_override` boolean.
pub fn holds_task_override(plugin: &Value, allow_task_override: bool) -> bool {
    plugin.is_string() && allow_task_override
}

/// The `pinned` decision of `_layer_over_inherited` (`:132-134`): a non-auto
/// provider, a model or a base_url in the task's own block. `provider: auto`
/// and `""` placeholders mean "follow the base".
pub fn route_is_pinned(user: &Value) -> bool {
    let provider = py_str_or_empty(user.get("provider")).trim().to_lowercase();
    !provider.is_empty() && provider != "auto"
        || !py_str_or_empty(user.get("model")).trim().is_empty()
        || !py_str_or_empty(user.get("base_url")).trim().is_empty()
}

fn strip_keys(config: &mut Value, keys: &[&str]) {
    if let Value::Object(fields) = config {
        for key in keys {
            fields.remove(*key);
        }
    }
}

/// Literal port of `_layer_over_inherited` (`:123-142`). Once a route is
/// pinned the inherited route keys are dropped wholesale; non-route keys still
/// override per key, and only `""` is dropped (an explicit `False` or `{}` is
/// a real choice).
pub fn layer_over_inherited(inherited: &Value, user: &Value) -> Value {
    let pinned = route_is_pinned(user);
    let mut merged = inherited.clone();
    if pinned {
        strip_keys(&mut merged, &AUX_ROUTE_KEYS);
    }
    let Some(user_fields) = user.as_object() else {
        return merged;
    };
    if let Value::Object(merged_fields) = &mut merged {
        for (key, value) in user_fields {
            let is_empty_string = matches!(value, Value::String(text) if text.is_empty());
            if is_empty_string && !(pinned && AUX_ROUTE_KEYS.contains(&key.as_str())) {
                continue;
            }
            if key == "provider" && !pinned {
                continue;
            }
            merged_fields.insert(key.clone(), value.clone());
        }
    }
    merged
}

/// `_task_config` (`:59-90`) over injected facts. `seen` is the frozenset of
/// tasks already visited; `circular` collects the cycle warning at `:79-81`.
fn task_config(
    facts: &TaskConfigFacts,
    task: &str,
    seen: &BTreeSet<String>,
    circular: &mut bool,
) -> Value {
    let mut own = facts
        .auxiliary
        .get(task)
        .filter(|entry| entry.is_object())
        .cloned()
        .unwrap_or_else(empty_object);

    let Some(entry) = facts.plugin_entries.get(task) else {
        return own;
    };

    let inherit = entry.inherit_from.as_deref().unwrap_or("");
    let task_seen = seen.contains(task);
    if !inherit.is_empty() && task_seen {
        *circular = true;
    }
    if inherit.is_empty() || task_seen {
        // `{**_defaults, **task_config}` — the user block wins.
        if let Some(defaults) = entry.defaults.as_object() {
            if let Value::Object(own_fields) = &mut own {
                for (key, value) in defaults {
                    own_fields
                        .entry(key.clone())
                        .or_insert_with(|| value.clone());
                }
            }
        }
        return own;
    }

    let mut base_seen = seen.clone();
    base_seen.insert(task.to_string());
    let mut base = auxiliary_task_config_inner(facts, inherit, &base_seen, false, circular);
    let core = core_rooted(inherit, &facts.plugin_entries);
    let holds = holds_task_override(&entry.plugin, facts.allow_task_override);
    if core && !holds {
        strip_keys(&mut base, &INHERITED_ROUTE_KEYS);
    }
    // `{**base, **_defaults}` then `_layer_over_inherited(..., task_config)`.
    if let Some(defaults) = entry.defaults.as_object() {
        if let Value::Object(base_fields) = &mut base {
            for (key, value) in defaults {
                base_fields.insert(key.clone(), value.clone());
            }
        }
    }
    layer_over_inherited(&base, &own)
}

/// `_get_auxiliary_task_config` (`:45-56`) without the `if not task` guard,
/// which is applied by the public wrapper.
fn auxiliary_task_config_inner(
    facts: &TaskConfigFacts,
    task: &str,
    seen: &BTreeSet<String>,
    authoritative: bool,
    circular: &mut bool,
) -> Value {
    let mut config = task_config(facts, task, seen, circular);
    if authoritative {
        strip_keys(&mut config, &AUX_ROUTE_KEYS);
    }
    config
}

/// Resolve the effective `auxiliary.<task>` config and report the decisions
/// made along the way. The composed crate-facing verdict of the real helpers.
pub fn auxiliary_task_config(facts: &TaskConfigFacts) -> TaskConfigVerdict {
    let mut circular = false;
    let seen = BTreeSet::new();
    let authoritative = facts.task_is_authoritative;
    let config = if facts.task.is_empty() {
        empty_object()
    } else {
        auxiliary_task_config_inner(facts, &facts.task, &seen, authoritative, &mut circular)
    };

    let own = facts
        .auxiliary
        .get(&facts.task)
        .filter(|entry| entry.is_object())
        .cloned()
        .unwrap_or_else(empty_object);
    let pinned = route_is_pinned(&own);
    let inherited_from = facts
        .plugin_entries
        .get(&facts.task)
        .and_then(|entry| entry.inherit_from.clone())
        .filter(|inherit| !inherit.is_empty());
    let core_rooted = inherited_from
        .as_deref()
        .map(|inherit| core_rooted(inherit, &facts.plugin_entries))
        .unwrap_or(true);
    let holds_override = facts
        .plugin_entries
        .get(&facts.task)
        .map(|entry| holds_task_override(&entry.plugin, facts.allow_task_override))
        .unwrap_or(false);
    let inherited_route = inherited_from.is_some() && (!core_rooted || holds_override);

    TaskConfigVerdict {
        config,
        pinned,
        route_authoritative: authoritative,
        inherited_from,
        circular_inheritance: circular,
        inherited_route,
        core_rooted,
        holds_override,
        authoritative_name: authoritative_auxiliary_task(&facts.task),
    }
}

impl TaskConfigVerdict {
    /// `json.dumps(config, sort_keys=True, ensure_ascii=False, separators=(",", ":"))`
    /// as recorded by the fixture generator. Keys are sorted recursively here
    /// rather than relying on `serde_json`'s default map: when any workspace
    /// crate enables `serde_json/preserve_order`, feature unification switches
    /// `Map` to insertion order, which would silently drop `sort_keys=True`.
    pub fn config_canonical(&self) -> String {
        serde_json::to_string(&sorted_json_keys(&self.config)).unwrap_or_default()
    }
}

/// Recursively sort object keys, matching Python `json.dumps(sort_keys=True)`.
fn sorted_json_keys(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = serde_json::Map::with_capacity(map.len());
            for key in keys {
                sorted.insert(key.clone(), sorted_json_keys(&map[key]));
            }
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(sorted_json_keys).collect())
        }
        other => other.clone(),
    }
}
