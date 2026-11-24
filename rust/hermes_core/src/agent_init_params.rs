//! Pure init-parameter resolution decisions over injected facts.
//!
//! `agent/agent_init_params.py` contains **no functions** — only three real ordering tuples:
//! `_PASSTHROUGH_PARAMS` (:4-16), `_GATEWAY_IDENTITY_PARAMS` (:19-22) and `_CALLBACK_PARAMS`
//! (:23-33). The closest real pure helpers consuming them are the constructor-parameter block of
//! `agent/agent_init.py::init_agent` (:2084-2143) and the gateway-identity kwargs slice of
//! `agent/agent_init_memory_provider.py::_memory_provider_init_kwargs` (:112-156). Both are
//! ported here with their branch order and literals intact. Every fact is injected — no
//! filesystem, environment, clock, config, plugin, credential, network, agent or LLM read.
//! Source citations and the exact Python functions executed are in
//! `migration/gen_agent_init_params_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`effective_param`] — the safe-worker rewrites at `init_agent:2084-2088`.
//! * [`passthrough_attrs`] / [`gateway_identity_attrs`] / [`callback_attrs`] — the three real
//!   placement loops over the tuples (`init_agent:2091-2095`, `:2130-2132`): verbatim value,
//!   `_`-prefixed gateway identity, verbatim callback.
//! * [`init_params_verdict`] — the literal normalization block (`init_agent:2096-2143`): `cwd or
//!   None`, `bool(skip_background_review)`, `log_prefix + " "`, the injected actual-route rewrite
//!   of `base_url`, the `strip().lower()` provider identities, the bool-only `capabilities` filter,
//!   `acp_command or command`, `list(acp_args or args or [])`, `dict(request_overrides or {})` and
//!   `prefill_messages or []`.
//! * [`memory_provider_kwargs`] — the pure identity/cwd/profile/kwargs slice
//!   (`_memory_provider_init_kwargs:112-156`), including `_stored_transcript_kwargs` (:92-109).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! There is no Python helper named `init_params_verdict`, `effective_param` or
//! `memory_provider_kwargs`: they are the Rust names for pure slices of the two real functions
//! above, inlined rather than invented. All later `init_agent` phases (stdio, logging, client,
//! tools, DB/session, config sections, compression, context engine) are side effects and are
//! absent; their observable results enter as [`InitParamsFacts`]. The impure lookups
//! (`safe_worker_enabled`, `is_actual_route`, `normalize_actual_base_url`, `IterationBudget`,
//! `get_hermes_home`, `get_active_profile_name`, the session store row and title) are injected as
//! literal facts too. `list(x or [])` is ported for JSON arrays only; a non-list truthy value is
//! not represented in the fixtures. The CLI-only callbacks are reported as `true` presence flags
//! instead of live callables, and a `str()` of non-string JSON scalars is not reconstructed —
//! fixtures use strings, where both renderings are identical.

use serde_json::{Map, Value};

/// The real `_PASSTHROUGH_PARAMS` tuple (`agent_init_params.py:4-16`), in source order.
pub const PASSTHROUGH_PARAMS: &[&str] = &[
    "model",
    "max_iterations",
    "save_trajectories",
    "verbose_logging",
    "quiet_mode",
    "tool_progress_mode",
    "ephemeral_system_prompt",
    "platform",
    "skip_context_files",
    "load_soul_identity",
    "pass_session_id",
    "log_prefix_chars",
    "providers_allowed",
    "providers_ignored",
    "providers_order",
    "provider_sort",
    "provider_require_parameters",
    "provider_data_collection",
    "openrouter_min_coding_score",
    "enabled_toolsets",
    "disabled_toolsets",
    "max_tokens",
    "reasoning_config",
    "service_tier",
    "side_agent",
    "memory_agent_context",
];

/// The real `_GATEWAY_IDENTITY_PARAMS` tuple (`agent_init_params.py:19-22`), in source order.
pub const GATEWAY_IDENTITY_PARAMS: &[&str] = &[
    "user_id",
    "user_id_alt",
    "user_name",
    "chat_id",
    "chat_name",
    "chat_type",
    "thread_id",
    "gateway_session_key",
];

/// The real `_CALLBACK_PARAMS` tuple (`agent_init_params.py:23-33`), in source order.
pub const CALLBACK_PARAMS: &[&str] = &[
    "tool_progress_callback",
    "tool_start_callback",
    "tool_complete_callback",
    "tool_result_metadata_callback",
    "thinking_callback",
    "reasoning_callback",
    "clarify_callback",
    "read_terminal_callback",
    "read_preview_callback",
    "drive_preview_callback",
    "read_window_below_callback",
    "connection_callback",
    "tour_callback",
    "theme_callback",
    "setup_beat_callback",
    "step_callback",
    "stream_delta_callback",
    "interim_assistant_callback",
    "status_callback",
    "notice_callback",
    "notice_clear_callback",
    "event_callback",
    "reaction_callback",
    "tool_gen_callback",
];

