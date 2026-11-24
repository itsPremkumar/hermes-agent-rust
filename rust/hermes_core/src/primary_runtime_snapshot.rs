//! Pure `_primary_runtime` snapshot extraction (F4 init/runtime wave).
//!
//! Side-effect-free port of the two real builders in
//! `agent/primary_runtime_snapshot.py`:
//!
//! * [`snapshot_primary_runtime`] — `_snapshot_primary_runtime` (:16-46), the
//!   per-turn snapshot a fallback turn restores on its next attempt.
//! * [`build_primary_runtime_snapshot`] — `_build_primary_runtime_snapshot`
//!   (:49-84), the record that persists a deliberate model switch across turns.
//!
//! The Python agents are local objects and `runtime_entry_owner` reads config,
//! so every read is injected through [`SnapshotFacts`]: the agent's attributes,
//! the compressor engine's attributes, the *result* of `runtime_entry_owner`
//! (names only, never a secret) and the `api_mode` argument of the switch
//! builder. There is no config loader, credential pool, env, clock, filesystem,
//! network or LLM here. `SNAPSHOT_OWNER_KEY` and the "names only" owner contract
//! come from `agent/custom_entry_pool.py:21-22,257-266`.
//!
//! The two builders differ exactly where the Python source differs: the switch
//! record adds `reasoning_config`, `runtime_capabilities` and
//! `compressor_api_mode`, guards a missing compressor with `cc ... if cc else 0`,
//! and branches on its own `api_mode` argument (the per-turn snapshot branches
//! on `agent.api_mode`). Fixture parity lives in
//! `tests/primary_runtime_snapshot_parity.rs`.

use serde_json::{Map, Value};

/// The snapshot field holding the owning custom entry's provenance
/// (`agent/custom_entry_pool.py:22`). Names only — never a credential.
pub const SNAPSHOT_OWNER_KEY: &str = "custom_entry";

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

/// Python `dict(value)` for the mapping-shaped snapshots the builders carry.
/// Falsy or non-mapping injected values collapse to `{}` (the `or {}` guard).
fn dict_copy(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(fields.clone()),
        _ => empty_object(),
    }
}

/// `dict(value) if value else None` (`_build_primary_runtime_snapshot:63`).
fn dict_or_none(value: &Value) -> Value {
    if py_truthy(value) {
        dict_copy(value)
    } else {
        Value::Null
    }
}

/// The compressor engine's attributes as injected facts. `present = false`
/// models `cc is None` in the switch builder; `has_identity_attrs = false`
/// models a plugin engine that lacks the identity attributes and so takes
/// every `getattr(_cc, ..., default)` fallback (source comment at :33).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompressorFacts {
    pub present: bool,
    pub has_identity_attrs: bool,
    pub model: Value,
    pub base_url: Value,
    pub api_key: Value,
    pub provider: Value,
    pub api_mode: String,
    pub context_length: Value,
    pub threshold_tokens: Value,
}

impl CompressorFacts {
    fn from_value(value: &Value) -> Self {
        let field = |key: &str| value.get(key).cloned().unwrap_or(Value::Null);
        Self {
            present: value
                .get("present")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            has_identity_attrs: value
                .get("has_identity_attrs")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            model: field("model"),
            base_url: field("base_url"),
            api_key: field("api_key"),
            provider: field("provider"),
            api_mode: value
                .get("api_mode")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            context_length: field("context_length"),
            threshold_tokens: field("threshold_tokens"),
        }
    }
}

/// Every external read the two builders make, injected as literal facts.
/// The `has_*` flags model Python's `getattr(obj, name, default)`: a missing
/// attribute takes the default even when a value is supplied in the fixture.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SnapshotFacts {
    /// `agent.model` / `agent.provider` / `agent.requested_provider` /
    /// `agent.base_url`, kept JSON-typed because Python permits `None`.
    pub model: Value,
    pub provider: Value,
    pub requested_provider: Value,
    pub base_url: Value,
    /// `agent.api_mode` — also the per-turn Anthropic branch selector (:41).
    pub api_mode: String,
    /// The `api_mode` argument of `_build_primary_runtime_snapshot` (:49) — the
    /// switch builder's Anthropic branch selector (:78).
    pub switch_api_mode: String,
    /// Injected result of `runtime_entry_owner(provider, requested_provider,
    /// base_url)`; `None` for built-ins / unowned endpoints.
    pub owner: Option<Value>,
    /// `getattr(agent, "api_key", "")` (:27, :59).
    pub api_key: Value,
    pub has_api_key: bool,
    /// `dict(getattr(agent, "request_overrides", {}) or {})` (:28, :68).
    pub request_overrides: Value,
    pub has_request_overrides: bool,
    /// `dict(agent._client_kwargs)` (:29, :60).
    pub client_kwargs: Value,
    /// `agent._use_prompt_caching` / `agent._use_native_cache_layout`.
    pub use_prompt_caching: bool,
    pub use_native_cache_layout: bool,
    /// `dict(...) if getattr(agent, "reasoning_config", None) else None` (:63).
    pub reasoning_config: Value,
    pub has_reasoning_config: bool,
    /// `getattr(agent, "_reasoning_echo_flag", False)` (:32, :64).
    pub reasoning_echo_flag: bool,
    pub has_reasoning_echo_flag: bool,
    /// `dict(getattr(agent, "runtime_capabilities", {}) or {})` (:69).
    pub runtime_capabilities: Value,
    pub has_runtime_capabilities: bool,
    /// `getattr(agent, "context_compressor", None) or None` (:51); the per-turn
    /// builder reads it unconditionally (:19).
    pub compressor: CompressorFacts,
    /// Anthropic-only attributes read without a default inside the branch
    /// (:43-45, :80-82). Injected as literal values.
    pub anthropic_api_key: Value,
    pub anthropic_base_url: Value,
    pub is_anthropic_oauth: bool,
}

