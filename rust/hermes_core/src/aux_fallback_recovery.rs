//! Pure parameter-rejection recovery decisions for auxiliary fallback candidates (F3/F4).
//!
//! Side-effect-free port of the decision layer of
//! `agent/auxiliary_fallback_recovery.py` (`reapply_repairs`, the
//! `(response, failure, repairs)` outcome vocabulary of
//! `send_with_parameter_rungs` / `send_with_parameter_rungs_async` and the
//! `_parameter_ladder` rung sequence), together with the real helpers it calls:
//!
//! * `auxiliary_client.py` — `_without_temperature`, `_without_max_tokens`,
//!   `_without_reasoning_fields`, `_param_rung_accepts` and the ordered
//!   `_parameter_rungs` table (`:7451-7475`).
//! * `auxiliary_structured_output.py` — `_without_structured_output_format`
//!   (`:114-127`).
//! * `auxiliary_reasoning_floor.py` — `with_reasoning_floor` (`:50-71`), a step
//!   UP to the lowest effort, not a strip.
//! * `auxiliary_error_policy.py` — `resend_cannot_help`, `fallback_label`,
//!   `ladder_accepts` (`:72-109`).
//!
//! Every external fact is injected through [`AuxFallbackFacts`]: the physical
//! `send` result (including each attempt's classified failure), the rejected-
//! field predicates (`rung_matches`, one bit per rung in [`PARAMETER_RUNGS`])
//! and the response value. There is no clock, RNG, sleep, logger, client call,
//! filesystem, env, network, credential or LLM read here.
//!
//! # PARTIAL (documented honestly)
//!
//! * The real ladder drivers (`_drive_ladder`, `_drive_ladder_async`), the
//!   `remember_*` route memoisation and `logger.info` calls are not performed;
//!   their observable choices arrive as injected booleans/results. The error-
//!   string predicates (`_is_unsupported_parameter_error`,
//!   `_is_structured_output_rejection`, `_is_reasoning_required_rejection`,
//!   `_is_reasoning_field_rejection`, `_is_max_tokens_rejection`) live in
//!   `agent/auxiliary_client.py` / `agent/error_classifier.py`; their booleans
//!   are the fixture's `rung_matches` bits, not recomputed here.
//! * `ClassifiedError` is represented by [`FailureFacts`] with the reason as a
//!   string (`FailoverReason.value`), so the Python enum identity checks become
//!   string comparisons. The upstream classifier is out of scope.
//! * Response/failure objects are opaque JSON stand-ins; no provider object is
//!   constructed or re-raised. The async twin shares the same decision core.
//! * Fixture parity lives in `tests/aux_fallback_recovery_parity.rs`.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::Value;

/// `agent.auxiliary_reasoning_floor.REASONING_FLOOR_EFFORT`.
pub const REASONING_FLOOR_EFFORT: &str = "low";

/// Values the reasoning-floor rung treats as "thinking OFF".
const DISABLED_EFFORTS: [&str; 5] = ["none", "off", "disabled", "false", "0"];

/// `agent.auxiliary_profile_gates.PROFILE_REASONING_KEYS`.
const PROFILE_REASONING_KEYS: [&str; 10] = [
    "reasoning",
    "reasoning_effort",
    "thinking",
    "thinking_config",
    "thinkingconfig",
    "thinking_budget",
    "thinkingbudget",
    "enable_thinking",
    "think",
    "verbosity",
];

const MODEL_INCOMPATIBLE: &str = "model incompatible with route";

/// One strip of `_parameter_rungs`, named after the helper it ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repair {
    /// `_without_temperature`
    WithoutTemperature,
    /// `auxiliary_structured_output._without_structured_output_format`
    WithoutStructuredOutputFormat,
    /// `auxiliary_reasoning_floor.with_reasoning_floor` (a step UP, not a strip)
    WithReasoningFloor,
    /// `_without_reasoning_fields`
    WithoutReasoningFields,
    /// `_without_max_tokens` (never returns `None`)
    WithoutMaxTokens,
}

