//! Pure auxiliary-hook decisions (F3).
//!
//! Ports the *decision layer* of `agent/auxiliary_hooks.py` only. Every impure
//! fact is injected by the caller: the hook registry (`_has_hook`), the event
//! bus (`_fire`), the wall clock (`time.time`), the parent-turn contextvar
//! (`_parent_turn_identity`) and observer failures. There is no event bus, env,
//! filesystem, clock, network or credential read here.
//!
//! Python helpers actually ported (no invented API):
//!   * `start_aux_call_hooks` — emit nothing unless a pre/post subscriber exists.
//!   * `_AuxCallHooks.pre` / `.post` — their `_has_hook` guards, payload metrics
//!     (`_system_prompt`, `total_chars // 4`, tool count, max_tokens fallback)
//!     and the `error or streaming -> zeroed` branch.
//!   * `_AuxCallHooks.__init__` — task-tag classification: `aux_task`,
//!     `api_request_id`, `retry_count -> api_call_count`, `plugin_id` presence
//!     and `message_count`.
//!   * `_system_prompt`, `_field`, `_first_choice_message` — pure response/key
//!     access used by those payloads.
//!   * `begin_loop_aux_attempt` / `end_loop_aux_attempt` — the main-loop
//!     suppression check (`_loop_aux_task` present means the request reports
//!     through aux events, so turn-scoped `pre/post_api_request` must NOT fire)
//!     and the idempotent close guard.
//!   * `_fire` — observer-only, fail-open dispatch: a failing subscriber is
//!     logged, never propagated.
//!
//! Out of scope by design: `_usage_summary` (cross-module normalization, already
//! in `hermes_providers::usage_ledger`) and the transport wrappers
//! (`run_with_aux_hooks` / `arun_with_aux_hooks`). Fixture parity lives in
//! `tests/aux_hooks_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// `agent.auxiliary_hooks.PRE_AUXILIARY_CALL`.
pub const PRE_AUXILIARY_CALL: &str = "pre_auxiliary_call";
/// `agent.auxiliary_hooks.POST_AUXILIARY_CALL`.
pub const POST_AUXILIARY_CALL: &str = "post_auxiliary_call";

/// Every real emit/suppress outcome in `agent/auxiliary_hooks.py`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxHookVerdict {
    /// No subscriber: `start_aux_call_hooks` returns `None`, nothing is emitted.
    Suppress,
    /// Only `pre_auxiliary_call` fires.
    EmitPre,
    /// Only `post_auxiliary_call` fires.
    EmitPost,
    /// Both events fire (in that order).
    EmitPreAndPost,
    /// `begin_loop_aux_attempt` with `_loop_aux_task`: aux events fire and the
    /// main-loop `pre/post_api_request` pair must NOT fire.
    LoopAuxSuppressMain,
    /// Normal turn: main-loop `pre/post_api_request` fire; no aux hooks start.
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

    /// True when this request dispatches an `*_auxiliary_call` event.
    pub fn emits(self) -> bool {
        matches!(
            self,
            Self::EmitPre | Self::EmitPost | Self::EmitPreAndPost | Self::LoopAuxSuppressMain
        )
    }
}

/// Injected hook-registry facts for [`start_decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuxHookFacts {
    /// `_has_hook(PRE_AUXILIARY_CALL)`.
    pub pre_subscriber: bool,
    /// `_has_hook(POST_AUXILIARY_CALL)`.
    pub post_subscriber: bool,
}

/// Port of `start_aux_call_hooks`: the handle exists iff either event has a
/// subscriber; `pre()` itself still re-checks `pre_subscriber` before firing.
pub fn start_decision(facts: &AuxHookFacts) -> AuxHookVerdict {
    match (facts.pre_subscriber, facts.post_subscriber) {
        (false, false) => AuxHookVerdict::Suppress,
        (true, false) => AuxHookVerdict::EmitPre,
        (false, true) => AuxHookVerdict::EmitPost,
        (true, true) => AuxHookVerdict::EmitPreAndPost,
    }
}

/// `_AuxCallHooks.pre`'s `if not _has_hook(PRE): return` guard.
pub fn pre_decision(pre_subscriber: bool) -> AuxHookVerdict {
    if pre_subscriber {
        AuxHookVerdict::EmitPre
    } else {
        AuxHookVerdict::Suppress
    }
}

