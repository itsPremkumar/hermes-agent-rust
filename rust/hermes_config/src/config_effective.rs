//! F1 config-effective **pure helpers**: config merge/precedence, effective-value
//! resolution and validation verdicts over injected config dictionaries.
//!
//! Rust port of the decision cores of two pinned Python siblings:
//!
//! * [`effective`] — `hermes_cli/config_effective.py::_effective`: the user layer is
//!   `${VAR}`-expanded BEFORE the managed overlay, the managed layer expands against
//!   the process environment only, and root model keys are canonicalized last. No
//!   `DEFAULT_CONFIG` merge: a key absent from both layers stays absent so presence
//!   sentinels keep working.
//! * [`merge_file_config`] — `hermes_cli/cli_config_load.py::_merge_file_config`:
//!   CLI defaults overlaid with the parsed YAML file (string/dict `model` forms,
//!   deep section merge, `None` sections keep defaults, legacy root `max_turns`).
//! * [`resolve_prefill_messages_file`], [`parse_service_tier`] and
//!   [`parse_reasoning_effort`] — the precedence resolver and value verdicts from
//!   `cli_config_load.py` (the actual parsers live in `agent/fast_mode.py` and
//!   `hermes_constants.py`).
//! * [`effective_verdict`] — the `fail_closed`/root-mapping verdict of
//!   `load_user_config_effective`: a non-mapping YAML root is refused with
//!   `"config.yaml root is not a mapping"`.
//!
//! The composed helpers [`expand_env_vars`], [`deep_merge`] and
//! [`normalize_root_model_keys`] are ports of `hermes_cli.config._expand_env_vars`
//! (with `_env_ref_var_name`/`_is_non_env_secret_ref`),
//! `hermes_cli.config._deep_merge` and
//! `hermes_cli.config_model_section._normalize_root_model_keys` (with
//! `coerce_provider_id`).
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment,
//! clock, network, threads or logs. The environment map, managed overlay, managed-file
//! verdict and all config dictionaries are injected facts. Log-only warnings emitted by
//! the Python originals (unknown reason/service-tier words, discarded nested model keys,
//! non-env secret refs) are not part of any return value and are intentionally dropped.
//! Fixtures: `migration/fixtures/config_effective.json` (generator
//! `migration/gen_config_effective_fixtures.py`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Every external fact the effective-config decisions read. Nothing is derived from
/// process-global state: `env` holds the answers `_env_ref_lookup`/`session_env` would
/// give, `managed` is the parsed administrator overlay, and the config layers are the
/// already-read dictionaries.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectiveFacts {
    /// Parsed user config root (a non-mapping root is an injected validation fact).
    pub raw: Value,
    /// Parsed managed config; `{}` means "no managed scope present".
    pub managed: Value,
    /// Injected env-var lookups used by `${VAR}` / `${env:VAR}` expansion.
    pub env: BTreeMap<String, String>,
    /// CLI built-in defaults, the base of [`merge_file_config`].
    pub defaults: Value,
    /// Parsed CLI `config.yaml` mapping, overlaid on `defaults`.
    pub file_config: Value,
    /// Injected `HERMES_PREFILL_MESSAGES_FILE` session-env answer.
    pub prefill_env: Option<String>,
    /// Injected `agent.reasoning_effort` value for the value verdict.
    pub reasoning_effort: Value,
    /// Injected `agent.service_tier` value for the value verdict.
    pub service_tier: Value,
    /// `fail_closed` flag of `load_user_config_effective`.
    pub fail_closed: bool,
}

/// The full verdict of the pure effective-config pipeline over [`EffectiveFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectiveVerdict {
    /// `config.yaml` user layer → expansion → managed overlay → model canon (no defaults).
    pub effective: Value,
    /// CLI defaults overlaid with the file config.
    pub merged: Value,
    /// First non-empty of env, top-level `prefill_messages_file`, legacy `agent.*`.
    pub prefill_file: String,
    /// Accepted/refused reasoning-effort verdict (`null` = caller default).
    pub reasoning: Value,
    /// Accepted/refused service-tier verdict (`null` = unset/unknown).
    pub service_tier: Option<String>,
    /// `loaded is None or isinstance(loaded, dict)` on the user YAML root.
    pub root_is_mapping: bool,
    /// Non-`None` means `load_user_config_effective` would raise `TypeError` here.
    pub fail_closed_error: Option<String>,
}

