//! Pure post-call response verification: empty/shape detection, finish-reason derivation,
//! refusal / tool-call routing and typed failure-reason copy (F4).
//!
//! Every fact is injected: no filesystem, environment, clock, config, network, lock, agent or
//! DB read and no LLM call. This module ports the decision *core* of `check_api_response` and
//! `retry_invalid_response` (`agent/turn_response_check.py:92-223`, `:241-358`) plus the real
//! pure helpers those call sites lean on. Source citations, per function, are in the doc comments.
//!
//! # What is ported (with source citations)
//!
//! * [`codex_finish_reason`] — `_codex_finish_reason` (`turn_response_check.py:47-64`).
//! * [`derive_finish_reason`] — `_derive_finish_reason` (`:67-89`): the Codex
//!   `incomplete + tool_calls -> length` reroute (#91770) and the non-Codex
//!   `stop -> length` suspicious-truncation fold. Transport calls are injected as facts.
//! * [`validate_response_shape`] — `validate_response_shape` (`turn_recovery.py:1571-1620`):
//!   the empty/malformed-response verdict. `transport.validate_response(...)` is injected as
//!   `ResponseFacts::transport_valid`.
//! * [`latest_user_display_kind`] / [`is_machinery_turn`] — `_latest_user_display_kind` and
//!   `_notification_turn_without_tool_round` (`turn_empty_response.py:42-63`).
//! * [`codex_soft_failure_error`] — `_codex_soft_failure_error` (`turn_recovery_codex.py:81-93`).
//! * [`invalid_response_failure_reason`] — `turn_failure_copy.py:156-175` (the
//!   `_INVALID_RESPONSE_CODES` table).
//! * [`exit_reason_failure`] — `exit_reason_failure` + `_EXIT_REASON_FAILURES`
//!   (`turn_failure_copy.py:132-184`).
//! * [`failure_hint_for`] — `_failure_hint_for` (`turn_recovery.py:1661-1679`).
//! * [`retry_invalid_response_action`] — the pure action selection of `retry_invalid_response`
//!   (`turn_response_check.py:241-358`).
//! * [`handle_content_policy_refusal_action`] — the action selection of
//!   `handle_content_policy_refusal` (`turn_truncation.py:722-815`).
//! * [`response_action`] — the pure routing core of `check_api_response`
//!   (`turn_response_check.py:92-223`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * No hooks, spinner, vprint, logging, persistence, fallback activation, usage fold, relay
//!   completion, DB or session mutation — each is a side effect the real call sites perform
//!   around these decisions. They are replaced by injected booleans (`activated_fallback`,
//!   `transport_valid`, `treat_stop_as_truncated`, ...).
//! * `classify_codex_soft_failure` (`turn_recovery_codex.py:105-118`) needs the full
//!   `classify_api_error` classifier; only its pure `_codex_soft_failure_error` extraction is
//!   ported here.
//! * `describe_invalid_response` stringifies SDK error objects and reads `vars(response)`;
//!   the caller injects the already-stringified `error_message` / `provider_name` instead.
//! * `repetition_copy` / `_abort_reason` (`turn_truncation.py:112-121`, `:257-269`) build copy
//!   from `is_repetition_dominated` and agent-local think-block helpers; only the finish/action
//!   routing that selects those paths is ported, not their long user-facing strings.
//! * `ResponseVerdict::as_str` is the shared `action` vocabulary of `ResponseCheckVerdict`,
//!   `InvalidResponseVerdict`, `RefusalVerdict` and `EmptyResponseVerdict` ("break",
//!   "continue", "return", "fallthrough").

use serde_json::Value;

/// The `agent.api_mode` literals that change response validation / finish derivation
/// (`agent/AGENTS.md:23`, `turn_response_check.py:68-89`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiMode {
    ChatCompletions,
    CodexResponses,
    AnthropicMessages,
    BedrockConverse,
}

impl ApiMode {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "codex_responses" => Self::CodexResponses,
            "anthropic_messages" => Self::AnthropicMessages,
            "bedrock_converse" => Self::BedrockConverse,
            _ => Self::ChatCompletions,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat_completions",
            Self::CodexResponses => "codex_responses",
            Self::AnthropicMessages => "anthropic_messages",
            Self::BedrockConverse => "bedrock_converse",
        }
    }
}