impl Repair {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WithoutTemperature => "temperature",
            Self::WithoutStructuredOutputFormat => "structured_output_format",
            Self::WithReasoningFloor => "reasoning_floor",
            Self::WithoutReasoningFields => "reasoning_fields",
            Self::WithoutMaxTokens => "max_tokens",
        }
    }

    /// The strip: `None` when the field was not on the wire, so the ladder never
    /// re-sends an unchanged request. `WithoutMaxTokens` is the one exception,
    /// mirroring the source's comment about relays/gateways injecting the cap.
    pub fn strip(self, kwargs: &Value) -> Option<Value> {
        match self {
            Self::WithoutTemperature => without_temperature(kwargs),
            Self::WithoutStructuredOutputFormat => without_structured_output_format(kwargs),
            Self::WithReasoningFloor => with_reasoning_floor(kwargs),
            Self::WithoutReasoningFields => without_reasoning_fields(kwargs),
            Self::WithoutMaxTokens => Some(without_max_tokens(kwargs)),
        }
    }
}

/// `_parameter_rungs` order (`auxiliary_client.py:7451-7475`).
pub const PARAMETER_RUNGS: [Repair; 5] = [
    Repair::WithoutTemperature,
    Repair::WithoutStructuredOutputFormat,
    Repair::WithReasoningFloor,
    Repair::WithoutReasoningFields,
    Repair::WithoutMaxTokens,
];

/// The four real outcomes of `send_with_parameter_rungs` / `_parameter_ladder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    /// `(response, None, ())` — the primary send answered.
    FirstSuccess,
    /// `(response, None, repairs)` — a parameter rung recovered the call.
    Recovered,
    /// `(None, failure, repairs)` — the rungs were spent or no rung applied.
    Exhausted,
    /// `_rung` re-raised the provider's own error: the narrowed failure was not
    /// accepted by `_param_rung_accepts`.
    Reraised,
}

impl RecoveryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FirstSuccess => "first_success",
            Self::Recovered => "recovered",
            Self::Exhausted => "exhausted",
            Self::Reraised => "reraised",
        }
    }

    /// True when the call carries a response back to its caller.
    pub fn has_response(self) -> bool {
        matches!(self, Self::FirstSuccess | Self::Recovered)
    }
}

/// Full composed result of one injected fact bundle, matching the fixture's
/// `expected` object exactly.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuxFallbackVerdict {
    pub verdict: RecoveryKind,
    pub response: Option<Value>,
    pub kwargs: Value,
    pub repairs: Vec<String>,
    pub failure_reason: Option<String>,
    pub attempts: usize,
}

// ── strips (ported one-for-one, including their `None` semantics) ─────────────