impl SnapshotFacts {
    /// Build the facts from a compact JSON fixture object. Missing or
    /// wrong-typed fields fall back to Python's falsy/empty defaults; there is
    /// no `unwrap`/`expect` on a production path.
    pub fn from_value(value: &Value) -> Self {
        let field = |key: &str| value.get(key).cloned().unwrap_or(Value::Null);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let mode = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Self {
            model: field("model"),
            provider: field("provider"),
            requested_provider: field("requested_provider"),
            base_url: field("base_url"),
            api_mode: mode("api_mode"),
            switch_api_mode: mode("switch_api_mode"),
            owner: value.get("owner").filter(|v| !v.is_null()).cloned(),
            api_key: field("api_key"),
            has_api_key: flag("has_api_key_attr"),
            request_overrides: field("request_overrides"),
            has_request_overrides: flag("has_request_overrides_attr"),
            client_kwargs: field("client_kwargs"),
            use_prompt_caching: flag("use_prompt_caching"),
            use_native_cache_layout: flag("use_native_cache_layout"),
            reasoning_config: field("reasoning_config"),
            has_reasoning_config: flag("has_reasoning_config_attr"),
            reasoning_echo_flag: flag("reasoning_echo_flag"),
            has_reasoning_echo_flag: flag("has_reasoning_echo_attr"),
            runtime_capabilities: field("runtime_capabilities"),
            has_runtime_capabilities: flag("has_runtime_capabilities_attr"),
            compressor: value
                .get("compressor")
                .filter(|v| v.is_object())
                .map(CompressorFacts::from_value)
                .unwrap_or_default(),
            anthropic_api_key: field("anthropic_api_key"),
            anthropic_base_url: field("anthropic_base_url"),
            is_anthropic_oauth: flag("is_anthropic_oauth"),
        }
    }
}

/// The exact `_primary_runtime` dict the selected builder produces, plus the
/// owner provenance and Anthropic-branch decision for direct inspection.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotVerdict {
    pub snapshot: Value,
    pub owner: Option<Value>,
    pub anthropic_fields_added: bool,
}

fn api_key_value(facts: &SnapshotFacts) -> Value {
    if facts.has_api_key {
        facts.api_key.clone()
    } else {
        Value::String(String::new())
    }
}

fn request_overrides_value(facts: &SnapshotFacts) -> Value {
    if facts.has_request_overrides {
        dict_copy(&facts.request_overrides)
    } else {
        empty_object()
    }
}

fn runtime_capabilities_value(facts: &SnapshotFacts) -> Value {
    if facts.has_runtime_capabilities {
        dict_copy(&facts.runtime_capabilities)
    } else {
        empty_object()
    }
}

fn reasoning_config_value(facts: &SnapshotFacts) -> Value {
    if facts.has_reasoning_config {
        dict_or_none(&facts.reasoning_config)
    } else {
        Value::Null
    }
}

/// The four `getattr(_cc, name, default)` identity fields (:34-37, :70-73). A
/// plugin engine without the attribute falls back to the primary route's value;
/// the compressor api-key default is always `""`.
fn compressors_identity_fields(facts: &SnapshotFacts, out: &mut Map<String, Value>) {
    let cc = &facts.compressor;
    let has_identity = cc.present && cc.has_identity_attrs;
    out.insert(
        "compressor_model".to_string(),
        if has_identity {
            cc.model.clone()
        } else {
            facts.model.clone()
        },
    );
    out.insert(
        "compressor_base_url".to_string(),
        if has_identity {
            cc.base_url.clone()
        } else {
            facts.base_url.clone()
        },
    );
    out.insert(
        "compressor_api_key".to_string(),
        if has_identity {
            cc.api_key.clone()
        } else {
            Value::String(String::new())
        },
    );
    out.insert(
        "compressor_provider".to_string(),
        if has_identity {
            cc.provider.clone()
        } else {
            facts.provider.clone()
        },
    );
}

fn add_anthropic_fields(out: &mut Map<String, Value>, facts: &SnapshotFacts, branch_mode: &str) {
    if branch_mode == "anthropic_messages" {
        out.insert(
            "anthropic_api_key".to_string(),
            facts.anthropic_api_key.clone(),
        );
        out.insert(
            "anthropic_base_url".to_string(),
            facts.anthropic_base_url.clone(),
        );
        out.insert(
            "is_anthropic_oauth".to_string(),
            Value::Bool(facts.is_anthropic_oauth),
        );
    }
}

