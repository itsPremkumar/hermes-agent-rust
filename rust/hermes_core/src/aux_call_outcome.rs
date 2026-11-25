//! Pure auxiliary call-outcome decisions.
//!
//! Ports the three real top-level helpers in `agent/auxiliary_call_outcome.py`
//! (verified by grep — there are no others):
//!   * `embedded_provider_error(response)` — normalize the `error` object an
//!     HTTP-200 body carried instead of choices. A dict body error is returned
//!     verbatim (an empty dict is falsy -> `None`); an attribute object is
//!     reduced to its non-`None` `message` / `code` fields.
//!   * `is_cancellation(error)` — a Hermes-side abort is everything that is not
//!     a Python `Exception`, plus `InterruptedError`.
//!   * `error_class(error, *, provider="", model="")` — the classifier reason
//!     for one attempt, or `"unknown"` when the error is not an `Exception` or
//!     the classifier failed.
//!
//! [`outcome_for`] ports the pure decision in `relay_llm._finish_logical`
//! (`agent/relay_llm.py:463-481`): a cancellation forces `cancelled`; any other
//! error keeps the caller's outcome and carries a class only when the logical
//! model name is known. The side-effecting `_complete_logical` call is NOT
//! ported — the recorded outcome is returned instead.
//!
//! # PARTIAL — dependencies injected as facts
//!
//! `agent.error_classifier.classify_api_error` is impure (plugin/profile hooks,
//! welcome-host state), so its `reason.value` enters as
//! [`CallOutcomeFacts::classified_reason`] (`None` = Python's failed-classifier
//! fallback to `"unknown"`). The exception's Python class shape is injected as
//! `is_exception` / `is_interrupted` booleans; `provider` / `model` and the
//! `provider_error` reshaping belong to the injected classifier and do not
//! affect this layer's decision. No env, clock, filesystem, config, credential,
//! network or LLM read happens here.
//!
//! # Overlap note
//!
//! `hermes_providers::aux_call_outcome` already carries the same decisions under
//! `OutcomeFacts` / `OutcomeVerdict`. This is the requested `hermes_core`-native
//! port with `CallOutcomeFacts` / `CallOutcomeVerdict` and Python-defaulted
//! `from_value`; it shares the same fixture (`migration/fixtures/aux_call_outcome.json`).
//! Byte-parity lives in `tests/aux_call_outcome_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// `agent.auxiliary_call_outcome.PROVIDER_ERROR_ATTR`: the attribute an aux
/// "invalid response" error carries when an HTTP-200 body held a provider
/// `error` object. Recorded for parity; the reshaping is injected.
pub const PROVIDER_ERROR_ATTR: &str = "provider_error";

/// Python's fallback reason when an error cannot be classified.
const UNKNOWN: &str = "unknown";

/// The exact `outcome` vocabulary of `hermes.logical_llm_call`
/// (`relay_llm._finish_logical`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcomeVerdict {
    Success,
    Failed,
    Cancelled,
}

impl CallOutcomeVerdict {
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

/// The `(outcome, error_class)` pair recorded on the logical-call scope.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallOutcomeResult {
    pub outcome: CallOutcomeVerdict,
    /// `None` for success and cancellation; otherwise the classifier reason.
    pub error_class: Option<String>,
}

/// All facts the outcome decisions need. Every value is injected by the caller:
/// the body for `embedded_provider_error`, the exception's Python class shape
/// for `is_cancellation` / `error_class`, and the classifier's verdict string.
#[derive(Debug, Clone, PartialEq)]
pub struct CallOutcomeFacts {
    /// The HTTP-200 body to read an `error` object from (dict or attribute wire
    /// shape). Missing / null `error` normalizes to `None`.
    pub response: Value,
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
    pub classified_reason: Option<String>,
    /// `relay_llm._finish_logical` computes a class only when the logical model
    /// name is known; otherwise the outcome is recorded without one.
    pub logical_model_name_present: bool,
    /// The outcome supplied by the caller before the error was examined.
    pub outcome: CallOutcomeVerdict,
    /// `error_class(error, provider="", model="")` — defaulted empty strings.
    /// Recorded for parity; the injected classifier owns their use.
    pub provider: String,
    /// `error_class(error, provider="", model="")` — defaulted empty strings.
    pub model: String,
}

impl CallOutcomeFacts {
    /// Parse an injected fact bundle. Every optional fact uses the Python
    /// default: `provider=""`, `model=""`, `classified_reason=None` ->
    /// `"unknown"`, `error_is_dict=false`, `has_error=false`,
    /// `is_exception=false`, `is_interrupted=false`, `response=null`,
    /// `outcome="failed"`, and `logical_model_name_present=true` (the fixture
    /// harness' `model_present=True`).
    pub fn from_value(value: &Value) -> Option<Self> {
        value.as_object()?;
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let outcome = value
            .get("outcome")
            .and_then(Value::as_str)
            .and_then(CallOutcomeVerdict::from_outcome)
            .unwrap_or(CallOutcomeVerdict::Failed);
        Some(Self {
            response: value.get("response").cloned().unwrap_or(Value::Null),
            error_is_dict: bool_field("error_is_dict"),
            has_error: bool_field("has_error"),
            is_exception: bool_field("is_exception"),
            is_interrupted: bool_field("is_interrupted"),
            classified_reason: value
                .get("classified_reason")
                .and_then(Value::as_str)
                .map(str::to_string),
            logical_model_name_present: value
                .get("logical_model_name_present")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            outcome,
            provider: str_field("provider"),
            model: str_field("model"),
        })
    }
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
/// An attribute object is reduced to its non-`None` `message` / `code` fields;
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
pub fn is_cancellation(facts: &CallOutcomeFacts) -> bool {
    !facts.is_exception || facts.is_interrupted
}

/// Port of `agent.auxiliary_call_outcome::error_class`: a non-`Exception` or a
/// failed classification yields `"unknown"`; otherwise the injected classifier
/// reason is returned as-is.
pub fn error_class(facts: &CallOutcomeFacts) -> String {
    if !facts.is_exception {
        return UNKNOWN.to_string();
    }
    facts
        .classified_reason
        .as_deref()
        .unwrap_or(UNKNOWN)
        .to_string()
}

/// Pure decision of `relay_llm._finish_logical`: with no error the caller's
/// outcome is kept; a cancellation becomes `cancelled`; any other error keeps
/// the outcome and carries an error class when the logical model name is known.
pub fn outcome_for(facts: &CallOutcomeFacts) -> CallOutcomeResult {
    if !facts.has_error || !facts.logical_model_name_present {
        return CallOutcomeResult {
            outcome: facts.outcome,
            error_class: None,
        };
    }
    if is_cancellation(facts) {
        return CallOutcomeResult {
            outcome: CallOutcomeVerdict::Cancelled,
            error_class: None,
        };
    }
    CallOutcomeResult {
        outcome: facts.outcome,
        error_class: Some(error_class(facts)),
    }
}
