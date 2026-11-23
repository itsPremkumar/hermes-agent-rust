//! Pure parameter-rejection recovery decisions for auxiliary fallback candidates (F3).
//!
//! Ports the *decision layer* of `agent/auxiliary_fallback_recovery.py`
//! (`reapply_repairs`, the `(response, failure, repairs)` outcome vocabulary of
//! `send_with_parameter_rungs` / `send_with_parameter_rungs_async` and the
//! `_parameter_ladder` rung sequence) together with the real helpers those call
//! in `agent/auxiliary_client.py` and `agent/auxiliary_error_policy.py`:
//!
//!   * `_without_temperature`, `_without_max_tokens`,
//!     `_without_structured_output_format`, `_without_reasoning_fields`,
//!     `with_reasoning_floor` — the five strips of `_parameter_rungs`, in order.
//!   * `_ladder_parameter_rungs` — first matching unsent rung whose strip changes
//!     the wire request, chained in whatever order the provider rejects fields;
//!     `_param_rung_accepts` — whether a later rung may handle the narrowed failure.
//!   * `resend_cannot_help`, `benches_provider`, `fallback_label`,
//!     `ladder_accepts` — the classification decisions behind that accept gate.
//!
//! Every impure fact is injected: the physical `send` result, the classified
//! failure verdict, each rung's rejection-predicate result, the response value
//! and the "remember rejection" side effect (a no-op here). The error-string
//! predicates themselves belong to `agent/error_classifier.py` (already ported as
//! [`crate::classifier`]); their booleans arrive in [`SendFacts::rung_matches`].
//! No network, clock, env, filesystem, credentials or LLM read here.
//!
//! Fixture parity lives in `tests/aux_fallback_recovery_parity.rs`.

#![forbid(unsafe_code)]

use crate::classifier::FailoverReason;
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

/// `_parameter_rungs` order. The max-tokens predicate (which also checks that a
/// cap was requested) is evaluated by the fixture generator; its result is the
/// corresponding bit of [`SendFacts::rung_matches`].
pub const PARAMETER_RUNGS: [Repair; 5] = [
    Repair::WithoutTemperature,
    Repair::WithoutStructuredOutputFormat,
    Repair::WithReasoningFloor,
    Repair::WithoutReasoningFields,
    Repair::WithoutMaxTokens,
];

/// Every real outcome of `send_with_parameter_rungs` / `_ladder_parameter_rungs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxRecoveryVerdict {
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

