//! Pure auxiliary-hook gating/dispatch decisions (F4 core port).
//!
//! Port of the CPU-bound decision layer of `agent/auxiliary_hooks.py`: whether an aux provider
//! attempt emits `pre_auxiliary_call` / `post_auxiliary_call`, what those payloads derive from an
//! injected response, and the invariant that a turn-scoped `pre/post_api_request` pair MUST NOT
//! fire for an aux call. Every read is injected as a literal fact — no event bus, hook registry,
//! environment, clock, filesystem, network, LLM or real secret is touched. Source citations are
//! in each doc comment and in `migration/gen_aux_hooks_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`aux_hook_verdict`] — the `start_aux_call_hooks` gate (`if not (has_pre or has_post): return
//!   None`, `:212-213`) plus `begin_loop_aux_attempt`'s `_loop_aux_task` check (`:277-279`). The
//!   latter suppresses the main-loop API-request pair even when no aux subscriber exists, matching
//!   the real function's early `return True`.
//! * [`dispatch`] / [`events_for`] — the pure slice of `_fire` (`:197-206`): a raising observer is
//!   logged and swallowed, so `call_proceeds` is always true (observer-only, fail-open).
//! * [`build_base`] — `_AuxCallHooks.__init__` task tags (`:102-117`): parent-turn identity,
//!   `api_request_id`, `retry_count -> api_call_count`, `plugin_id` presence and `message_count`.
//! * [`pre_metrics`] / [`system_prompt`] / [`field`] — `_AuxCallHooks.pre`'s request metrics
//!   (`:124-141`) and the real `_system_prompt` (`:45-54`) / `_field` (`:88-89`) helpers. The
//!   `{"timeout", "http_client"}` exclusion is recorded as a sorted key list so the wire form is
//!   deterministic.
//! * [`post_payload`] / [`post_shape`] / [`first_choice_message`] — `_AuxCallHooks.post`'s
//!   `error or streaming -> zeroed` branch (`:161-163`), the error text at `:156`, and the
//!   response-derived fields at `:165-184` via the real `_first_choice_message` (`:76-85`).
//! * [`close_loop_aux`] — `end_loop_aux_attempt`'s idempotent close guard (`:295-298`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! The Rust names are the crate's API: they are the real named Python helpers' bodies re-expressed
//! over injected facts (the generator executes those real helpers). Side effects are deliberately
//! absent: `invoke_hook` / `hermes_cli.lifecycle`, `time.time()` (injected as `started_at` /
//! `ended_at`), the `agent.relay_runtime` contextvar (injected parent identity), the lazy
//! `with suppress(Exception)` import (injected as `lookup_ok`), the `_sanitize_hook_payload` call,
//! the transport wrappers `run_with_aux_hooks` / `arun_with_aux_hooks`, and `_usage_summary`'s
//! cross-module `normalize_usage` (injected). Object-shaped responses are read from the JSON wire
//! form only; Python's `getattr` path on SDK model objects has no Rust counterpart here.
//! Main-loop-only gating is an explicit fact: `agent/AGENTS.md` § Auxiliary states that aux calls
//! report through `pre/post_auxiliary_call`, so `pre/post_api_request` MUST NOT fire for them.

use serde::Serialize;
use serde_json::{Map, Value};

/// `agent.auxiliary_hooks.PRE_AUXILIARY_CALL`.
pub const PRE_AUXILIARY_CALL: &str = "pre_auxiliary_call";
/// `agent.auxiliary_hooks.POST_AUXILIARY_CALL`.
pub const POST_AUXILIARY_CALL: &str = "post_auxiliary_call";

/// Every observable emit/suppress outcome of the real aux-hook gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxHookVerdict {
    /// `start_aux_call_hooks` returns `None`; nothing is emitted.
    Suppress,
    /// Only `pre_auxiliary_call` fires.
    EmitPre,
    /// Only `post_auxiliary_call` fires.
    EmitPost,
    /// Both events fire, pre first.
    EmitPreAndPost,
    /// `_loop_aux_task` is set: aux events report the attempt; turn-scoped api_request must not.
    LoopAuxSuppressMain,
    /// Normal main-loop agent: turn-scoped api_request events fire, no aux hooks start.
    MainLoop,
}

