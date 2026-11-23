//! Pure auxiliary call-outcome decisions (F3).
//!
//! Ports the three real top-level helpers in `agent/auxiliary_call_outcome.py`
//! (verified by grep — there are no others):
//!   * `embedded_provider_error(response)` — normalize the `error` object an
//!     HTTP-200 body carried instead of choices. A dict body error is returned
//!     verbatim (empty dict -> `None`); an attribute object is reduced to its
//!     non-`None` `message` / `code` fields.
//!   * `is_cancellation(error)` — a Hermes-side abort is everything that is not
//!     a Python `Exception`, plus `InterruptedError`.
//!   * `error_class(error, *, provider, model)` — the classifier's reason for
//!     one attempt, or `"unknown"` when the error is not an `Exception` or the
//!     classifier fails.
//!
//! The classifier step (`agent.error_classifier.classify_api_error`, already
//! ported as [`crate::classifier`]) is impure and is injected as
//! [`OutcomeFacts::classified_reason`], exactly as the other F3 modules inject
//! their dependencies. The exception's Python class shape is injected as the
//! `is_exception` / `is_interrupted` booleans. The `provider` / `model` args and
//! the `provider_error` reshaping belong to the injected classifier, so they
//! do not affect this layer's decision.
//!
//! [`OutcomeVerdict`] is the `outcome` vocabulary of the logical-call scope the
//! module documents (`relay_llm._finish_logical`): `success` / `failed` /
//! `cancelled`. [`outcome_for`] ports that consumer's decision — a cancellation
//! forces `cancelled`, any other error keeps the caller's outcome and carries
//! the injected classifier reason.
//!
//! No network, clock, env, filesystem, config, credentials or LLM call happens
//! here. Byte-parity lives in `tests/aux_call_outcome_parity.rs` against
//! `migration/fixtures/aux_call_outcome.json`.

#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// `agent.auxiliary_call_outcome.PROVIDER_ERROR_ATTR`: the attribute an aux
/// "invalid response" error carries when an HTTP-200 body held a provider
/// `error` object. Recorded for parity with the Python module; the reshaping
/// itself happens inside the injected classifier.
pub const PROVIDER_ERROR_ATTR: &str = "provider_error";

/// Python's fallback reason when an error cannot be classified.
const UNKNOWN: &str = "unknown";

/// The `outcome` of one auxiliary logical call (`hermes.logical_llm_call`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeVerdict {
    /// The call returned a usable completion.
    Success,
    /// The call ended in a non-cancellation error.
    Failed,
    /// Hermes aborted the call (interrupt, `/stop`, task cancel, shutdown).
    Cancelled,
}

impl OutcomeVerdict {
    /// The exact string Python records for this outcome.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Inverse of [`Self::as_str`], used by the recorded fixtures.
    pub fn from_outcome(text: &str) -> Option<Self> {
        match text {
            "success" => Some(Self::Success),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// All facts the outcome decisions need. Every value is injected by the caller:
/// the body for `embedded_provider_error`, the exception's Python class shape
/// for `is_cancellation` / `error_class`, and the classifier's verdict string.
#[derive(Debug, Clone, PartialEq)]
pub struct OutcomeFacts<'a> {
    /// The HTTP-200 body to read an `error` object from (dict or attribute wire
    /// shape). Missing / null `error` normalizes to `None`.
    pub response: &'a Value,
    /// Whether the body's `error` value was a Python `dict` (vs an attribute
    /// object with `.message` / `.code`). The two shapes normalize differently.
    pub error_is_dict: bool,
    /// Whether an error is present at all (a successful call has none).
    pub has_error: bool,
    /// `isinstance(error, Exception)` — `false` for `CancelledError`,
    /// `KeyboardInterrupt`, `SystemExit`, etc.
    pub is_exception: bool,
    /// `isinstance(error, InterruptedError)`.
    pub is_interrupted: bool,
    /// `classify_api_error(...).reason.value`, or `None` when the classifier
    /// was unavailable / raised (Python falls back to `"unknown"`).
    pub classified_reason: Option<&'a str>,
    /// `relay_llm._finish_logical` computes an error class only when the logical
    /// model name is known; otherwise the outcome is recorded without one.
    pub logical_model_name_present: bool,
}

/// The `(outcome, error_class)` pair recorded on the logical-call scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeResult {
    pub outcome: OutcomeVerdict,
    /// `None` for success and cancellation; otherwise the classifier reason.
    pub error_class: Option<String>,
}

/// Python truthiness of a JSON value, as used by `error or None`.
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

/// Port of `agent.auxiliary_call_outcome::embedded_provider_error`.
///
/// A dict body error is returned verbatim (an empty dict is falsy -> `None`).
/// An attribute object is reduced to the non-`None` `message` / `code` fields;
/// an object with neither is `None`. An absent / null `error` is `None`.
pub fn embedded_provider_error(response: &Value, error_is_dict: bool) -> Option<Value> {
    let error = response.get("error")?;
    if error.is_null() {
        return None;
    }
    if error_is_dict {
        return match error {
            Value::Object(fields) if fields.is_empty() => None,
            Value::Object(_) => Some(error.clone()),
            _ if is_truthy(error) => Some(error.clone()),
            _ => None,
        };
    }
    // On the JSON wire an attribute object is an object with `message` / `code`
    // keys. A null value is the same as an absent attribute (`getattr(..., None)`).
    let message = error.get("message").filter(|value| !value.is_null());
    let code = error.get("code").filter(|value| !value.is_null());
    if message.is_none() && code.is_none() {
        return None;
    }
    let mut fields = Map::new();
    if let Some(value) = message {
        fields.insert("message".to_string(), value.clone());
    }
    if let Some(value) = code {
        fields.insert("code".to_string(), value.clone());
    }
    if fields.is_empty() {
        None
    } else {
        Some(Value::Object(fields))
    }
}

/// Port of `agent.auxiliary_call_outcome::is_cancellation`:
/// `not isinstance(error, Exception) or isinstance(error, InterruptedError)`.
pub fn is_cancellation(facts: &OutcomeFacts<'_>) -> bool {
    !facts.is_exception || facts.is_interrupted
}

/// Port of `agent.auxiliary_call_outcome::error_class`: a non-`Exception` or a
/// failed classification yields `"unknown"`; otherwise the injected classifier
/// reason is returned as-is.
pub fn error_class(facts: &OutcomeFacts<'_>) -> String {
    if !facts.is_exception {
        return UNKNOWN.to_string();
    }
    facts.classified_reason.unwrap_or(UNKNOWN).to_string()
}

/// Port of the decision in `relay_llm._finish_logical`: with no error the caller's
/// outcome is kept; a cancellation becomes `cancelled`; any other error keeps the
/// outcome and carries an error class when the logical model name is known.
pub fn outcome_for(outcome: OutcomeVerdict, facts: &OutcomeFacts<'_>) -> OutcomeResult {
    if !facts.has_error {
        return OutcomeResult {
            outcome,
            error_class: None,
        };
    }
    if facts.logical_model_name_present {
        if is_cancellation(facts) {
            return OutcomeResult {
                outcome: OutcomeVerdict::Cancelled,
                error_class: None,
            };
        }
        return OutcomeResult {
            outcome,
            error_class: Some(error_class(facts)),
        };
    }
    OutcomeResult {
        outcome,
        error_class: None,
    }
}