impl AuxRecoveryVerdict {
    /// Wire name used by the recorded fixtures.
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

/// `agent.auxiliary_client._without_temperature`: presence-based, so a `null`
/// temperature still counts as being on the wire.
pub fn without_temperature(kwargs: &Value) -> Option<Value> {
    if !kwargs.is_object() || kwargs.get("temperature").is_none() {
        return None;
    }
    let mut retry = kwargs.clone();
    object_mut(&mut retry)?.remove("temperature");
    Some(retry)
}

/// `agent.auxiliary_client._without_max_tokens`: always a copy; a route may
/// inject the cap after the wire kwargs were built, so an unchanged request can
/// still be the right retry.
pub fn without_max_tokens(kwargs: &Value) -> Value {
    let mut retry = kwargs.clone();
    if let Some(object) = object_mut(&mut retry) {
        object.remove("max_tokens");
        object.remove("max_completion_tokens");
    }
    retry
}

/// `agent.auxiliary_structured_output._without_structured_output_format`.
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

/// `agent.auxiliary_client._without_reasoning_fields`.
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

/// `agent.auxiliary_reasoning_floor.with_reasoning_floor`: lift every thinking-OFF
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
    let nested = object.get("extra_body").and_then(Value::as_object).and_then(|extra_body| {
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

/// `agent.auxiliary_fallback_recovery.reapply_repairs`: `kwargs = strip(kwargs) or kwargs`.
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

// ── classification decisions over injected failure facts ──────────────────────

/// The pure fields of `auxiliary_error_policy.Failure` / `ClassifiedError` that
/// the recovery decisions read. The error-string to verdict step is upstream.
#[derive(Debug, Clone, PartialEq)]
pub struct FailureFacts {
    pub reason: FailoverReason,
    pub retryable: bool,
    pub should_fallback: bool,
    pub should_rotate_credential: bool,
    pub rejects_parameter: bool,
    /// `error_context["interrupted"]` (a cancelled task).
    pub interrupted: bool,
    /// `error_context["transport"] == "connection"`.
    pub transport_connection: bool,
    pub statusless_structured: bool,
    pub hook_declines_fallback: bool,
    pub route_rejects_model: bool,
    pub quota_exhausted: bool,
}

impl Default for FailureFacts {
    fn default() -> Self {
        Self {
            reason: FailoverReason::Unknown,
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

/// `auxiliary_error_policy.resend_cannot_help`: a cancelled task or a policy
/// refusal is unchanged by any strip.
pub fn resend_cannot_help(failure: &FailureFacts) -> bool {
    matches!(
        failure.reason,
        FailoverReason::DataPolicyDenied
            | FailoverReason::ContentPolicyBlocked
            | FailoverReason::GuardrailBlocked
    ) || failure.interrupted
}

/// `auxiliary_error_policy.benches_provider`.
pub fn benches_provider(failure: &FailureFacts) -> bool {
    failure.reason == FailoverReason::Billing || failure.quota_exhausted
}

fn is_request_shape(reason: FailoverReason) -> bool {
    matches!(
        reason,
        FailoverReason::FormatError
            | FailoverReason::RoleAlternation
            | FailoverReason::MultimodalToolContentUnsupported
            | FailoverReason::ReasoningMandatory
            | FailoverReason::LlamaCppGrammarPattern
            | FailoverReason::ImageTooLarge
            | FailoverReason::ImageCorrupt
            | FailoverReason::InvalidEncryptedContent
            | FailoverReason::ThinkingSignature
            | FailoverReason::ContextOverflow
            | FailoverReason::PayloadTooLarge
            | FailoverReason::OAuthLongContextBetaForbidden
    )
}

/// `auxiliary_error_policy.fallback_label`, including the `rung_spent` switch
/// that turns a request-shape rejection into "model incompatible with route".
pub fn fallback_label(failure: &FailureFacts, rung_spent: bool) -> Option<String> {
    const MODEL_INCOMPATIBLE: &str = "model incompatible with route";
    let structured = failure
        .statusless_structured
        .then(|| "structured provider error".to_string());
    if failure.hook_declines_fallback {
        return None;
    }
    if benches_provider(failure) {
        return Some("payment error".to_string());
    }
    if failure.reason == FailoverReason::Timeout {
        return Some(
            if failure.transport_connection {
                "connection error"
            } else {
                "request timed out"
            }
            .to_string(),
        );
    }
    let labelled = match failure.reason {
        FailoverReason::Auth | FailoverReason::AuthPermanent => Some("auth error"),
        FailoverReason::Billing => Some("payment error"),
        FailoverReason::RateLimit | FailoverReason::UpstreamRateLimit => Some("rate limit"),
        FailoverReason::ModelNotFound => Some("model not found"),
        FailoverReason::ModelEntitlement => Some(MODEL_INCOMPATIBLE),
        FailoverReason::IncompleteResponse => Some("invalid provider response"),
        FailoverReason::Overloaded => Some("provider overloaded"),
        FailoverReason::ServerError => Some("server error"),
        FailoverReason::LongContextTier => Some("long context tier"),
        _ => None,
    };
    if let Some(label) = labelled {
        return Some(label.to_string());
    }
    if failure.reason == FailoverReason::ContentPolicyBlocked
        || !(failure.retryable || failure.should_fallback)
    {
        return None;
    }
    if failure.rejects_parameter
        || (is_request_shape(failure.reason) && !failure.route_rejects_model)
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
        // Python: `reason.value.replace("_", " ")`.
        Some(failure.reason.as_str().replace('_', " "))
    } else {
        structured
    }
}

/// `auxiliary_error_policy.ladder_accepts`.
pub fn ladder_accepts(failure: &FailureFacts, rung_spent: bool) -> bool {
    failure.should_rotate_credential || fallback_label(failure, rung_spent).is_some()
}

/// `agent.auxiliary_client._param_rung_accepts`: another parameter field may be
/// rejected next, or a later (credential/fallback) rung acts on the changed request.
pub fn param_rung_accepts(failure: &FailureFacts) -> bool {
    failure.rejects_parameter || ladder_accepts(failure, true)
}

// ── the retry driver ───────────────────────────────────────────────────────────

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
    fn matched(&self, repair: Repair) -> bool {
        PARAMETER_RUNGS
            .iter()
            .position(|candidate| *candidate == repair)
            .and_then(|index| self.rung_matches.get(index))
            .copied()
            == Some(true)
    }
}

/// All injected facts the driver needs; no transport or classification runs here.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxRecoveryFacts {
    /// The kwargs of the primary send.
    pub kwargs: Value,
    /// Scripted sends: index 0 is the primary, the rest are parameter-rung retries.
    pub sends: Vec<SendFacts>,
}

/// The complete `(verdict, response, kwargs, repairs, failure, attempts)` result.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxRecoveryOutcome {
    pub verdict: AuxRecoveryVerdict,
    pub response: Option<Value>,
    pub kwargs: Value,
    pub repairs: Vec<Repair>,
    pub failure_reason: Option<FailoverReason>,
    pub attempts: usize,
}

/// Port of the `next(rung for rung in rungs if predicate(error) and strip(kwargs) is not None)` line.
pub fn select_rung(available: &[Repair], current: &SendFacts, kwargs: &Value) -> Option<Repair> {
    available
        .iter()
        .copied()
        .find(|repair| current.matched(*repair) && repair.strip(kwargs).is_some())
}

/// Port of `_ladder_parameter_rungs` + `_rung`'s accept branch, driving the
/// outcome vocabulary of `send_with_parameter_rungs`.
pub fn send_with_parameter_rungs(facts: &AuxRecoveryFacts) -> AuxRecoveryOutcome {
    let primary = match facts.sends.first() {
        Some(send) => send,
        None => {
            return AuxRecoveryOutcome {
                verdict: AuxRecoveryVerdict::Exhausted,
                response: None,
                kwargs: facts.kwargs.clone(),
                repairs: Vec::new(),
                failure_reason: None,
                attempts: 0,
            };
        }
    };
    if primary.ok {
        return AuxRecoveryOutcome {
            verdict: AuxRecoveryVerdict::FirstSuccess,
            response: primary.response.clone(),
            kwargs: facts.kwargs.clone(),
            repairs: Vec::new(),
            failure_reason: None,
            attempts: 1,
        };
    }

    let mut failure = match &primary.failure {
        Some(failure) => failure.clone(),
        None => FailureFacts::default(),
    };
    let mut kwargs = facts.kwargs.clone();
    let mut repairs: Vec<Repair> = Vec::new();
    let mut available: Vec<Repair> = PARAMETER_RUNGS.to_vec();
    let mut attempts = 1usize;

    while !available.is_empty() && !resend_cannot_help(&failure) {
        let current = match facts.sends.get(attempts - 1) {
            Some(send) => send,
            None => break,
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
            repairs.push(hit);
            return AuxRecoveryOutcome {
                verdict: AuxRecoveryVerdict::Recovered,
                response: send.response.clone(),
                kwargs: retry_kwargs,
                repairs,
                failure_reason: None,
                attempts,
            };
        }
        let next = match &send.failure {
            Some(failure) => failure.clone(),
            None => FailureFacts::default(),
        };
        if !param_rung_accepts(&next) {
            // `_rung` re-raises `failure.error` outside its except handler.
            return AuxRecoveryOutcome {
                verdict: AuxRecoveryVerdict::Reraised,
                response: None,
                kwargs,
                repairs,
                failure_reason: Some(next.reason),
                attempts,
            };
        }
        kwargs = retry_kwargs;
        repairs.push(hit);
        failure = next;
    }

    AuxRecoveryOutcome {
        verdict: AuxRecoveryVerdict::Exhausted,
        response: None,
        kwargs,
        repairs,
        failure_reason: Some(failure.reason),
        attempts,
    }
}