impl AuxHookVerdict {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Suppress => "suppress",
            Self::EmitPre => "emit_pre",
            Self::EmitPost => "emit_post",
            Self::EmitPreAndPost => "emit_pre_and_post",
            Self::LoopAuxSuppressMain => "loop_aux_suppress_main",
            Self::MainLoop => "main_loop",
        }
    }

    /// True when this verdict dispatches an `*_auxiliary_call` event.
    pub fn emits(self) -> bool {
        matches!(
            self,
            Self::EmitPre | Self::EmitPost | Self::EmitPreAndPost | Self::LoopAuxSuppressMain
        )
    }
}

/// The turn-scoped `pre/post_api_request` invariant (#79733): only a normal main-loop request may
/// fire them. Aux calls (including the loop-aux pair) must never do so.
pub fn main_loop_api_request_allowed(verdict: AuxHookVerdict) -> bool {
    verdict == AuxHookVerdict::MainLoop
}

fn text(node: &Value, key: &str) -> String {
    node.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn flag(node: &Value, key: &str, default: bool) -> bool {
    node.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn number(node: &Value, key: &str, default: f64) -> f64 {
    node.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn object(node: &Value, key: &str) -> Value {
    node.get(key)
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// All reads of the aux-hook decision layer, injected as literal facts. Optional fields fall back
/// to the Python defaults when a fixture omits them.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxHookFacts {
    /// `_has_hook(PRE_AUXILIARY_CALL)` with a working registry.
    pub pre_subscriber: bool,
    /// `_has_hook(POST_AUXILIARY_CALL)` with a working registry.
    pub post_subscriber: bool,
    /// The lazy `hermes_cli.lifecycle` import in `_has_hook` (`:189-194`). When false, both
    /// lookups read as false, matching the `except Exception: return False` branch.
    pub lookup_ok: bool,
    /// An injected subscriber failure for the fail-open `_fire` slice.
    pub observer_raises: bool,
    /// `_loop_aux_task` truthiness in `begin_loop_aux_attempt` (`:277`).
    pub loop_aux_task_present: bool,
    /// Whether `begin_loop_aux_attempt` was invoked for this request. A normal agent returns
    /// False there (`:278`), leaving the turn-scoped api_request pair in charge.
    pub loop_probe: bool,
    /// `_loop_aux_hooks` presence in `end_loop_aux_attempt` (`:295`).
    pub open_loop_pair: bool,
    pub aux_task: String,
    /// `metadata` of one attempt; missing means `{}` in Python.
    pub metadata: Value,
    pub base_url: String,
    pub model: String,
    pub provider: String,
    pub api_mode: String,
    pub streaming: bool,
    /// Injected `_parent_turn_identity()` (`:25-42`): empty strings for turn-less callers.
    pub session_id: String,
    pub parent_task_id: String,
    pub turn_id: String,
    pub platform: String,
    /// `api_kwargs` wire form; missing means `{}` in Python.
    pub kwargs: Value,
    pub response: Value,
    pub error_present: bool,
    /// `type(error).__name__` (`:156-157`).
    pub error_type: String,
    pub error_message: String,
    pub started_at: f64,
    pub ended_at: f64,
    /// Injected `_usage_summary` result (cross-module normalization).
    pub usage: Option<Value>,
    /// `normalized is not None` in `post` (`:165`).
    pub normalized_present: bool,
    pub normalized_message: Value,
    pub normalized_finish_reason: Option<String>,
    pub normalized_usage: Option<Value>,
}

impl AuxHookFacts {
    /// Parse one recorded fixture case's `facts` object. Malformed fields fall back to Python's
    /// defaults; a non-object node is rejected.
    pub fn from_value(node: &Value) -> Option<Self> {
        if !node.is_object() {
            return None;
        }
        let optional_value = |key: &str| node.get(key).filter(|value| !value.is_null()).cloned();
        Some(Self {
            pre_subscriber: flag(node, "pre_subscriber", false),
            post_subscriber: flag(node, "post_subscriber", false),
            lookup_ok: flag(node, "lookup_ok", true),
            observer_raises: flag(node, "observer_raises", false),
            loop_aux_task_present: flag(node, "loop_aux_task_present", false),
            loop_probe: flag(node, "loop_probe", false),
            open_loop_pair: flag(node, "open_loop_pair", false),
            aux_task: text(node, "aux_task"),
            metadata: object(node, "metadata"),
            base_url: text(node, "base_url"),
            model: text(node, "model"),
            provider: text(node, "provider"),
            api_mode: text(node, "api_mode"),
            streaming: flag(node, "streaming", false),
            session_id: text(node, "session_id"),
            parent_task_id: {
                let recorded = text(node, "task_id");
                if recorded.is_empty() {
                    text(node, "parent_task_id")
                } else {
                    recorded
                }
            },
            turn_id: text(node, "turn_id"),
            platform: text(node, "platform"),
            kwargs: object(node, "kwargs"),
            response: node.get("response").cloned().unwrap_or(Value::Null),
            error_present: flag(node, "error_present", false),
            error_type: text(node, "error_type"),
            error_message: text(node, "error_message"),
            started_at: number(node, "started_at", 0.0),
            ended_at: number(node, "ended_at", 0.0),
            usage: optional_value("usage"),
            normalized_present: flag(node, "normalized_present", false),
            normalized_message: node
                .get("normalized_message")
                .cloned()
                .unwrap_or(Value::Null),
            normalized_finish_reason: node
                .get("normalized_finish_reason")
                .and_then(Value::as_str)
                .map(str::to_string),
            normalized_usage: optional_value("normalized_usage"),
        })
    }

    fn has_pre(&self) -> bool {
        self.lookup_ok && self.pre_subscriber
    }

    fn has_post(&self) -> bool {
        self.lookup_ok && self.post_subscriber
    }
}

/// The `start_aux_call_hooks` gate plus the loop-aux suppression check.
pub fn aux_hook_verdict(facts: &AuxHookFacts) -> AuxHookVerdict {
    if facts.loop_probe || facts.loop_aux_task_present {
        // `begin_loop_aux_attempt` returns True on `_loop_aux_task` alone, even when the aux
        // handle is None; the main-loop api_request pair is still suppressed. A normal agent
        // returns False and the turn-scoped api_request pair remains in charge.
        return if facts.loop_aux_task_present {
            AuxHookVerdict::LoopAuxSuppressMain
        } else {
            AuxHookVerdict::MainLoop
        };
    }
    match (facts.has_pre(), facts.has_post()) {
        (false, false) => AuxHookVerdict::Suppress,
        (true, false) => AuxHookVerdict::EmitPre,
        (false, true) => AuxHookVerdict::EmitPost,
        (true, true) => AuxHookVerdict::EmitPreAndPost,
    }
}

/// Events this verdict actually dispatches. For the loop-aux pair the subscriber flags still
/// decide which of pre/post fire, exactly as `_AuxCallHooks.pre`/`.post` re-check `_has_hook`.
pub fn events_for(facts: &AuxHookFacts, verdict: AuxHookVerdict) -> Vec<&'static str> {
    let mut events = Vec::new();
    if !verdict.emits() {
        return events;
    }
    if facts.has_pre() {
        events.push(PRE_AUXILIARY_CALL);
    }
    if verdict != AuxHookVerdict::EmitPre && facts.has_post() {
        events.push(POST_AUXILIARY_CALL);
    }
    events
}

/// Pure outcome of dispatching the verdict's events with an injected observer failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DispatchOutcome {
    pub attempted: bool,
    pub observer_error_logged: bool,
    /// Always true: `_fire` swallows observer exceptions so the aux call is unaffected.
    pub call_proceeds: bool,
}

/// Pure model of `_fire` (`:197-206`): dispatch the events, log a raising observer, never propagate.
pub fn dispatch(facts: &AuxHookFacts, verdict: AuxHookVerdict) -> DispatchOutcome {
    let attempted = !events_for(facts, verdict).is_empty();
    DispatchOutcome {
        attempted,
        observer_error_logged: attempted && facts.observer_raises,
        call_proceeds: true,
    }
}

/// `end_loop_aux_attempt` is idempotent: it closes only an open pair (`:295-298`).
pub fn close_loop_aux(open_pair: bool) -> bool {
    open_pair
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Null => String::new(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

fn py_int(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(0),
        Value::String(text) => text.trim().parse::<i64>().unwrap_or(0),
        Value::Bool(flag) => i64::from(*flag),
        _ => 0,
    }
}

fn str_len(value: &Value) -> usize {
    match value {
        Value::String(text) => text.chars().count(),
        Value::Null => 0,
        _ => py_str(value).chars().count(),
    }
}

/// `_field(obj, name)` (`:88-89`) over the dict-shaped wire value. `None` becomes `None`.
pub fn field<'a>(obj: &'a Value, name: &str) -> Option<&'a Value> {
    obj.get(name).filter(|value| !value.is_null())
}