fn get_truthy(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(py_truthy)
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

/// Python `str(value)` for the JSON scalar shapes config keys use. Container values
/// are rendered as compact single-quoted text; the ported helpers only coerce scalars.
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
fn py_str_or_empty(value: &Value) -> String {
    if py_truthy(value) {
        py_str(value)
    } else {
        String::new()
    }
}

/// `hermes_cli.config_providers.coerce_provider_id`: provider identity is a string.
fn coerce_provider_id(value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    py_str(value).trim().to_string()
}

/// `hermes_cli.config._is_non_env_secret_ref`: `^[a-z][a-z0-9_-]*:` with a colon.
fn is_non_env_secret_ref(reference: &str) -> bool {
    if !reference.contains(':') {
        return false;
    }
    let mut chars = reference.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    for c in chars {
        if c == ':' {
            return true;
        }
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
            return false;
        }
    }
    false
}

/// `hermes_cli.config._env_ref_var_name`: env-var name behind a `${...}` body,
/// or `None` for a non-env source / empty `env:`.
fn env_ref_var_name(reference: &str) -> Option<String> {
    let trimmed = reference.trim();
    if let Some(rest) = trimmed.strip_prefix("env:") {
        let name = rest.trim();
        return if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        };
    }
    if is_non_env_secret_ref(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Expand `${VAR}` / `${env:VAR}` in one string. Unresolved refs stay verbatim so
/// callers can detect them, exactly like `_env_expand_match`.
fn expand_string(input: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let raw = &rest[start..start + 3 + end];
        let inner = &after[..end];
        match env_ref_var_name(inner).and_then(|name| env.get(&name)) {
            Some(value) => out.push_str(value),
            None => out.push_str(raw),
        }
        rest = &rest[start + 3 + end..];
    }
    out.push_str(rest);
    out
}

/// `hermes_cli.config._expand_env_vars`. Keys and non-string values are untouched.
pub fn expand_env_vars(value: &Value, env: &BTreeMap<String, String>) -> Value {
    match value {
        Value::String(text) => Value::String(expand_string(text, env)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| expand_env_vars(v, env)).collect())
        }
        Value::Object(fields) => {
            let mut out = Map::new();
            for (key, item) in fields {
                out.insert(key.clone(), expand_env_vars(item, env));
            }
            Value::Object(out)
        }
        _ => value.clone(),
    }
}

/// `hermes_cli.config._deep_merge`: dict-over-dict recurses; `None` over a dict
/// section is ignored (an empty YAML section must not replace its defaults).
pub fn deep_merge(base: &Value, over: &Value) -> Value {
    let (Some(base_obj), Some(over_obj)) = (base.as_object(), over.as_object()) else {
        return over.clone();
    };
    let mut result = base_obj.clone();
    for (key, value) in over_obj {
        let over_dict = matches!(result.get(key), Some(Value::Object(_)));
        if over_dict && value.is_object() {
            let merged = deep_merge(&result.get(key).cloned().unwrap_or_default(), value);
            result.insert(key.clone(), merged);
        } else if !(over_dict && value.is_null()) {
            result.insert(key.clone(), value.clone());
        }
    }
    Value::Object(result)
}

/// `hermes_cli.config_model_section._normalize_root_model_keys`: canonicalize the
/// `model` section at the load/save chokepoint. Warn-only bookkeeping is dropped.
pub fn normalize_root_model_keys(config: &Value) -> Value {
    let model_provider = config.get("model").and_then(|m| m.get("provider"));
    let needs_model_work = model_provider.is_some_and(|p| !p.is_null() && !p.is_string())
        || config
            .get("model")
            .and_then(Value::as_object)
            .is_some_and(|model| {
                get_truthy(&Value::Object(model.clone()), "api_base")
                    || get_truthy(&Value::Object(model.clone()), "model")
                    || get_truthy(&Value::Object(model.clone()), "name")
                    || ["default", "model", "name"]
                        .iter()
                        .any(|k| matches!(model.get(*k), Some(Value::Object(_))))
            });
    let has_root = ["provider", "base_url", "context_length", "api_base"]
        .iter()
        .any(|key| get_truthy(config, key));
    if !has_root && !needs_model_work {
        return config.clone();
    }

    let mut result = config.as_object().cloned().unwrap_or_default();
    let mut model = match config.get("model") {
        Some(Value::Object(fields)) => fields.clone(),
        Some(value) if py_truthy(value) => {
            let mut fields = Map::new();
            fields.insert("default".to_string(), value.clone());
            fields
        }
        _ => Map::new(),
    };

    for key in ["default", "model", "name"] {
        let Some(nested) = model.get(key).and_then(Value::as_object).cloned() else {
            continue;
        };
        let nested_model = nested
            .get("model")
            .filter(|v| py_truthy(v))
            .or_else(|| nested.get("default").filter(|v| py_truthy(v)));
        let nested_provider = py_str_or_empty(&nested.get("provider").cloned().unwrap_or_default())
            .trim()
            .to_string();
        let flat = match nested_model {
            Some(value) => py_str(value).trim().to_string(),
            None => String::new(),
        };
        model.insert(key.to_string(), Value::String(flat));
        if !nested_provider.is_empty() {
            let outer = py_str_or_empty(&model.get("provider").cloned().unwrap_or_default())
                .trim()
                .to_string();
            if outer.is_empty() || outer == "auto" {
                model.insert("provider".to_string(), Value::String(nested_provider));
            }
        }
    }

    for key in ["provider", "base_url", "context_length"] {
        let root_value = config.get(key).cloned().unwrap_or_default();
        if py_truthy(&root_value) && !get_truthy(&Value::Object(model.clone()), key) {
            model.insert(key.to_string(), root_value);
        }
        result.remove(key);
    }

    if let Some(provider) = model.get("provider").cloned() {
        model.insert(
            "provider".to_string(),
            Value::String(coerce_provider_id(&provider)),
        );
    }

    let aliases = [
        config.get("api_base").cloned().unwrap_or_default(),
        model.get("api_base").cloned().unwrap_or_default(),
    ];
    for alias in aliases {
        if py_truthy(&alias) && !get_truthy(&Value::Object(model.clone()), "base_url") {
            model.insert("base_url".to_string(), alias);
        }
    }
    result.remove("api_base");
    model.remove("api_base");

    let alias = model
        .get("model")
        .filter(|v| py_truthy(v))
        .or_else(|| model.get("name").filter(|v| py_truthy(v)))
        .cloned();
    if !get_truthy(&Value::Object(model.clone()), "default") {
        if let Some(alias) = alias {
            model.insert("default".to_string(), alias);
        }
    }
    if get_truthy(&Value::Object(model.clone()), "default") {
        model.remove("model");
        model.remove("name");
    }

    result.insert("model".to_string(), Value::Object(model));
    Value::Object(result)
}

