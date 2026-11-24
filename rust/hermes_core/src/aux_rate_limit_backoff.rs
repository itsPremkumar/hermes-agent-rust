//! Pure same-credential rate-limit backoff decisions (F4).
//!
//! Side-effect-free port of the decision cores in
//! `agent/auxiliary_rate_limit_backoff.py`: one same-key retry can be spent
//! after a 429 / Bedrock throttle, and the recovery ladder owns its wait.
//! Every external read is injected through [`RateLimitFacts`]; there is no
//! clock, RNG, sleep, logger, client call, filesystem, env, network, credential
//! or LLM read here.
//!
//! # What is ported (with source citations)
//!
//! * [`rate_limit_retry_after`] — `rate_limit_retry_after` (`:29-36`): the
//!   provider-declared cooldown, falling back to a botocore response dict's
//!   `ResponseMetadata.HTTPHeaders` and dropping non-positive values.
//! * [`rate_limit_wait`] / [`rate_limit_wait_for`] — `rate_limit_wait`
//!   (`:39-46`): honour a declared cooldown up to 5 s, otherwise the
//!   jittered-backoff schedule with base 1 s and cap 4 s
//!   (`retry_utils.py:121-134,185-195`).
//! * [`rate_limit_rungs_decision`] — `rate_limit_retry_rungs` (`:49-71`): the
//!   single wait/call rung, its yielded `_LadderStep` sequence and the
//!   `(response, None)` / `(None, failure)` / re-raised-error outcome; plus
//!   `f"{route.task or 'call'}{route.tag}"` (`:56`) via [`route_label`].
//! * [`backoff_base`] — the deterministic base of `jittered_backoff`
//!   (`retry_utils.py:129-130`), `min(base * 2^(attempt-1), cap)`, 1-based.
//!
//! # PARTIAL (documented honestly)
//!
//! * `parse_retry_after_seconds` (`retry_utils.py:30-64`) parses numeric
//!   headers, body fields and HTTP dates using the current clock. Its result
//!   is injected as `provider_retry_after` / `botocore_headers_retry_after`;
//!   the HTTP-date arm is never evaluated here.
//! * `jittered_backoff` adds a clock/counter-seeded uniform term. Only its
//!   jitter-free base is reproduced; fixtures neutralise the jitter so waits
//!   are deterministic.
//! * There is no real sleep, logger, client re-send or exception chain. Steps
//!   are returned as data; `response_label` and `failure_error_label` stand in
//!   for the opaque objects the Python generator returns or re-raises, and
//!   `accepts` / `same_key_retry` are the injected verdict predicates from
//!   `agent/auxiliary_error_policy.py` (`ladder_accepts`, `same_key_retry`).
//!   With `RATE_LIMIT_RETRIES = 1` the loop's same-key check decides only
//!   whether another rung would run; the returned tuple is the same either way.
//! * Fixture parity lives in `tests/aux_rate_limit_backoff_parity.rs`.

use serde::Serialize;
use serde_json::Value;

/// `agent/auxiliary_rate_limit_backoff.py:20` — one same-credential retry.
pub const RATE_LIMIT_RETRIES: i64 = 1;
/// `:22` — base delay of the jittered exponential backoff.
pub const RATE_LIMIT_BACKOFF_BASE: f64 = 1.0;
/// `:23` — ceiling of the jittered exponential backoff.
pub const RATE_LIMIT_BACKOFF_CAP: f64 = 4.0;
/// `:26` — a longer provider cooldown is not waited out inside an aux call.
pub const RATE_LIMIT_RETRY_AFTER_CAP: f64 = 5.0;