/// `_AuxCallHooks.post`'s `if not _has_hook(POST): return` guard.
pub fn post_decision(post_subscriber: bool) -> AuxHookVerdict {
    if post_subscriber {
        AuxHookVerdict::EmitPost
    } else {
        AuxHookVerdict::Suppress
    }
}

/// `begin_loop_aux_attempt`: an agent carrying `_loop_aux_task` routes the
/// request through aux events, so main-loop api_request events are suppressed.
pub fn loop_aux_decision(loop_aux_task_present: bool) -> AuxHookVerdict {
    if loop_aux_task_present {
        AuxHookVerdict::LoopAuxSuppressMain
    } else {
        AuxHookVerdict::MainLoop
    }
}

/// Invariant guard: the turn-scoped `pre/post_api_request` pair may only fire
/// for a normal main-loop request, never for an aux call (#79733).
pub fn main_loop_api_request_allowed(verdict: AuxHookVerdict) -> bool {
    verdict == AuxHookVerdict::MainLoop
}

/// `end_loop_aux_attempt` is idempotent: it closes only an open pair.
pub fn close_loop_aux(open_hooks: bool) -> bool {
    open_hooks
}

/// Outcome of dispatching one event with an injected observer failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FireOutcome {
    /// Whether an event was dispatched to subscribers.
    pub attempted: bool,
    /// Whether the observer's exception was logged (Python `_fire` warns).
    pub observer_error_logged: bool,
    /// Always true: observers are fail-open, the aux call proceeds untouched.
    pub call_proceeds: bool,
}

/// Pure model of `_fire`: the verdict decides dispatch; a raising subscriber is
/// logged and swallowed, so `call_proceeds` never depends on `observer_raises`.
pub fn dispatch(verdict: AuxHookVerdict, observer_raises: bool) -> FireOutcome {
    let attempted = verdict.emits();
    FireOutcome {
        attempted,
        observer_error_logged: attempted && observer_raises,
        call_proceeds: true,
    }
}

// ── pure key / response access ─────────────────────────────────────────────────

/// `_field(obj, name)`: `obj.get(name)` for a dict-shaped wire value.
pub fn field<'a>(obj: &'a Value, name: &str) -> Option<&'a Value> {
    obj.get(name).filter(|value| !value.is_null())
}

/// `_system_prompt(messages, kwargs)` precedence: `system`, `instructions`,
/// then a leading system message, else empty.
pub fn system_prompt(messages: &[Value], kwargs: &Value) -> String {
    if let Some(text) = kwargs.get("system").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(text) = kwargs.get("instructions").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(first) = messages.first() {
        if let Some(obj) = first.as_object() {
            if obj.get("role").and_then(Value::as_str) == Some("system") {
                if let Some(content) = obj.get("content").and_then(Value::as_str) {
                    return content.to_string();
                }
            }
        }
    }
    String::new()
}

/// `_first_choice_message(response)` over the dict-shaped wire value.
pub fn first_choice_message(response: &Value) -> (Option<&Value>, Option<&Value>) {
    let Some(choices) = response.get("choices").filter(|value| !value.is_null()) else {
        return (None, None);
    };
    let Some(choices) = choices.as_array() else {
        return (None, None);
    };
    let Some(choice) = choices.first() else {
        return (None, None);
    };
    (field(choice, "message"), field(choice, "finish_reason"))
}

// ── Python value coercion (only the shapes the recorded fixtures inject) ──────

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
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
            .unwrap_or_else(|| number.as_f64().map_or(0, |number| number as i64)),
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

/// `len(kwargs.get("messages") or kwargs.get("input") or [])`.
pub fn message_count(kwargs: &Value) -> usize {
    for key in ["messages", "input"] {
        if let Some(value) = kwargs.get(key).filter(|value| is_truthy(value)) {
            if let Some(items) = value.as_array() {
                return items.len();
            }
        }
    }
    0
}

// ── task-tag classification in the base payload ───────────────────────────────

/// The classified fields of `_AuxCallHooks.base`. `started_at` is intentionally
/// absent: Python reads it from `time.time()` and the caller injects it.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxBase {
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

/// Injected facts for [`build_base`].
#[derive(Debug, Clone, PartialEq)]
pub struct AuxBaseFacts<'a> {
    pub aux_task: &'a str,
    pub metadata: &'a Value,
    pub base_url: &'a str,
    pub model: &'a str,
    pub provider: &'a str,
    pub api_mode: &'a str,
    pub streaming: bool,
    pub kwargs: &'a Value,
}