/// The managed part of `hermes_cli.managed_scope.apply_managed_overlay`: normalize
/// and expand the injected managed mapping alone, promote a bare string `model`,
/// then deep-merge it ON TOP of the already-expanded user layer.
fn apply_managed_overlay(config: Value, managed: &Value, env: &BTreeMap<String, String>) -> Value {
    if !py_truthy(managed) {
        return config;
    }
    let mut expanded = normalize_root_model_keys(&expand_env_vars(managed, env));
    if let Some(fields) = expanded.as_object_mut() {
        if let Some(name) = fields
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            let mut model = Map::new();
            model.insert("default".to_string(), Value::String(name));
            fields.insert("model".to_string(), Value::Object(model));
        }
    }
    deep_merge(&config, &expanded)
}

/// `hermes_cli/config_effective.py::_effective`: user expansion → managed overlay →
/// model-key canon, with no `DEFAULT_CONFIG` merge. Non-mapping layers are treated as
/// `{}` exactly as the Python guards do.
pub fn effective(raw: &Value, env: &BTreeMap<String, String>, managed: &Value) -> Value {
    let expanded = expand_env_vars(raw, env);
    let user = if expanded.is_object() {
        expanded
    } else {
        Value::Object(Map::new())
    };
    let merged = apply_managed_overlay(user, managed, env);
    let normalized = if merged.is_object() {
        merged
    } else {
        Value::Object(Map::new())
    };
    normalize_root_model_keys(&normalized)
}

/// `hermes_cli/cli_config_load.py::_merge_file_config`: overlay a parsed config file
/// onto CLI defaults in place (Rust returns the mutated value).
pub fn merge_file_config(defaults: &Value, file_config: &Value) -> Value {
    let mut result: serde_json::Map<String, Value> =
        defaults.as_object().cloned().unwrap_or_default();

    if let Some(model_value) = file_config.get("model") {
        // The real helper assumes defaults["model"] is a dict; an empty base keeps
        // the same assignment shape without panicking on a malformed injected base.
        let mut model = result
            .get("model")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        match model_value {
            Value::String(text) => {
                model.insert("default".to_string(), Value::String(text.clone()));
            }
            Value::Object(fields) => {
                for (key, value) in fields {
                    model.insert(key.clone(), value.clone());
                }
                if fields.contains_key("model") && !fields.contains_key("default") {
                    if let Some(value) = fields.get("model").cloned() {
                        model.insert("default".to_string(), value);
                    }
                }
            }
            _ => {}
        }
        result.insert("model".to_string(), Value::Object(model));
    }

    for (key, value) in file_config
        .as_object()
        .map(|m| m.iter())
        .into_iter()
        .flatten()
    {
        if key == "model" {
            continue;
        }
        let is_default_dict = matches!(result.get(key), Some(Value::Object(_)));
        if is_default_dict {
            if let Value::Object(fields) = value {
                let mut section = result
                    .get(key)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (inner, item) in fields {
                    section.insert(inner.clone(), item.clone());
                }
                result.insert(key.clone(), Value::Object(section));
            } else if !value.is_null() {
                result.insert(key.clone(), value.clone());
            }
        } else {
            result.insert(key.clone(), value.clone());
        }
    }

    let agent_file = file_config.get("agent");
    if let Some(max_turns) = file_config.get("max_turns") {
        let nested_set = agent_file
            .and_then(Value::as_object)
            .and_then(|a| a.get("max_turns"))
            .is_some_and(|v| !v.is_null());
        if !nested_set {
            if let Some(agent) = result.get("agent").cloned() {
                let mut section = agent.as_object().cloned().unwrap_or_default();
                section.insert("max_turns".to_string(), max_turns.clone());
                result.insert("agent".to_string(), Value::Object(section));
            }
        }
    }
    Value::Object(result)
}