/// Every read the two pure slices make, injected as literal facts. `params` is the pinned
/// `init_agent` constructor-local bundle (ordered container values are stored as `[[k, v]]`
/// pairs, not JSON objects, so Python insertion order survives the fixture round-trip).
#[derive(Debug, Clone, PartialEq)]
pub struct InitParamsFacts {
    pub params: Value,
    /// `safe_worker_enabled()` (`init_agent:2084`) — the only impure gate in the block.
    pub safe_worker_enabled: bool,
    /// `is_actual_route(provider, base_url)` (`init_agent:2109`).
    pub is_actual_route: bool,
    /// `normalize_actual_base_url(base_url)` (`init_agent:2111`), `None` for a null result.
    pub normalized_actual_base_url: Option<String>,
    /// Whether the caller supplied an `iteration_budget` (`:2098`); the built budget is a side
    /// effect, so only the choice is recorded.
    pub iteration_budget_supplied: bool,
    /// Result of `agent._read_reasoning_echo_from_config()` (`init_agent:2141`).
    pub reasoning_echo_flag: bool,
    /// The `platform` constructor argument, also passed to `_memory_provider_init_kwargs`.
    pub platform: Option<String>,
    /// `agent._parent_session_id` read by `_memory_provider_init_kwargs:125-126`.
    pub parent_session_id: Option<String>,
    /// `str(get_hermes_home())` (`:118`), injected as a literal string.
    pub hermes_home: String,
    /// Whether `get_active_profile_name()` (`:152-155`) returned instead of raising.
    pub profile_lookup_succeeded: bool,
    pub active_profile_name: String,
    /// `agent.session_id` for the scoped kwargs (`:116`); set by an earlier init phase.
    pub session_id: String,
    /// `_stored_transcript_kwargs:103-108` — row count and assistant row id.
    pub message_count: i64,
    pub assistant_row_id: Option<i64>,
    /// `_memory_provider_init_kwargs:131-142` — optional session title and its source.
    pub session_title: Option<String>,
    pub session_title_source: Option<String>,
}

impl InitParamsFacts {
    /// Parse a fixture row's `facts` object. Missing/wrong-typed keys take literal defaults; no
    /// panicking parse is used on a production path.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| matches!(value.get(key), Some(Value::Bool(b)) if *b);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let optional_str = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            params: value.get("params").cloned().unwrap_or(Value::Null),
            safe_worker_enabled: bool_field("safe_worker_enabled"),
            is_actual_route: bool_field("is_actual_route"),
            normalized_actual_base_url: optional_str("normalized_actual_base_url"),
            iteration_budget_supplied: bool_field("iteration_budget_supplied"),
            reasoning_echo_flag: bool_field("reasoning_echo_flag"),
            platform: optional_str("platform"),
            parent_session_id: optional_str("parent_session_id"),
            hermes_home: str_field("hermes_home"),
            profile_lookup_succeeded: bool_field("profile_lookup_succeeded"),
            active_profile_name: str_field("active_profile_name"),
            session_id: str_field("session_id"),
            message_count: value
                .get("message_count")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            assistant_row_id: value.get("assistant_row_id").and_then(Value::as_i64),
            session_title: optional_str("session_title"),
            session_title_source: optional_str("session_title_source"),
        })
    }
}

/// The full pure verdict over the injected init parameters.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct InitParamsVerdict {
    /// `agent.<name>` for every `_PASSTHROUGH_PARAMS` entry, in tuple order (`:2091-2093`).
    pub passthrough_attrs: Vec<(String, Value)>,
    /// `agent._<name>` for every `_GATEWAY_IDENTITY_PARAMS` entry, in tuple order (`:2094-2095`).
    pub gateway_identity_attrs: Vec<(String, Value)>,
    /// `agent.<name>` for every `_CALLBACK_PARAMS` entry, in tuple order (`:2130-2132`).
    pub callback_attrs: Vec<(String, Value)>,
    pub session_cwd: Option<String>,
    pub iteration_budget_from_arg: bool,
    pub skip_background_review: bool,
    pub log_prefix: String,
    pub base_url: String,
    pub provider: String,
    pub requested_provider: String,
    /// The bool-only, order-preserving `agent.capabilities` mapping (`:2120-2123`).
    pub capabilities: Vec<(String, bool)>,
    pub acp_command: Option<String>,
    pub acp_args: Vec<Value>,
    pub request_overrides: Value,
    pub prefill_messages: Vec<Value>,
    pub fallback_model: Value,
    pub reasoning_echo_flag: bool,
    /// Ordered kwargs of `_memory_provider_init_kwargs:112-156`; callables are `true` flags.
    pub memory_provider_kwargs: Vec<(String, Value)>,
}