/// `_system_prompt(messages, kwargs)` (`:45-54`): `system`, then `instructions`, then a leading
/// system message, else empty.
pub fn system_prompt(messages: &[Value], kwargs: &Value) -> String {
    if let Some(text) = kwargs.get("system").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(text) = kwargs.get("instructions").and_then(Value::as_str) {
        return text.to_string();
    }
    let Some(first) = messages.first() else {
        return String::new();
    };
    let Some(obj) = first.as_object() else {
        return String::new();
    };
    if obj.get("role").and_then(Value::as_str) != Some("system") {
        return String::new();
    }
    obj.get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `_first_choice_message(response)` (`:76-85`) over the dict-shaped wire value.
pub fn first_choice_message(response: &Value) -> (Option<&Value>, Option<&Value>) {
    let Some(choices) = response.get("choices").filter(|value| is_truthy(value)) else {
        return (None, None);
    };
    let Some(choice) = choices.as_array().and_then(|items| items.first()) else {
        return (None, None);
    };
    (field(choice, "message"), field(choice, "finish_reason"))
}

/// `len(kwargs.get("messages") or kwargs.get("input") or [])` from `__init__` (`:114`).
pub fn message_count(kwargs: &Value) -> usize {
    for key in ["messages", "input"] {
        if let Some(items) = kwargs
            .get(key)
            .filter(|value| is_truthy(value))
            .and_then(Value::as_array)
        {
            return items.len();
        }
    }
    0
}

/// `pre()`'s `isinstance(messages, list)` fallback (`:125-129`), distinct from `message_count`'s
/// truthiness fallback: an empty list here does NOT fall through to `input`.
pub fn pre_messages(kwargs: &Value) -> Vec<Value> {
    for key in ["messages", "input"] {
        if let Some(items) = kwargs.get(key).and_then(Value::as_array) {
            return items.clone();
        }
    }
    Vec::new()
}

/// The classified fields of `_AuxCallHooks.base`. `started_at` is injected, never read from a clock.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuxBase {
    pub session_id: String,
    pub task_id: String,
    pub turn_id: String,
    pub platform: String,
    pub aux_task: String,
    pub api_request_id: String,
    pub retry_count: i64,
    pub api_call_count: i64,
    pub model: String,
    pub provider: String,
    pub base_url: String,
    pub api_mode: String,
    pub streaming: bool,
    pub message_count: usize,
    pub plugin_id: Option<String>,
}