/// Every external fact the three helpers read, injected as literal values.
/// Missing or wrong-typed fields use Python's falsy/empty defaults; there is
/// no `unwrap`/`expect` on a production path.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateLimitFacts {
    /// Positive-filtered result of `retry_utils.provider_retry_after_seconds`
    /// on the failure's error (`response.headers` / `body.retry_after`).
    pub provider_retry_after: Option<f64>,
    /// `isinstance(getattr(exc, "response", None), dict)` (`:34`).
    pub botocore_response_dict: bool,
    /// `parse_retry_after_seconds(response["ResponseMetadata"]["HTTPHeaders"])`
    /// on that dict (`:35`); zero means "declared but unusable".
    pub botocore_headers_retry_after: Option<f64>,
    /// 1-based retry attempt passed to `rate_limit_wait` (`:39`).
    pub attempt: i64,
    /// `route.task` (`:56`); the empty string selects the `"call"` fallback.
    pub route_task: String,
    /// `route.tag` (`:56`).
    pub route_tag: String,
    /// The call rung returned a response instead of raising.
    pub call_succeeded: bool,
    /// `accept(failure)` yielded by the call site (default `ladder_accepts`).
    pub accepts: bool,
    /// `aux_errors.same_key_retry(failure.verdict)` after a failed call (`:69`).
    pub same_key_retry: bool,
    /// Serializable stand-in for the response object returned by the rung.
    pub response_label: String,
    /// Stand-in for the provider error returned / re-raised by the rung.
    pub failure_error_label: String,
}

impl RateLimitFacts {
    /// Build the facts from a compact JSON fixture object.
    pub fn from_value(value: &Value) -> Self {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let f64_field = |key: &str| value.get(key).and_then(Value::as_f64);
        Self {
            provider_retry_after: f64_field("provider_retry_after"),
            botocore_response_dict: bool_field("botocore_response_dict"),
            botocore_headers_retry_after: f64_field("botocore_headers_retry_after"),
            attempt: value.get("attempt").and_then(Value::as_i64).unwrap_or(0),
            route_task: str_field("route_task"),
            route_tag: str_field("route_tag"),
            call_succeeded: bool_field("call_succeeded"),
            accepts: bool_field("accepts"),
            same_key_retry: bool_field("same_key_retry"),
            response_label: str_field("response_label"),
            failure_error_label: str_field("failure_error_label"),
        }
    }
}

/// Outcome of `rate_limit_retry_rungs` (`:66-71`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RungsOutcome {
    /// `(resp, None)` — the call rung produced a response.
    Response { response: String },
    /// `(None, failure)` — a cooldown break, a failed accepted call, or loop exhaustion.
    Failure { error: String },
    /// `_rung` re-raised the provider's own error because `accept` declined it.
    Raised { error: String },
}

/// The two `_LadderStep` kinds the real generator yields (`:65-66`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LadderStep {
    /// `_LadderStep("wait", (seconds,))`.
    Wait { seconds: f64 },
    /// `_LadderStep("call", (route.client, kwargs))`; the opaque client/kwargs
    /// are injected facts, not serialised here.
    Call,
}

/// Decision core of the one-rung wait/call ladder.
#[derive(Debug, Clone, PartialEq)]
pub struct RungsDecision {
    pub steps: Vec<LadderStep>,
    pub outcome: RungsOutcome,
    /// The last failed call's `same_key_retry` verdict (`:69`), or `false`
    /// when the ladder broke before a call or a response was returned.
    pub same_key_retry: bool,
}

/// Full composed verdict of one injected fact bundle.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RateLimitVerdict {
    pub label: String,
    pub retry_after: Option<f64>,
    pub wait: Option<f64>,
    pub steps: Vec<LadderStep>,
    pub outcome: RungsOutcome,
    pub same_key_retry: bool,
}

/// Port of `rate_limit_retry_after` (`:29-36`) over injected parse results.
/// `provider_retry_after_seconds` (`:185-195`) already drops non-positive
/// values; applying the same filter first preserves its fallback semantics.
pub fn rate_limit_retry_after(facts: &RateLimitFacts) -> Option<f64> {
    let provider = facts.provider_retry_after.filter(|value| *value > 0.0);
    let declared = provider.or(if facts.botocore_response_dict {
        facts.botocore_headers_retry_after
    } else {
        None
    });
    declared.filter(|value| *value > 0.0)
}