/// The shared `action` vocabulary of the turn-loop verdict dataclasses
/// (`turn_response_check.py:27-45`, `:226-238`; `turn_truncation.py:710-719`;
/// `turn_empty_response.py:66-83`): leave the retry loop, retry the call, return a result, or
/// fall through to the next recovery rung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseVerdict {
    Break,
    Continue,
    Return,
    Fallthrough,
}

impl ResponseVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Break => "break",
            Self::Continue => "continue",
            Self::Return => "return",
            Self::Fallthrough => "fallthrough",
        }
    }
}

/// Outcome of `_codex_finish_reason` (`turn_response_check.py:47-64`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexFinishReason {
    Incomplete,
    ContentFilter,
    Stop,
}

impl CodexFinishReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::ContentFilter => "content_filter",
            Self::Stop => "stop",
        }
    }
}

/// The `response.choices` shape the non-Codex validation branch inspects
/// (`turn_recovery.py:1614-1619`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoicesState {
    Absent,
    None,
    Empty,
    NonEmpty,
}

impl ChoicesState {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "none" => Self::None,
            "empty" => Self::Empty,
            "nonempty" => Self::NonEmpty,
            _ => Self::Absent,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::None => "none",
            Self::Empty => "empty",
            Self::NonEmpty => "nonempty",
        }
    }
}

/// `(invalid, error_details)` of `validate_response_shape` (`turn_recovery.py:1571-1620`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeVerdict {
    pub invalid: bool,
    pub error_details: Vec<String>,
}

/// Injected facts about one model response. Each field is one read the real helpers make on
/// the SDK response / transport / agent; here they are supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseFacts {
    pub api_mode: ApiMode,
    /// Result of `agent._get_transport().validate_response(response)`.
    pub transport_valid: bool,
    pub response_is_none: bool,
    /// Raw `response.status` (stripped/lowercased inside the helpers, as Python does).
    pub status: Option<String>,
    /// Raw `response.incomplete_details.reason` (stripped/lowercased inside the helpers).
    pub incomplete_reason: Option<String>,
    pub output_text: Option<String>,
    /// Whether the normalized response carries `tool_calls` (Codex reroute #91770).
    pub tool_calls_present: bool,
    pub choices: ChoicesState,
    /// Stringified `response.error.message` (the caller applies Python's str-filtering).
    pub error_message: Option<String>,
    /// Stringified `response.error.code` (the caller applies `int()`-compatible text).
    pub error_code: Option<String>,
    /// Non-Codex `normalized.finish_reason`.
    pub normalized_finish_reason: Option<String>,
    /// Injected `_should_treat_stop_as_truncated(finish_reason, normalized, messages)`.
    pub treat_stop_as_truncated: bool,
}

fn opt_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