/// Port of `_AuxCallHooks.__init__`'s base payload (`:102-117`).
pub fn build_base(facts: &AuxHookFacts) -> AuxBase {
    let api_request_id = facts
        .metadata
        .get("api_request_id")
        .filter(|value| is_truthy(value))
        .map(py_str)
        .unwrap_or_default();
    let retry_count = facts
        .metadata
        .get("retry_count")
        .filter(|value| is_truthy(value))
        .map(py_int)
        .unwrap_or(0);
    let plugin_id = facts
        .metadata
        .get("plugin_id")
        .filter(|value| is_truthy(value))
        .map(py_str);
    AuxBase {
        session_id: facts.session_id.clone(),
        task_id: facts.parent_task_id.clone(),
        turn_id: facts.turn_id.clone(),
        platform: facts.platform.clone(),
        aux_task: facts.aux_task.clone(),
        api_request_id,
        retry_count,
        api_call_count: retry_count.saturating_add(1),
        model: facts.model.clone(),
        provider: facts.provider.clone(),
        base_url: facts.base_url.clone(),
        api_mode: facts.api_mode.clone(),
        streaming: facts.streaming,
        message_count: message_count(&facts.kwargs),
        plugin_id,
    }
}

/// The pure request metrics `_AuxCallHooks.pre` adds (`:124-141`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PreMetrics {
    pub total_chars: usize,
    pub approx_input_tokens: usize,
    pub tool_count: usize,
    pub max_tokens: Option<Value>,
    pub system_prompt: String,
    /// kwargs keys minus the `{"timeout", "http_client"}` set, sorted for deterministic wire form.
    pub request_body_keys: Vec<String>,
}