/// Deterministic base of `jittered_backoff` (`retry_utils.py:129-130`) with
/// this module's base/cap (`:22-23`); 1-based, clamped for huge attempts.
pub fn backoff_base(attempt: i64) -> f64 {
    let exponent = attempt.saturating_sub(1).max(0) as u32;
    if exponent >= 63 {
        return RATE_LIMIT_BACKOFF_CAP;
    }
    (RATE_LIMIT_BACKOFF_BASE * 2f64.powi(exponent as i32)).min(RATE_LIMIT_BACKOFF_CAP)
}

/// `rate_limit_wait` (`:39-46`) for an explicit attempt. A provider cooldown
/// wins up to 5 s; above it the ladder rotates/falls back instead of waiting.
/// Without a declared cooldown the schedule base is used (jitter injected away).
pub fn rate_limit_wait_for(facts: &RateLimitFacts, attempt: i64) -> Option<f64> {
    match rate_limit_retry_after(facts) {
        Some(declared) if declared <= RATE_LIMIT_RETRY_AFTER_CAP => Some(declared),
        Some(_) => None,
        None => Some(backoff_base(attempt)),
    }
}

/// Port of `rate_limit_wait(facts.error, facts.attempt)` (`:39-46`).
pub fn rate_limit_wait(facts: &RateLimitFacts) -> Option<f64> {
    rate_limit_wait_for(facts, facts.attempt)
}

/// `f"{route.task or 'call'}{route.tag}"` (`:56`). Whitespace is truthy in
/// Python, so only an empty task takes the fallback.
pub fn route_label(task: &str, tag: &str) -> String {
    if task.is_empty() {
        format!("call{tag}")
    } else {
        format!("{task}{tag}")
    }
}

/// Decision core of `rate_limit_retry_rungs` (`:49-71`). `RATE_LIMIT_RETRIES`
/// is 1, so the loop yields at most one wait and one call step. The final
/// `(response, None)` / `(None, failure)` / re-raise choice is reproduced, but
/// no step is slept, sent or logged — they are returned as data.
pub fn rate_limit_rungs_decision(facts: &RateLimitFacts) -> RungsDecision {
    let mut steps = Vec::new();
    let Some(seconds) = rate_limit_wait_for(facts, 1) else {
        // `:59-62` — a cooldown longer than the cap breaks before any step.
        return RungsDecision {
            steps,
            outcome: RungsOutcome::Failure {
                error: facts.failure_error_label.clone(),
            },
            same_key_retry: false,
        };
    };
    steps.push(LadderStep::Wait { seconds });
    steps.push(LadderStep::Call);
    if facts.call_succeeded {
        RungsDecision {
            steps,
            outcome: RungsOutcome::Response {
                response: facts.response_label.clone(),
            },
            same_key_retry: false,
        }
    } else if !facts.accepts {
        // `_rung` (auxiliary_client.py:7368-7381) re-raises the provider error
        // when the next rung declines this failure.
        RungsDecision {
            steps,
            outcome: RungsOutcome::Raised {
                error: facts.failure_error_label.clone(),
            },
            same_key_retry: false,
        }
    } else {
        // `same_key_retry` decides whether another rung would run; with one
        // configured retry both branches return the last failure (`:69-71`).
        RungsDecision {
            steps,
            outcome: RungsOutcome::Failure {
                error: facts.failure_error_label.clone(),
            },
            same_key_retry: facts.same_key_retry,
        }
    }
}

/// Compose the three real decision cores into one crate-facing verdict.
pub fn rate_limit_verdict(facts: &RateLimitFacts) -> RateLimitVerdict {
    let rungs = rate_limit_rungs_decision(facts);
    RateLimitVerdict {
        label: route_label(&facts.route_task, &facts.route_tag),
        retry_after: rate_limit_retry_after(facts),
        wait: rate_limit_wait(facts),
        steps: rungs.steps,
        outcome: rungs.outcome,
        same_key_retry: rungs.same_key_retry,
    }
}