fn py_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Remove a key and report whether its value was non-`None` in Python terms.
fn pop_not_none(object: &mut serde_json::Map<String, Value>, key: &str) -> bool {
    match object.remove(key) {
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

fn object_mut(value: &mut Value) -> Option<&mut serde_json::Map<String, Value>> {
    if value.is_object() {
        value.as_object_mut()
    } else {
        None
    }
}

/// `auxiliary_client._without_temperature`: presence-based, so a `null`
/// temperature still counts as being on the wire.
pub fn without_temperature(kwargs: &Value) -> Option<Value> {
    if !kwargs.is_object() || kwargs.get("temperature").is_none() {
        return None;
    }
    let mut retry = kwargs.clone();
    object_mut(&mut retry)?.remove("temperature");
    Some(retry)
}

/// `auxiliary_client._without_max_tokens`: always a copy; a route may inject
/// the cap after the wire kwargs were built, so an unchanged request can still
/// be the right retry.
pub fn without_max_tokens(kwargs: &Value) -> Value {
    let mut retry = kwargs.clone();
    if let Some(object) = object_mut(&mut retry) {
        object.remove("max_tokens");
        object.remove("max_completion_tokens");
    }
    retry
}

/// `auxiliary_structured_output._without_structured_output_format`.
pub fn without_structured_output_format(kwargs: &Value) -> Option<Value> {
    if !kwargs.is_object() {
        return None;
    }
    let mut retry = kwargs.clone();
    let object = object_mut(&mut retry)?;
    let mut changed = pop_not_none(object, "response_format");
    let nested = object
        .get("extra_body")
        .and_then(Value::as_object)
        .and_then(|extra_body| {
            if !extra_body.contains_key("response_format") {
                return None;
            }
            let remaining: Vec<(String, Value)> = extra_body
                .iter()
                .filter(|(key, _)| key.as_str() != "response_format")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            Some(if remaining.is_empty() {
                None
            } else {
                Some(Value::Object(remaining.into_iter().collect()))
            })
        });
    if let Some(replacement) = nested {
        match replacement {
            Some(value) => {
                object.insert("extra_body".to_string(), value);
            }
            None => {
                object.remove("extra_body");
            }
        }
        changed = true;
    }
    if changed { Some(retry) } else { None }
}

fn is_disabled(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(map)) if map.get("enabled") == Some(&Value::Bool(false)))
}

fn is_reasoning_key(key: &str) -> bool {
    let normalized = key.trim().to_lowercase();
    PROFILE_REASONING_KEYS.contains(&normalized.as_str())
}