/// Python truthiness for the JSON-representable values the constructor bundle may hold.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// `x or None` / `x or ""` for string facts: empty string and null are falsy.
fn optional_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// `value.strip().lower() if isinstance(value, str) and value.strip() else None`
/// (`init_agent:2113`, `:2115-2118`).
fn normalize_identity(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let stripped = s.trim();
            if stripped.is_empty() {
                None
            } else {
                Some(stripped.to_lowercase())
            }
        }
        _ => None,
    }
}

/// `list(x or [])` (`init_agent:2126`, `:2143`) — arrays are copied, falsy values yield `[]`.
fn py_list_copy(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    }
}

/// `dict(x or {})` (`init_agent:2142`) — an object is copied; an ordered `[[k, v]]` pair list is
/// accepted so the fixture keeps Python's insertion order. Anything else yields `{}`.
fn py_dict_copy(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(fields.clone()),
        Value::Array(items) => {
            let mut map = Map::new();
            for item in items {
                if let Some(pair) = item.as_array() {
                    if let (Some(key), Some(entry)) =
                        (pair.first().and_then(Value::as_str), pair.get(1))
                    {
                        map.insert(key.to_string(), entry.clone());
                    }
                }
            }
            Value::Object(map)
        }
        _ => Value::Object(Map::new()),
    }
}

/// The constructor-local value after the safe-worker rewrites (`init_agent:2084-2088`).
pub fn effective_param(facts: &InitParamsFacts, name: &str) -> Value {
    if facts.safe_worker_enabled {
        match name {
            "skip_context_files" | "skip_memory" | "skip_background_review" => {
                return Value::Bool(true);
            }
            "load_soul_identity" => return Value::Bool(false),
            "prefill_messages" => return Value::Array(Vec::new()),
            "fallback_model" => return Value::Object(Map::new()),
            _ => {}
        }
    }
    facts.params.get(name).cloned().unwrap_or(Value::Null)
}

/// `agent.<name> = _params[name]` for the real `_PASSTHROUGH_PARAMS` tuple (`:2091-2093`).
pub fn passthrough_attrs(facts: &InitParamsFacts) -> Vec<(String, Value)> {
    PASSTHROUGH_PARAMS
        .iter()
        .map(|name| ((*name).to_string(), effective_param(facts, name)))
        .collect()
}

/// `agent._<name> = _params[name]` for the real `_GATEWAY_IDENTITY_PARAMS` tuple (`:2094-2095`).
pub fn gateway_identity_attrs(facts: &InitParamsFacts) -> Vec<(String, Value)> {
    GATEWAY_IDENTITY_PARAMS
        .iter()
        .map(|name| (format!("_{name}"), effective_param(facts, name)))
        .collect()
}

/// `agent.<cb> = _params[cb]` for the real `_CALLBACK_PARAMS` tuple (`:2130-2132`).
pub fn callback_attrs(facts: &InitParamsFacts) -> Vec<(String, Value)> {
    CALLBACK_PARAMS
        .iter()
        .map(|name| ((*name).to_string(), effective_param(facts, name)))
        .collect()
}

/// The pure scoping-kwargs slice of `_memory_provider_init_kwargs` (`:112-156`), followed in
/// source order. CLI-only callbacks are presence flags; the DB/store/title reads and the profile
/// lookup are injected facts.
pub fn memory_provider_kwargs(facts: &InitParamsFacts) -> Vec<(String, Value)> {
    let raw_platform = facts.platform.as_deref().unwrap_or_default();
    let platform = if raw_platform.is_empty() {
        "cli"
    } else {
        raw_platform
    };
    let memory_context = optional_string(&effective_param(facts, "memory_agent_context"));
    let agent_context = memory_context.unwrap_or_else(|| {
        if raw_platform == "cron" || raw_platform == "subagent" {
            raw_platform.to_string()
        } else {
            "primary".to_string()
        }
    });

    let mut kwargs: Vec<(String, Value)> = vec![
        (
            "session_id".to_string(),
            Value::String(facts.session_id.clone()),
        ),
        ("platform".to_string(), Value::String(platform.to_string())),
        (
            "hermes_home".to_string(),
            Value::String(facts.hermes_home.clone()),
        ),
        ("agent_context".to_string(), Value::String(agent_context)),
    ];
    if let Some(parent) = &facts.parent_session_id {
        kwargs.push((
            "parent_session_id".to_string(),
            Value::String(parent.clone()),
        ));
    }
    if platform == "cli" {
        kwargs.push(("warning_callback".to_string(), Value::Bool(true)));
        kwargs.push(("status_callback".to_string(), Value::Bool(true)));
    }
    // `_stored_transcript_kwargs:92-109`.
    let resumed = facts.message_count > 0 && facts.assistant_row_id.is_some();
    kwargs.push(("resumed".to_string(), Value::Bool(resumed)));
    kwargs.push((
        "message_count".to_string(),
        Value::from(facts.message_count),
    ));
    // Optional session title (:131-142).
    if let Some(title) = &facts.session_title {
        kwargs.push(("session_title".to_string(), Value::String(title.clone())));
    }
    if let Some(source) = &facts.session_title_source {
        kwargs.push((
            "session_title_source".to_string(),
            Value::String(source.clone()),
        ));
    }
    // Gateway identity (:143-148): only truthy `_<name>` values are forwarded.
    for name in GATEWAY_IDENTITY_PARAMS {
        let value = effective_param(facts, name);
        if py_truthy(&value) {
            kwargs.push(((*name).to_string(), value));
        }
    }
    let session_cwd = optional_string(&effective_param(facts, "cwd"));
    if let Some(cwd) = &session_cwd {
        kwargs.push(("cwd".to_string(), Value::String(cwd.clone())));
    }
    if facts.profile_lookup_succeeded {
        kwargs.push((
            "agent_identity".to_string(),
            Value::String(facts.active_profile_name.clone()),
        ));
        kwargs.push((
            "agent_workspace".to_string(),
            Value::String("hermes".to_string()),
        ));
    }
    kwargs
}