impl ResponseFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let api_mode = ApiMode::parse(value.get("api_mode")?.as_str()?);
        let choices = value
            .get("choices")
            .and_then(Value::as_str)
            .map(ChoicesState::parse)
            .unwrap_or(ChoicesState::Absent);
        Some(Self {
            api_mode,
            transport_valid: value
                .get("transport_valid")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            response_is_none: value
                .get("response_is_none")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            status: opt_string(value, "status"),
            incomplete_reason: opt_string(value, "incomplete_reason"),
            output_text: opt_string(value, "output_text"),
            tool_calls_present: value
                .get("tool_calls_present")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            choices,
            error_message: opt_string(value, "error_message"),
            error_code: opt_string(value, "error_code"),
            normalized_finish_reason: opt_string(value, "normalized_finish_reason"),
            treat_stop_as_truncated: value
                .get("treat_stop_as_truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// `_codex_finish_reason` (`turn_response_check.py:47-64`): Responses API max-output
/// exhaustion is a normal Codex incomplete turn; a content-filter status is its own verdict;
/// everything else is `stop`.
pub fn codex_finish_reason(
    status: Option<&str>,
    incomplete_reason: Option<&str>,
) -> CodexFinishReason {
    let status = status.unwrap_or("").trim().to_lowercase();
    let reason = incomplete_reason
        .map(|raw| raw.trim().to_lowercase())
        .filter(|raw| !raw.is_empty());
    if status == "incomplete" {
        match reason.as_deref() {
            Some("max_output_tokens") | Some("length") => return CodexFinishReason::Incomplete,
            Some("content_filter") => return CodexFinishReason::ContentFilter,
            _ => {}
        }
    }
    CodexFinishReason::Stop
}

/// `_derive_finish_reason` (`turn_response_check.py:67-89`) over injected facts.
///
/// The Codex branch folds `incomplete + tool_calls` to `length` so a function call cut off by
/// `max_output_tokens` is retried with a boosted budget instead of replayed (#91770). The
/// non-Codex branch folds a suspicious `stop` to `length` (except on Bedrock, which is already
/// normalized at dispatch).
pub fn derive_finish_reason(facts: &ResponseFacts) -> String {
    if facts.api_mode == ApiMode::CodexResponses {
        let reason =
            codex_finish_reason(facts.status.as_deref(), facts.incomplete_reason.as_deref());
        if reason == CodexFinishReason::Incomplete && facts.tool_calls_present {
            return "length".to_string();
        }
        return reason.as_str().to_string();
    }
    let finish = facts.normalized_finish_reason.clone().unwrap_or_default();
    if facts.api_mode != ApiMode::BedrockConverse
        && facts.treat_stop_as_truncated
        && finish == "stop"
    {
        return "length".to_string();
    }
    finish
}

/// `validate_response_shape` (`turn_recovery.py:1571-1620`): `(invalid, error_details)` for
/// an empty/malformed HTTP-200 body. A Codex `failed`/`cancelled` status is invalid (so the
/// fallback chain triggers); an empty Codex `output` with non-empty `output_text` is deferred
/// to normalization (valid here).
pub fn validate_response_shape(facts: &ResponseFacts) -> ShapeVerdict {
    fn verdict(invalid: bool, detail: &str) -> ShapeVerdict {
        ShapeVerdict {
            invalid,
            error_details: if invalid {
                vec![detail.to_string()]
            } else {
                Vec::new()
            },
        }
    }

    if facts.transport_valid {
        return verdict(false, "");
    }
    if facts.response_is_none {
        return verdict(true, "response is None");
    }
    if facts.api_mode == ApiMode::CodexResponses {
        let status = facts.status.as_deref().unwrap_or("").trim().to_lowercase();
        if status == "failed" || status == "cancelled" {
            let message = facts
                .error_message
                .clone()
                .unwrap_or_else(|| format!("Responses API returned status '{status}'"));
            return ShapeVerdict {
                invalid: true,
                error_details: vec![format!("response.status={status}: {message}")],
            };
        }
        if facts
            .output_text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .is_some()
        {
            return verdict(false, "");
        }
        return verdict(true, "response.output is empty");
    }
    let detail = match facts.api_mode {
        ApiMode::AnthropicMessages => "response.content invalid (not a non-empty list)",
        ApiMode::BedrockConverse => "Bedrock response invalid (no output or choices)",
        _ => match facts.choices {
            ChoicesState::Absent => "response has no 'choices' attribute",
            ChoicesState::None => "response.choices is None",
            ChoicesState::Empty | ChoicesState::NonEmpty => "response.choices is empty",
        },
    };
    verdict(true, detail)
}

/// `_latest_user_display_kind` (`turn_empty_response.py:42-46`): the `display_kind` of the
/// newest user row.
pub fn latest_user_display_kind(messages: &[Value]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|row| row.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|row| row.get("display_kind"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The machinery display kinds of `turn_empty_response.py:32` (mirrors
/// `gateway.response_filters.MACHINERY_DISPLAY_KINDS`).
pub const MACHINERY_DISPLAY_KINDS: [&str; 3] = [
    "internal_notification",
    "process_complete",
    "async_delegation_complete",
];

/// `_notification_turn_without_tool_round` (`turn_empty_response.py:49-63`): true when the
/// latest user row is a machinery turn no tool has followed. A `tool` row first means the model
/// already acted on the notice (keep the full empty-response ladder); any other user row is a
/// steer / recovery nudge being answered.
pub fn is_machinery_turn(messages: &[Value]) -> bool {
    for row in messages.iter().rev() {
        match row.get("role").and_then(Value::as_str) {
            Some("tool") => return false,
            Some("user") => {
                return row
                    .get("display_kind")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| MACHINERY_DISPLAY_KINDS.contains(&kind));
            }
            _ => continue,
        }
    }
    false
}

/// `{code, message}` view of a Codex `failed`/`cancelled` response error
/// (`_codex_soft_failure_error`, `turn_recovery_codex.py:81-93`). Only non-blank string values
/// are kept, matching Python's `isinstance(v, str) and v.strip()` filter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodexSoftError {
    pub code: Option<String>,
    pub message: Option<String>,
}

pub fn codex_soft_failure_error(code: Option<&str>, message: Option<&str>) -> CodexSoftError {
    let keep = |raw: Option<&str>| {
        raw.map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    CodexSoftError {
        code: keep(code),
        message: keep(message),
    }
}

/// Provider error code inside an HTTP-200 body → classifier reason
/// (`_INVALID_RESPONSE_CODES`, `turn_failure_copy.py:156-161`).
pub const INVALID_RESPONSE_CODES: [(i64, &str); 7] = [
    (429, "rate_limit"),
    (500, "server_error"),
    (502, "server_error"),
    (503, "overloaded"),
    (529, "overloaded"),
    (504, "timeout"),
    (524, "timeout"),
];

/// `invalid_response_failure_reason` (`turn_failure_copy.py:164-175`): the typed
/// `failure_reason` for an empty/malformed HTTP-200 body — the embedded provider error code
/// when it is one of [`INVALID_RESPONSE_CODES`], else the `invalid_response` site code.
pub fn invalid_response_failure_reason(error_code: Option<&str>) -> &'static str {
    let Some(raw) = error_code else {
        return "invalid_response";
    };
    let Ok(code) = raw.trim().parse::<i64>() else {
        return "invalid_response";
    };
    for (known, reason) in INVALID_RESPONSE_CODES {
        if known == code {
            return reason;
        }
    }
    "invalid_response"
}

/// `(reason, retryable, fails_turn)` verdict for a loop exit
/// (`ExitFailure`, `turn_failure_copy.py:121-152`). Prefix match: several reasons carry a
/// parenthesised detail (`local_processing_error(...)`).
pub struct ExitFailure {
    pub reason: &'static str,
    pub retryable: bool,
    pub fails_turn: bool,
}

/// Prefix table `_EXIT_REASON_FAILURES` (`turn_failure_copy.py:134-152`).
pub const EXIT_REASON_FAILURES: [(&str, &str, bool, bool); 12] = [
    ("empty_response_exhausted", "empty_response", true, false),
    (
        "all_retries_exhausted_no_response",
        "server_error",
        true,
        true,
    ),
    ("pending_tool_result", "loop_error", true, true),
    ("interpreter_shutdown", "interpreter_shutdown", false, true),
    ("local_processing_error", "loop_error", false, false),
    ("repeated_outer_errors", "loop_error", true, true),
    ("error_near_max_iterations", "loop_error", true, true),
    (
        "context_compression_timeout",
        "context_overflow",
        false,
        true,
    ),
    (
        "context_compression_exhausted",
        "context_overflow",
        false,
        true,
    ),
    (
        "ollama_runtime_context_too_small",
        "context_overflow",
        false,
        true,
    ),
    ("redirect_restart_limit_exceeded", "loop_error", true, false),
    ("rebuilt_restart_limit_exceeded", "loop_error", true, false),
];

/// `exit_reason_failure` (`turn_failure_copy.py:178-184`): the first matching prefix wins.
pub fn exit_reason_failure(turn_exit_reason: Option<&str>) -> Option<ExitFailure> {
    let reason = turn_exit_reason.unwrap_or("");
    for (prefix, code, retryable, fails_turn) in EXIT_REASON_FAILURES {
        if reason.starts_with(prefix) {
            return Some(ExitFailure {
                reason: code,
                retryable,
                fails_turn,
            });
        }
    }
    None
}

/// `_failure_hint_for` (`turn_recovery.py:1661-1679`): human-readable hint from a provider
/// error code and the injected response duration (seconds).
pub fn failure_hint_for(code: Option<i64>, api_duration: f64) -> String {
    if let Some(code) = code {
        match code {
            524 => {
                return format!("upstream provider timed out (Cloudflare 524, {api_duration:.0}s)");
            }
            504 => return format!("upstream gateway timeout (504, {api_duration:.0}s)"),
            429 => return "rate limited by upstream provider (429)".to_string(),
            500 | 502 => return format!("upstream server error ({code}, {api_duration:.0}s)"),
            503 | 529 => return format!("upstream provider overloaded ({code})"),
            _ => return format!("upstream error (code {code}, {api_duration:.0}s)"),
        }
    }
    if api_duration < 10.0 {
        format!("fast response ({api_duration:.1}s) — likely rate limited")
    } else if api_duration > 60.0 {
        format!("slow response ({api_duration:.0}s) — likely upstream timeout")
    } else {
        format!("response time {api_duration:.1}s")
    }
}

/// Injected outcomes of the side-effectful branches of `retry_invalid_response`
/// (`turn_response_check.py:241-358`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidResponseFacts {
    /// A credential-pool recovery of a Codex soft failure succeeded → retry the same call.
    pub soft_failure_recovered: bool,
    pub retry_count: i64,
    pub max_retries: i64,
    pub fallback_available: bool,
    /// `_try_activate_fallback()` succeeded (only meaningful when `fallback_available`).
    pub activated_fallback: bool,
    /// Interrupted during the jittered backoff sleep.
    pub interrupted: bool,
    /// A pending redirect asked for a rebuilt iteration.
    pub redirect_pending: bool,
}

impl InvalidResponseFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            soft_failure_recovered: bool_field("soft_failure_recovered"),
            retry_count: value
                .get("retry_count")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            max_retries: value
                .get("max_retries")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            fallback_available: bool_field("fallback_available"),
            activated_fallback: bool_field("activated_fallback"),
            interrupted: bool_field("interrupted"),
            redirect_pending: bool_field("redirect_pending"),
        })
    }
}