/// Port of `pre()`'s request metrics. The `_sanitize_hook_payload` call is not reproduced; sorted
/// body keys stand in for the request body's set-derived ordering.
pub fn pre_metrics(facts: &AuxHookFacts) -> PreMetrics {
    let messages = pre_messages(&facts.kwargs);
    let total_chars: usize = messages
        .iter()
        .map(|message| {
            field(message, "content")
                .filter(|value| is_truthy(value))
                .map(str_len)
                .unwrap_or(0)
        })
        .sum();
    let tool_count = facts
        .kwargs
        .get("tools")
        .filter(|value| is_truthy(value))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let max_tokens = facts
        .kwargs
        .get("max_tokens")
        .filter(|value| is_truthy(value))
        .cloned()
        .or_else(|| facts.kwargs.get("max_completion_tokens").cloned());
    let mut request_body_keys: Vec<String> = facts
        .kwargs
        .as_object()
        .map(|entries| entries.keys().cloned().collect())
        .unwrap_or_default();
    request_body_keys.retain(|key| key.as_str() != "timeout" && key.as_str() != "http_client");
    request_body_keys.sort();
    PreMetrics {
        total_chars,
        approx_input_tokens: total_chars / 4,
        tool_count,
        max_tokens,
        system_prompt: system_prompt(&messages, &facts.kwargs),
        request_body_keys,
    }
}

/// `_AuxCallHooks.post`'s `if error is not None or self.streaming` branch (`:161`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PostShape {
    /// Error or streaming: usage, finish_reason and response are all `None`.
    Zeroed,
    /// Completed response: the first choice (or injected `normalized`) supplies the fields.
    FromResponse,
}

impl PostShape {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zeroed => "zeroed",
            Self::FromResponse => "from_response",
        }
    }
}

pub fn post_shape(error_present: bool, streaming: bool) -> PostShape {
    if error_present || streaming {
        PostShape::Zeroed
    } else {
        PostShape::FromResponse
    }
}

/// The response-derived fields of the `post_auxiliary_call` payload.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PostOutcome {
    pub shape: PostShape,
    /// `f"{type(error).__name__}: {error}"[:2000]` (`:156`).
    pub error_text: Option<String>,
    pub finish_reason: Option<String>,
    pub response_model: Option<String>,
    pub assistant_content_chars: usize,
    pub assistant_tool_call_count: usize,
    pub usage_is_none: bool,
    pub response_is_none: bool,
    /// `max(0.0, ended_at - started_at)` (`:155`); both ends are injected.
    pub api_duration: f64,
}

/// Port of `_AuxCallHooks.post`'s payload decisions (`:143-185`).
pub fn post_payload(facts: &AuxHookFacts) -> PostOutcome {
    let error_text = facts.error_present.then(|| {
        format!("{}: {}", facts.error_type, facts.error_message)
            .chars()
            .take(2000)
            .collect::<String>()
    });
    let api_duration = (facts.ended_at - facts.started_at).max(0.0);
    if post_shape(facts.error_present, facts.streaming) == PostShape::Zeroed {
        return PostOutcome {
            shape: PostShape::Zeroed,
            error_text,
            finish_reason: None,
            response_model: None,
            assistant_content_chars: 0,
            assistant_tool_call_count: 0,
            usage_is_none: true,
            response_is_none: true,
            api_duration,
        };
    }
    let (message, finish_reason, usage) = if facts.normalized_present {
        (
            Some(&facts.normalized_message),
            facts.normalized_finish_reason.clone(),
            facts.normalized_usage.clone(),
        )
    } else {
        let (message, finish_reason) = first_choice_message(&facts.response);
        (
            message,
            finish_reason.and_then(Value::as_str).map(str::to_string),
            facts.usage.clone(),
        )
    };
    let content = message.and_then(|entry| field(entry, "content"));
    let tool_calls = message
        .and_then(|entry| field(entry, "tool_calls"))
        .filter(|value| is_truthy(value));
    PostOutcome {
        shape: PostShape::FromResponse,
        error_text,
        finish_reason,
        response_model: field(&facts.response, "model")
            .and_then(Value::as_str)
            .map(str::to_string),
        assistant_content_chars: content
            .and_then(Value::as_str)
            .map_or(0, |text| text.chars().count()),
        assistant_tool_call_count: tool_calls.and_then(Value::as_array).map_or(0, Vec::len),
        usage_is_none: usage.is_none(),
        response_is_none: false,
        api_duration,
    }
}