/// `hermes_cli/cli_config_load.py::_resolve_prefill_messages_file`: session env,
/// then top-level `prefill_messages_file`, then legacy `agent.*`.
pub fn resolve_prefill_messages_file(config: &Value, prefill_env: Option<&str>) -> String {
    let from_env = prefill_env.unwrap_or("").trim().to_string();
    if !from_env.is_empty() {
        return from_env;
    }
    let from_top = config
        .get("prefill_messages_file")
        .map_or_else(String::new, |v| py_str_or_empty(v).trim().to_string());
    if !from_top.is_empty() {
        return from_top;
    }
    match config.get("agent") {
        Some(Value::Object(_)) => config
            .get("agent")
            .and_then(|a| a.get("prefill_messages_file"))
            .map_or_else(String::new, |v| py_str_or_empty(v).trim().to_string()),
        _ => String::new(),
    }
}

/// `agent/fast_mode.py::parse_service_tier` (called by `_parse_service_tier_config`).
pub fn parse_service_tier(raw: &Value) -> Option<String> {
    let value = py_str_or_empty(raw).trim().to_lowercase();
    match value.as_str() {
        "" | "normal" | "default" | "standard" | "off" | "none" => None,
        "fast" | "priority" | "on" => Some("priority".to_string()),
        "ultrafast" | "ultra" => Some("ultrafast".to_string()),
        "auto" => Some("auto".to_string()),
        "cold" => Some("cold".to_string()),
        _ => None,
    }
}

/// `hermes_constants.py::parse_reasoning_effort` (called by `_parse_reasoning_config`).
pub fn parse_reasoning_effort(effort: &Value) -> Value {
    if effort.is_null() || matches!(effort, Value::Bool(true)) {
        return Value::Null;
    }
    if let Some(fields) = effort.as_object() {
        if matches!(fields.get("enabled"), Some(Value::Bool(false))) {
            let mut out = Map::new();
            out.insert("enabled".to_string(), Value::Bool(false));
            return Value::Object(out);
        }
        let level = py_str_or_empty(&fields.get("effort").cloned().unwrap_or_default())
            .trim()
            .to_string();
        if level.is_empty() {
            return Value::Null;
        }
        let mut out = Map::new();
        out.insert("enabled".to_string(), Value::Bool(true));
        out.insert("effort".to_string(), Value::String(level));
        return Value::Object(out);
    }
    let word = py_str(effort).trim().to_lowercase();
    if matches!(word.as_str(), "none" | "false" | "disabled") {
        let mut out = Map::new();
        out.insert("enabled".to_string(), Value::Bool(false));
        return Value::Object(out);
    }
    if ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"].contains(&word.as_str()) {
        let mut out = Map::new();
        out.insert("enabled".to_string(), Value::Bool(true));
        out.insert("effort".to_string(), Value::String(word));
        return Value::Object(out);
    }
    Value::Null
}

/// The YAML-root validation verdict of `load_user_config_effective`: a missing
/// document (`None`) or a mapping is accepted; a scalar/list root is refused with
/// `TypeError` under `fail_closed=True`.
pub fn root_is_mapping(raw: &Value) -> bool {
    raw.is_null() || raw.is_object()
}

/// Compose every pure helper over one injected fact bundle.
pub fn effective_verdict(facts: &EffectiveFacts) -> EffectiveVerdict {
    let mapping = root_is_mapping(&facts.raw);
    let merged = merge_file_config(&facts.defaults, &facts.file_config);
    EffectiveVerdict {
        effective: effective(&facts.raw, &facts.env, &facts.managed),
        prefill_file: resolve_prefill_messages_file(&merged, facts.prefill_env.as_deref()),
        reasoning: parse_reasoning_effort(&facts.reasoning_effort),
        service_tier: parse_service_tier(&facts.service_tier),
        root_is_mapping: mapping,
        fail_closed_error: if facts.fail_closed && !mapping {
            Some("config.yaml root is not a mapping".to_string())
        } else {
            None
        },
        merged,
    }
}