/// The pure action selection of `retry_invalid_response` (`turn_response_check.py:241-358`):
/// pool recovery retries; a configured fallback breaks the loop; exhausting `max_retries`
/// returns the terminal invalid-response result; an interrupt returns its result; a pending
/// redirect breaks for rebuild; otherwise continue with jittered backoff.
pub fn retry_invalid_response_action(facts: &InvalidResponseFacts) -> ResponseVerdict {
    if facts.soft_failure_recovered {
        return ResponseVerdict::Continue;
    }
    let retry_count = facts.retry_count + 1;
    let activated = facts.fallback_available && facts.activated_fallback;
    if activated {
        return ResponseVerdict::Break;
    }
    if retry_count >= facts.max_retries {
        return ResponseVerdict::Return;
    }
    if facts.interrupted {
        return ResponseVerdict::Return;
    }
    if facts.redirect_pending {
        return ResponseVerdict::Break;
    }
    ResponseVerdict::Continue
}

/// Injected outcome of the fallback attempt of `handle_content_policy_refusal`
/// (`turn_truncation.py:722-815`). A refusal is deterministic, so it is never retried: one
/// configured-fallback try, else the typed refusal result is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusalFacts {
    pub activated_fallback: bool,
}

impl RefusalFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            activated_fallback: value
                .get("activated_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

pub fn handle_content_policy_refusal_action(facts: &RefusalFacts) -> ResponseVerdict {
    if facts.activated_fallback {
        ResponseVerdict::Break
    } else {
        ResponseVerdict::Return
    }
}

/// The pure routing core of `check_api_response` (`turn_response_check.py:92-223`):
/// an invalid response shape delegates to the retry ladder; a `content_filter` finish routes to
/// the refusal handler; a `length` finish routes to the (injected) truncation verdict; every
/// other response leaves the retry loop as a success.
pub fn response_action(
    facts: &ResponseFacts,
    invalid: &InvalidResponseFacts,
    refusal: &RefusalFacts,
    truncation_action: ResponseVerdict,
) -> ResponseVerdict {
    if validate_response_shape(facts).invalid {
        return retry_invalid_response_action(invalid);
    }
    let finish_reason = derive_finish_reason(facts);
    if finish_reason == "content_filter" {
        return handle_content_policy_refusal_action(refusal);
    }
    if finish_reason == "length" {
        return truncation_action;
    }
    ResponseVerdict::Break
}