/// `auxiliary_client._without_reasoning_fields`.
pub fn without_reasoning_fields(kwargs: &Value) -> Option<Value> {
    if !kwargs.is_object() {
        return None;
    }
    let mut retry = kwargs.clone();
    let object = object_mut(&mut retry)?;
    let mut changed = pop_not_none(object, "reasoning_effort");
    changed = pop_not_none(object, "_reasoning_config") || changed;
    let nested = object
        .get("extra_body")
        .and_then(Value::as_object)
        .and_then(|extra_body| {
            if !extra_body.keys().any(|key| is_reasoning_key(key)) {
                return None;
            }
            let remaining: Vec<(String, Value)> = extra_body
                .iter()
                .filter(|(key, _)| !is_reasoning_key(key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            Some(if remaining.is_empty() {
                None
            } else {
                Some(Value::Object(remaining.into_iter().collect()))
            })
        });
    if let Some(replacement) = nested {
        match replacement {
            Some(value) => {
                object.insert("extra_body".to_string(), value);
            }
            None => {
                object.remove("extra_body");
            }
        }
        changed = true;
    }
    if changed { Some(retry) } else { None }
}

fn disabled_effort(value: Option<&Value>) -> bool {
    let text = py_str(value);
    let normalized = text.trim().to_lowercase();
    DISABLED_EFFORTS.contains(&normalized.as_str())
}

fn floored_config() -> Value {
    let mut config = serde_json::Map::new();
    config.insert("enabled".to_string(), Value::Bool(true));
    config.insert(
        "effort".to_string(),
        Value::String(REASONING_FLOOR_EFFORT.to_string()),
    );
    Value::Object(config)
}

/// `auxiliary_reasoning_floor.with_reasoning_floor`: lift every thinking-OFF
/// encoding to the lowest effort instead of dropping the field.
pub fn with_reasoning_floor(kwargs: &Value) -> Option<Value> {
    if !kwargs.is_object() {
        return None;
    }
    let mut retry = kwargs.clone();
    let object = object_mut(&mut retry)?;
    let mut changed = false;
    if disabled_effort(object.get("reasoning_effort")) {
        object.insert(
            "reasoning_effort".to_string(),
            Value::String(REASONING_FLOOR_EFFORT.to_string()),
        );
        changed = true;
    }
    if is_disabled(object.get("_reasoning_config")) {
        object.insert("_reasoning_config".to_string(), floored_config());
        changed = true;
    }
    let nested = object
        .get("extra_body")
        .and_then(Value::as_object)
        .and_then(|extra_body| {
            let reasoning = extra_body.get("reasoning");
            let disabled = is_disabled(reasoning)
                || matches!(reasoning, Some(Value::Object(map)) if disabled_effort(map.get("effort")));
            if !disabled {
                return None;
            }
            let mut replacement = extra_body.clone();
            replacement.insert("reasoning".to_string(), floored_config());
            Some(Value::Object(replacement))
        });
    if let Some(replacement) = nested {
        object.insert("extra_body".to_string(), replacement);
        changed = true;
    }
    if changed { Some(retry) } else { None }
}

/// `auxiliary_fallback_recovery.reapply_repairs`: `kwargs = strip(kwargs) or kwargs`.
/// An empty dict is falsy in Python, so a strip that empties the request is ignored.
pub fn reapply_repairs(kwargs: Value, repairs: &[Repair]) -> Value {
    let mut rebuilt = kwargs;
    for repair in repairs {
        if let Some(stripped) = repair.strip(&rebuilt) {
            if stripped
                .as_object()
                .is_some_and(|object| !object.is_empty())
            {
                rebuilt = stripped;
            }
        }
    }
    rebuilt
}

// ── classification over injected failure facts ────────────────────────────────

/// The pure fields of `auxiliary_error_policy.Failure` / `ClassifiedError` the
/// recovery decisions read. `reason` is `FailoverReason.value`.
#[derive(Debug, Clone, PartialEq)]
pub struct FailureFacts {
    pub reason: String,
    pub retryable: bool,
    pub should_fallback: bool,
    pub should_rotate_credential: bool,
    pub rejects_parameter: bool,
    pub interrupted: bool,
    pub transport_connection: bool,
    pub statusless_structured: bool,
    pub hook_declines_fallback: bool,
    pub route_rejects_model: bool,
    pub quota_exhausted: bool,
}

impl Default for FailureFacts {
    fn default() -> Self {
        Self {
            reason: "unknown".to_string(),
            retryable: false,
            should_fallback: false,
            should_rotate_credential: false,
            rejects_parameter: false,
            interrupted: false,
            transport_connection: false,
            statusless_structured: false,
            hook_declines_fallback: false,
            route_rejects_model: false,
            quota_exhausted: false,
        }
    }
}

impl FailureFacts {
    /// Missing / wrong-typed fields use the Python falsy defaults.
    pub fn from_value(value: &Value) -> Self {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        Self {
            reason,
            retryable: bool_field("retryable"),
            should_fallback: bool_field("should_fallback"),
            should_rotate_credential: bool_field("should_rotate_credential"),
            rejects_parameter: bool_field("rejects_parameter"),
            interrupted: bool_field("interrupted"),
            transport_connection: bool_field("transport_connection"),
            statusless_structured: bool_field("statusless_structured"),
            hook_declines_fallback: bool_field("hook_declines_fallback"),
            route_rejects_model: bool_field("route_rejects_model"),
            quota_exhausted: bool_field("quota_exhausted"),
        }
    }
}

/// `auxiliary_error_policy.resend_cannot_help`: a cancelled task or a policy
/// refusal is unchanged by any strip.
pub fn resend_cannot_help(failure: &FailureFacts) -> bool {
    matches!(
        failure.reason.as_str(),
        "data_policy_denied" | "content_policy_blocked" | "guardrail_blocked"
    ) || failure.interrupted
}

/// `auxiliary_error_policy.benches_provider`.
pub fn benches_provider(failure: &FailureFacts) -> bool {
    failure.reason == "billing" || failure.quota_exhausted
}

fn is_request_shape(reason: &str) -> bool {
    matches!(
        reason,
        "format_error"
            | "role_alternation"
            | "multimodal_tool_content_unsupported"
            | "reasoning_mandatory"
            | "llama_cpp_grammar_pattern"
            | "image_too_large"
            | "image_corrupt"
            | "invalid_encrypted_content"
            | "thinking_signature"
            | "context_overflow"
            | "payload_too_large"
            | "oauth_long_context_beta_forbidden"
    )
}

/// `auxiliary_error_policy.fallback_label`, including the `rung_spent` switch
/// that turns a request-shape rejection into "model incompatible with route".
pub fn fallback_label(failure: &FailureFacts, rung_spent: bool) -> Option<String> {
    let structured = failure
        .statusless_structured
        .then(|| "structured provider error".to_string());
    if failure.hook_declines_fallback {
        return None;
    }
    if benches_provider(failure) {
        return Some("payment error".to_string());
    }
    if failure.reason == "timeout" {
        return Some(
            if failure.transport_connection {
                "connection error"
            } else {
                "request timed out"
            }
            .to_string(),
        );
    }
    let labelled = match failure.reason.as_str() {
        "auth" | "auth_permanent" => Some("auth error"),
        "billing" => Some("payment error"),
        "rate_limit" | "upstream_rate_limit" => Some("rate limit"),
        "model_not_found" => Some("model not found"),
        "model_entitlement" => Some(MODEL_INCOMPATIBLE),
        "incomplete_response" => Some("invalid provider response"),
        "overloaded" => Some("provider overloaded"),
        "server_error" => Some("server error"),
        "long_context_tier" => Some("long context tier"),
        _ => None,
    };
    if let Some(label) = labelled {
        return Some(label.to_string());
    }
    if failure.reason == "content_policy_blocked" || !(failure.retryable || failure.should_fallback)
    {
        return None;
    }
    if failure.rejects_parameter
        || (is_request_shape(&failure.reason) && !failure.route_rejects_model)
    {
        if rung_spent {
            return Some(MODEL_INCOMPATIBLE.to_string());
        }
        return if failure.rejects_parameter {
            None
        } else {
            structured
        };
    }
    if failure.route_rejects_model {
        return Some(MODEL_INCOMPATIBLE.to_string());
    }
    if failure.should_fallback {
        Some(failure.reason.replace('_', " "))
    } else {
        structured
    }
}

/// `auxiliary_error_policy.ladder_accepts`.
pub fn ladder_accepts(failure: &FailureFacts, rung_spent: bool) -> bool {
    failure.should_rotate_credential || fallback_label(failure, rung_spent).is_some()
}

/// `auxiliary_client._param_rung_accepts`: another parameter field may be
/// rejected next, or a later (credential/fallback) rung acts on the changed request.
pub fn param_rung_accepts(failure: &FailureFacts) -> bool {
    failure.rejects_parameter || ladder_accepts(failure, true)
}

// ── the injected retry driver ─────────────────────────────────────────────────

/// One injected physical `send(client, kwargs)` result. `rung_matches` holds one
/// bit per [`PARAMETER_RUNGS`] entry — the real rejection predicate's result on
/// this attempt's error (and the max-tokens eligibility gate).
#[derive(Debug, Clone, PartialEq)]
pub struct SendFacts {
    pub ok: bool,
    pub response: Option<Value>,
    pub failure: Option<FailureFacts>,
    pub rung_matches: Vec<bool>,
}

impl SendFacts {
    /// Missing / wrong-typed fields use the Python falsy defaults.
    pub fn from_value(value: &Value) -> Self {
        let rung_matches = value
            .get("rung_matches")
            .and_then(Value::as_array)
            .map(|bits| {
                bits.iter()
                    .map(|bit| bit.as_bool().unwrap_or(false))
                    .collect()
            })
            .unwrap_or_default();
        let failure = value
            .get("failure")
            .filter(|item| !item.is_null())
            .map(FailureFacts::from_value);
        Self {
            ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
            response: value
                .get("response")
                .filter(|item| !item.is_null())
                .cloned(),
            failure,
            rung_matches,
        }
    }

    fn matched(&self, repair: Repair) -> bool {
        PARAMETER_RUNGS
            .iter()
            .position(|candidate| *candidate == repair)
            .and_then(|index| self.rung_matches.get(index))
            .copied()
            == Some(true)
    }
}

/// Every external fact the decision core needs; no transport runs here.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxFallbackFacts {
    /// The kwargs of the primary send.
    pub kwargs: Value,
    /// Scripted sends: index 0 is the primary, the rest are parameter-rung retries.
    pub sends: Vec<SendFacts>,
}

impl AuxFallbackFacts {
    /// Missing / wrong-typed fields use the Python falsy defaults.
    pub fn from_value(value: &Value) -> Self {
        let sends = value
            .get("sends")
            .and_then(Value::as_array)
            .map(|entries| entries.iter().map(SendFacts::from_value).collect())
            .unwrap_or_default();
        Self {
            kwargs: value
                .get("kwargs")
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
            sends,
        }
    }
}

/// Port of the `next(rung for rung in rungs if predicate(error) and strip(kwargs) is not None)` line.
pub fn select_rung(available: &[Repair], current: &SendFacts, kwargs: &Value) -> Option<Repair> {
    available
        .iter()
        .copied()
        .find(|repair| current.matched(*repair) && repair.strip(kwargs).is_some())
}

fn outcome(
    verdict: RecoveryKind,
    response: Option<Value>,
    kwargs: Value,
    repairs: Vec<String>,
    failure_reason: Option<String>,
    attempts: usize,
) -> AuxFallbackVerdict {
    AuxFallbackVerdict {
        verdict,
        response,
        kwargs,
        repairs,
        failure_reason,
        attempts,
    }
}

/// Decision core of `_parameter_ladder` + `send_with_parameter_rungs`, driven
/// entirely by injected facts. Each rung is used at most once and in the real
/// table order; a strip that changes nothing is skipped.
pub fn aux_fallback_verdict(facts: &AuxFallbackFacts) -> AuxFallbackVerdict {
    let Some(primary) = facts.sends.first() else {
        return outcome(
            RecoveryKind::Exhausted,
            None,
            facts.kwargs.clone(),
            Vec::new(),
            None,
            0,
        );
    };
    if primary.ok {
        return outcome(
            RecoveryKind::FirstSuccess,
            primary.response.clone(),
            facts.kwargs.clone(),
            Vec::new(),
            None,
            1,
        );
    }

    let mut failure = primary.failure.clone().unwrap_or_default();
    let mut kwargs = facts.kwargs.clone();
    let mut repairs: Vec<String> = Vec::new();
    let mut available: Vec<Repair> = PARAMETER_RUNGS.to_vec();
    let mut attempts = 1usize;

    while !available.is_empty() && !resend_cannot_help(&failure) {
        let Some(current) = facts.sends.get(attempts - 1) else {
            break;
        };
        let Some(hit) = select_rung(&available, current, &kwargs) else {
            break;
        };
        let Some(index) = available.iter().position(|repair| *repair == hit) else {
            break;
        };
        available.remove(index);
        let Some(retry_kwargs) = hit.strip(&kwargs) else {
            break;
        };
        let Some(send) = facts.sends.get(attempts) else {
            break;
        };
        attempts += 1;
        if send.ok {
            repairs.push(hit.as_str().to_string());
            return outcome(
                RecoveryKind::Recovered,
                send.response.clone(),
                retry_kwargs,
                repairs,
                None,
                attempts,
            );
        }
        let next = send.failure.clone().unwrap_or_default();
        if !param_rung_accepts(&next) {
            // `_rung` re-raises `failure.error` outside its except handler.
            return outcome(
                RecoveryKind::Reraised,
                None,
                kwargs,
                repairs,
                Some(next.reason),
                attempts,
            );
        }
        kwargs = retry_kwargs;
        repairs.push(hit.as_str().to_string());
        failure = next;
    }

    outcome(
        RecoveryKind::Exhausted,
        None,
        kwargs,
        repairs,
        Some(failure.reason),
        attempts,
    )
}