/// The full pure init-parameter decision, in the original source order.
pub fn init_params_verdict(facts: &InitParamsFacts) -> InitParamsVerdict {
    // :2096 — `agent.session_cwd = cwd or None`.
    let session_cwd = optional_string(&effective_param(facts, "cwd"));
    // :2098 — the injected caller-supplied budget wins over the built one.
    let iteration_budget_from_arg =
        facts.iteration_budget_supplied && py_truthy(&effective_param(facts, "iteration_budget"));
    // :2105 — `bool(skip_background_review)`.
    let skip_background_review = py_truthy(&effective_param(facts, "skip_background_review"));
    // :2106 — `f"{log_prefix} " if log_prefix else ""`.
    let log_prefix = match effective_param(facts, "log_prefix") {
        Value::String(prefix) if !prefix.is_empty() => format!("{prefix} "),
        _ => String::new(),
    };
    // :2108-2112 — the actual-route rewrite is injected; the final `or ""` is literal.
    let base_url = if facts.is_actual_route {
        facts
            .normalized_actual_base_url
            .as_deref()
            .filter(|url| !url.is_empty())
            .unwrap_or_default()
            .to_string()
    } else {
        optional_string(&effective_param(facts, "base_url")).unwrap_or_default()
    };
    // :2113-2119 — provider identity normalization.
    let provider = normalize_identity(&effective_param(facts, "provider")).unwrap_or_default();
    let requested_provider = normalize_identity(&effective_param(facts, "requested_provider"))
        .unwrap_or_else(|| provider.clone());
    // :2120-2123 — bool-only capabilities, insertion order preserved by the pair list.
    let capabilities = match effective_param(facts, "capabilities") {
        Value::Array(items) => items
            .iter()
            .filter_map(|entry| {
                let pair = entry.as_array()?;
                let key = pair.first()?.as_str()?.to_string();
                let value = pair.get(1)?.as_bool()?;
                Some((key, value))
            })
            .collect(),
        Value::Object(fields) => fields
            .iter()
            .filter_map(|(key, value)| Some((key.clone(), value.as_bool()?)))
            .collect(),
        _ => Vec::new(),
    };
    // :2125-2126 — direct ACP launch args win over the generic fallbacks.
    let acp_command = optional_string(&effective_param(facts, "acp_command"))
        .or_else(|| optional_string(&effective_param(facts, "command")));
    let direct_args = py_list_copy(&effective_param(facts, "acp_args"));
    let acp_args = if direct_args.is_empty() {
        py_list_copy(&effective_param(facts, "args"))
    } else {
        direct_args
    };
    // :2142-2143 — ordered copies of the request-local containers.
    let request_overrides = py_dict_copy(&effective_param(facts, "request_overrides"));
    let prefill_messages = py_list_copy(&effective_param(facts, "prefill_messages"));

    InitParamsVerdict {
        passthrough_attrs: passthrough_attrs(facts),
        gateway_identity_attrs: gateway_identity_attrs(facts),
        callback_attrs: callback_attrs(facts),
        session_cwd,
        iteration_budget_from_arg,
        skip_background_review,
        log_prefix,
        base_url,
        provider,
        requested_provider,
        capabilities,
        acp_command,
        acp_args,
        request_overrides,
        prefill_messages,
        fallback_model: effective_param(facts, "fallback_model"),
        reasoning_echo_flag: facts.reasoning_echo_flag,
        memory_provider_kwargs: memory_provider_kwargs(facts),
    }
}