fn verdict(out: Map<String, Value>) -> SnapshotVerdict {
    let owner = out
        .get(SNAPSHOT_OWNER_KEY)
        .filter(|value| !value.is_null())
        .cloned();
    let anthropic_fields_added = out.contains_key("anthropic_api_key");
    SnapshotVerdict {
        snapshot: Value::Object(out),
        owner,
        anthropic_fields_added,
    }
}

/// Port of `_snapshot_primary_runtime` (`agent/primary_runtime_snapshot.py:16-46`).
/// The Anthropic branch reads `agent.api_mode` (:41), not a separate argument.
pub fn snapshot_primary_runtime(facts: &SnapshotFacts) -> SnapshotVerdict {
    let mut out = Map::new();
    out.insert("model".to_string(), facts.model.clone());
    out.insert("provider".to_string(), facts.provider.clone());
    out.insert(
        "requested_provider".to_string(),
        facts.requested_provider.clone(),
    );
    out.insert(
        SNAPSHOT_OWNER_KEY.to_string(),
        facts.owner.clone().unwrap_or(Value::Null),
    );
    out.insert("base_url".to_string(), facts.base_url.clone());
    out.insert(
        "api_mode".to_string(),
        Value::String(facts.api_mode.clone()),
    );
    out.insert("api_key".to_string(), api_key_value(facts));
    out.insert(
        "request_overrides".to_string(),
        request_overrides_value(facts),
    );
    out.insert("client_kwargs".to_string(), dict_copy(&facts.client_kwargs));
    out.insert(
        "use_prompt_caching".to_string(),
        Value::Bool(facts.use_prompt_caching),
    );
    out.insert(
        "use_native_cache_layout".to_string(),
        Value::Bool(facts.use_native_cache_layout),
    );
    out.insert(
        "reasoning_echo_flag".to_string(),
        Value::Bool(facts.has_reasoning_echo_flag && facts.reasoning_echo_flag),
    );
    compressors_identity_fields(facts, &mut out);
    out.insert(
        "compressor_context_length".to_string(),
        facts.compressor.context_length.clone(),
    );
    out.insert(
        "compressor_threshold_tokens".to_string(),
        facts.compressor.threshold_tokens.clone(),
    );
    add_anthropic_fields(&mut out, facts, &facts.api_mode);
    verdict(out)
}

/// Port of `_build_primary_runtime_snapshot`
/// (`agent/primary_runtime_snapshot.py:49-84`). A missing compressor yields
/// zero context/threshold values and falls back to the primary route (:74-76);
/// the Anthropic branch reads the function's `api_mode` argument (:78).
pub fn build_primary_runtime_snapshot(facts: &SnapshotFacts) -> SnapshotVerdict {
    let mut out = Map::new();
    out.insert("model".to_string(), facts.model.clone());
    out.insert("provider".to_string(), facts.provider.clone());
    out.insert(
        "requested_provider".to_string(),
        facts.requested_provider.clone(),
    );
    out.insert(
        SNAPSHOT_OWNER_KEY.to_string(),
        facts.owner.clone().unwrap_or(Value::Null),
    );
    out.insert("base_url".to_string(), facts.base_url.clone());
    out.insert(
        "api_mode".to_string(),
        Value::String(facts.api_mode.clone()),
    );
    out.insert("api_key".to_string(), api_key_value(facts));
    out.insert("client_kwargs".to_string(), dict_copy(&facts.client_kwargs));
    out.insert(
        "use_prompt_caching".to_string(),
        Value::Bool(facts.use_prompt_caching),
    );
    out.insert(
        "use_native_cache_layout".to_string(),
        Value::Bool(facts.use_native_cache_layout),
    );
    out.insert(
        "reasoning_config".to_string(),
        reasoning_config_value(facts),
    );
    out.insert(
        "reasoning_echo_flag".to_string(),
        Value::Bool(facts.has_reasoning_echo_flag && facts.reasoning_echo_flag),
    );
    out.insert(
        "request_overrides".to_string(),
        request_overrides_value(facts),
    );
    out.insert(
        "runtime_capabilities".to_string(),
        runtime_capabilities_value(facts),
    );
    compressors_identity_fields(facts, &mut out);
    let cc = &facts.compressor;
    let has_identity = cc.present && cc.has_identity_attrs;
    out.insert(
        "compressor_context_length".to_string(),
        if cc.present {
            cc.context_length.clone()
        } else {
            Value::from(0)
        },
    );
    out.insert(
        "compressor_api_mode".to_string(),
        Value::String(if has_identity {
            cc.api_mode.clone()
        } else {
            facts.api_mode.clone()
        }),
    );
    out.insert(
        "compressor_threshold_tokens".to_string(),
        if cc.present {
            cc.threshold_tokens.clone()
        } else {
            Value::from(0)
        },
    );
    add_anthropic_fields(&mut out, facts, &facts.switch_api_mode);
    verdict(out)
}