/// Port of `_AuxCallHooks.__init__`'s `base.update(...)`: task tag, request id,
/// `api_call_count = retry_count + 1`, and the `plugin_id` presence check.
pub fn build_base(facts: &AuxBaseFacts<'_>) -> AuxBase {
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
        aux_task: facts.aux_task.to_string(),
        api_request_id,
        retry_count,
        api_call_count: retry_count.saturating_add(1),
        model: facts.model.to_string(),
        provider: facts.provider.to_string(),
        base_url: facts.base_url.to_string(),
        api_mode: facts.api_mode.to_string(),
        streaming: facts.streaming,
        message_count: message_count(facts.kwargs),
        plugin_id,
    }
}

// ── pre payload metrics ───────────────────────────────────────────────────────

/// The pure metrics `_AuxCallHooks.pre` adds to the payload.
#[derive(Debug, Clone, PartialEq)]
pub struct PreMetrics {
    pub total_chars: usize,
    pub approx_input_tokens: usize,
    pub tool_count: usize,
    /// `kwargs.get("max_tokens") or kwargs.get("max_completion_tokens")`.
    pub max_tokens: Option<Value>,
    pub system_prompt: String,
}

/// Port of the `pre()` lines computing `total_chars`, `approx_input_tokens`,
/// `tool_count` and `max_tokens` from injected messages/kwargs.
pub fn pre_metrics(messages: &[Value], kwargs: &Value) -> PreMetrics {
    let total_chars: usize = messages
        .iter()
        .map(|message| {
            message
                .get("content")
                .filter(|value| is_truthy(value))
                .map(str_len)
                .unwrap_or(0)
        })
        .sum();
    let tool_count = kwargs
        .get("tools")
        .filter(|value| is_truthy(value))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let max_tokens = kwargs
        .get("max_tokens")
        .filter(|value| is_truthy(value))
        .cloned()
        .or_else(|| kwargs.get("max_completion_tokens").cloned());
    PreMetrics {
        total_chars,
        approx_input_tokens: total_chars / 4,
        tool_count,
        max_tokens,
        system_prompt: system_prompt(messages, kwargs),
    }
}

// ── post payload branch ───────────────────────────────────────────────────────

/// `_AuxCallHooks.post`'s `if error is not None or self.streaming` branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostShape {
    /// Error or streaming: usage/finish_reason/response are all `None`.
    Zeroed,
    /// A completed response: the first choice supplies the answer fields.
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

/// Injected facts for [`post_payload`].
#[derive(Debug, Clone, PartialEq)]
pub struct PostFacts<'a> {
    pub error_present: bool,
    pub streaming: bool,
    pub response: &'a Value,
}

/// The response-derived fields of the `post_auxiliary_call` payload.
#[derive(Debug, Clone, PartialEq)]
pub struct PostOutcome {
    pub shape: PostShape,
    pub finish_reason: Option<String>,
    pub response_model: Option<String>,
    pub assistant_content_chars: usize,
    pub assistant_tool_call_count: usize,
    pub usage_is_none: bool,
    pub response_is_none: bool,
}

/// Port of the completed-response branch of `post()`. The usage summary is an
/// injected fact (see module docs), so this records only whether it is present.
pub fn post_payload(facts: &PostFacts<'_>) -> PostOutcome {
    let shape = post_shape(facts.error_present, facts.streaming);
    if shape == PostShape::Zeroed {
        return PostOutcome {
            shape,
            finish_reason: None,
            response_model: None,
            assistant_content_chars: 0,
            assistant_tool_call_count: 0,
            usage_is_none: true,
            response_is_none: true,
        };
    }
    let (message, finish_reason) = first_choice_message(facts.response);
    let content = message.and_then(|entry| field(entry, "content"));
    let tool_calls = message
        .and_then(|entry| field(entry, "tool_calls"))
        .and_then(Value::as_array);
    PostOutcome {
        shape,
        finish_reason: finish_reason
            .and_then(Value::as_str)
            .map(|text| text.to_string()),
        response_model: field(facts.response, "model")
            .and_then(Value::as_str)
            .map(|text| text.to_string()),
        assistant_content_chars: content
            .filter(|value| value.is_string())
            .map(str_len)
            .unwrap_or(0),
        assistant_tool_call_count: tool_calls.map_or(0, Vec::len),
        usage_is_none: false,
        response_is_none: false,
    }
}
