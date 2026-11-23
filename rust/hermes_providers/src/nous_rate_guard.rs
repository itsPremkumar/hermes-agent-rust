//! Nous Portal rate-limit guard: pure classification over injected facts (F3).
//!
//! Ports the clock/free half of `agent/nous_rate_guard.py` together with the
//! header primitives it borrows from `agent/rate_limit_tracker.py` and the
//! numeric form of `agent/retry_utils.py::parse_retry_after_seconds`. Nothing
//! here reads a clock, env, filesystem, network or credentials.
//!
//! The impure Python steps stay at the injection seams:
//!   * `nous_rate_limit_remaining`, `record_nous_rate_limit` and `_state_path`
//!     read/write the shared state file and `time.time()`; callers inject the
//!     parsed header/state/context values instead.
//!   * `RateLimitBucket.remaining_seconds_now` reads `time.time()`;
//!     [`ObjectBucketFacts::remaining_seconds_now`] is that already-computed value.
//!   * `parse_retry_after_seconds` has an HTTP-date branch that calls
//!     `datetime.now(UTC)`; [`parse_retry_after_seconds`] ports the numeric
//!     grammar only. HTTP-date waits must be reduced to seconds by the caller.
//!
//! Fixture parity lives in `tests/nous_rate_guard_parity.rs`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

/// `agent/nous_rate_guard.py::_MIN_RESET_FOR_BREAKER_SECONDS`.
pub const MIN_RESET_FOR_BREAKER_SECONDS: f64 = 60.0;
/// `agent/nous_rate_guard.py::WELCOME_LONG_WAIT_SECONDS`.
pub const WELCOME_LONG_WAIT_SECONDS: f64 = 20.0;
/// `agent/rate_limit_tracker.py::_BUCKET_TAGS`, in attribute order.
pub const BUCKET_TAGS: [&str; 4] = ["requests", "requests-1h", "tokens", "tokens-1h"];

// ── header primitives borrowed from rate_limit_tracker / retry_utils ──────────

/// `agent.rate_limit_tracker.lower_headers`: lowercase every header name.
pub fn lower_headers(headers: &[(String, String)]) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(key, value)| (key.to_lowercase(), value.clone()))
        .collect()
}

/// `agent.rate_limit_tracker.has_rate_limit_headers`.
pub fn has_rate_limit_headers(lowered: &BTreeMap<String, String>) -> bool {
    lowered.keys().any(|key| key.starts_with("x-ratelimit-"))
}

/// `agent.rate_limit_tracker._safe_float` with `None` as its fallback.
pub fn safe_float_or_none(value: Option<&str>) -> Option<f64> {
    value.and_then(|text| text.trim().parse::<f64>().ok())
}

/// `agent.rate_limit_tracker._safe_float` with an explicit default.
pub fn safe_float(value: Option<&str>, default: f64) -> f64 {
    safe_float_or_none(value).unwrap_or(default)
}

/// `agent.rate_limit_tracker._safe_int` (`int(float(value))`), with the source's
/// `None` default used by the bucket parser.
pub fn safe_int(value: Option<&str>, default: Option<i64>) -> Option<i64> {
    match safe_float_or_none(value) {
        Some(number) => Some(number as i64),
        None => default,
    }
}

/// Numeric half of `agent.retry_utils.parse_retry_after_seconds`: clamped at
/// zero, `None` when absent/empty/unparseable. The HTTP-date form is an
/// injection seam because Python reads `datetime.now(UTC)` there.
pub fn parse_retry_after_seconds(value: Option<&str>) -> Option<f64> {
    let text = value?.trim();
    if text.is_empty() {
        return None;
    }
    match text.parse::<f64>() {
        Ok(seconds) => Some(0.0_f64.max(seconds)),
        Err(_) => None,
    }
}

/// `agent.nous_rate_guard._parse_reset_seconds`: hourly, then per-minute, then
/// retry-after. Python's `retry_after if retry_after else None` makes a parsed
/// zero indistinguishable from absence.
pub fn parse_reset_seconds(headers: &[(String, String)]) -> Option<f64> {
    let lowered = lower_headers(headers);
    for key in [
        "x-ratelimit-reset-requests-1h",
        "x-ratelimit-reset-requests",
    ] {
        let seconds = safe_float(lowered.get(key).map(String::as_str), 0.0);
        if seconds > 0.0 {
            return Some(seconds);
        }
    }
    let retry_after = parse_retry_after_seconds(lowered.get("retry-after").map(String::as_str));
    match retry_after {
        Some(seconds) if seconds != 0.0 => Some(seconds),
        _ => None,
    }
}

// ── bucket classification over header facts ──────────────────────────────────

/// One parsed `x-ratelimit-*` bucket: `(remaining, reset_seconds)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BucketFacts {
    pub remaining: Option<i64>,
    pub reset: Option<f64>,
}

fn parse_buckets_from_lowered(lowered: &BTreeMap<String, String>) -> BTreeMap<String, BucketFacts> {
    if !has_rate_limit_headers(lowered) {
        return BTreeMap::new();
    }
    let mut result = BTreeMap::new();
    for tag in BUCKET_TAGS {
        let remaining = safe_int(
            lowered
                .get(&format!("x-ratelimit-remaining-{tag}"))
                .map(String::as_str),
            None,
        );
        let reset = safe_float_or_none(
            lowered
                .get(&format!("x-ratelimit-reset-{tag}"))
                .map(String::as_str),
        );
        if remaining.is_some() || reset.is_some() {
            result.insert(tag.to_string(), BucketFacts { remaining, reset });
        }
    }
    result
}

/// `agent.nous_rate_guard._parse_buckets_from_headers`.
pub fn parse_buckets_from_headers(headers: &[(String, String)]) -> BTreeMap<String, BucketFacts> {
    parse_buckets_from_lowered(&lower_headers(headers))
}

/// `agent.nous_rate_guard._is_exhausted`: zero remaining only counts when the
/// declared reset is long enough to be a real quota exhaustion.
pub fn is_exhausted(remaining: Option<i64>, reset: Option<f64>) -> bool {
    let empty = match remaining {
        Some(value) => value <= 0,
        None => false,
    };
    let long_reset = match reset {
        Some(value) => value >= MIN_RESET_FOR_BREAKER_SECONDS,
        None => false,
    };
    empty && long_reset
}

/// `agent.nous_rate_guard._has_exhausted_bucket`.
pub fn has_exhausted_bucket(buckets: &BTreeMap<String, BucketFacts>) -> bool {
    buckets
        .values()
        .any(|bucket| is_exhausted(bucket.remaining, bucket.reset))
}

// ── bucket classification over last-known-state facts ────────────────────────

/// Duck-typed view of a `RateLimitBucket` on a `RateLimitState`-like object.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObjectBucketFacts {
    pub limit: i64,
    pub remaining: i64,
    pub reset_seconds: f64,
    /// Injected `remaining_seconds_now` property (a clock read in Python).
    pub remaining_seconds_now: Option<f64>,
}

/// Duck-typed view of the four `_BUCKET_TAGS` attributes on a `RateLimitState`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RateLimitStateFacts {
    pub requests_min: Option<ObjectBucketFacts>,
    pub requests_hour: Option<ObjectBucketFacts>,
    pub tokens_min: Option<ObjectBucketFacts>,
    pub tokens_hour: Option<ObjectBucketFacts>,
}

/// `agent.nous_rate_guard._has_exhausted_bucket_in_object`. A bucket is skipped
/// when absent or when its `limit` is non-positive (Python's `or 0` guard).
pub fn has_exhausted_bucket_in_object(state: &RateLimitStateFacts) -> bool {
    let ordered = [
        &state.requests_min,
        &state.requests_hour,
        &state.tokens_min,
        &state.tokens_hour,
    ];
    for bucket in ordered.into_iter().flatten() {
        if bucket.limit <= 0 {
            continue;
        }
        let reset = bucket.remaining_seconds_now.unwrap_or(bucket.reset_seconds);
        if is_exhausted(Some(bucket.remaining), Some(reset)) {
            return true;
        }
    }
    false
}

/// `agent.nous_rate_guard.is_genuine_nous_rate_limit` over injected headers and
/// an injected last-known-good state.
pub fn is_genuine_nous_rate_limit(
    headers: &[(String, String)],
    last_known_state: Option<&RateLimitStateFacts>,
) -> bool {
    if has_exhausted_bucket(&parse_buckets_from_headers(headers)) {
        return true;
    }
    match last_known_state {
        Some(state) => has_exhausted_bucket_in_object(state),
        None => false,
    }
}

// ── welcome-tier verdicts ─────────────────────────────────────────────────────

/// `parse_welcome_refusal`-shaped facts: the `welcome_refusal` sub-dict of an
/// injected `error_context`. `retry_after` is the already-`_safe_float`-normalised
/// value (a non-numeric Python value maps to `0.0`).
#[derive(Debug, Clone, PartialEq)]
pub struct WelcomeRefusalFacts {
    pub reason: Option<String>,
    pub retry_after: f64,
}

/// `agent.nous_rate_guard.is_long_welcome_rate_limit` over injected refusal facts.
pub fn is_long_welcome_rate_limit(refusal: Option<&WelcomeRefusalFacts>) -> bool {
    match refusal {
        Some(facts) => {
            facts.reason.as_deref() == Some("rate_limited")
                && facts.retry_after >= WELCOME_LONG_WAIT_SECONDS
        }
        None => false,
    }
}

/// The `reason` of `agent.nous_rate_guard.welcome_refusal_from_headers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeReason {
    RateLimited,
    AtCapacity,
}

impl WelcomeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RateLimited => "rate_limited",
            Self::AtCapacity => "at_capacity",
        }
    }
}

/// Return of `welcome_refusal_from_headers`. The Python dict also carries
/// `alternates: []` and `upgrade_url: ""`, which are constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WelcomeRefusalVerdict {
    pub reason: WelcomeReason,
    pub retry_after: i64,
}

fn welcome_refusal_from_lowered(
    lowered: &BTreeMap<String, String>,
    buckets: &BTreeMap<String, BucketFacts>,
    body_wait: Option<f64>,
) -> WelcomeRefusalVerdict {
    // Only an empty bucket's reset is a wait; a healthy bucket's reset is its
    // window end.
    let exhausted_wait = buckets
        .values()
        .filter(|bucket| match bucket.remaining {
            Some(remaining) => remaining <= 0 && bucket.reset.unwrap_or(0.0) > 0.0,
            None => false,
        })
        .filter_map(|bucket| bucket.reset)
        .fold(None::<f64>, |best, reset| {
            Some(match best {
                Some(best) => best.max(reset),
                None => reset,
            })
        });
    let header_wait = parse_retry_after_seconds(lowered.get("retry-after").map(String::as_str));
    // Python's `x or y or z or 0.0`: zero is falsy at every step.
    let wait = match exhausted_wait {
        Some(value) if value != 0.0 => value,
        _ => match header_wait {
            Some(value) if value != 0.0 => value,
            _ => match body_wait {
                Some(value) if value != 0.0 => value,
                _ => 0.0,
            },
        },
    };
    let empty = buckets.values().any(|bucket| match bucket.remaining {
        Some(remaining) => remaining <= 0,
        None => false,
    });
    let reason = if wait >= WELCOME_LONG_WAIT_SECONDS || empty {
        WelcomeReason::RateLimited
    } else {
        WelcomeReason::AtCapacity
    };
    WelcomeRefusalVerdict {
        reason,
        retry_after: if wait <= 0.0 { 0 } else { wait as i64 },
    }
}

/// `agent.nous_rate_guard.welcome_refusal_from_headers`.
pub fn welcome_refusal_from_headers(
    headers: &[(String, String)],
    body_wait: Option<f64>,
) -> WelcomeRefusalVerdict {
    let lowered = lower_headers(headers);
    let buckets = parse_buckets_from_lowered(&lowered);
    welcome_refusal_from_lowered(&lowered, &buckets, body_wait)
}

// ── composed verdict ──────────────────────────────────────────────────────────

/// Every fact the composed guard needs; all of it comes from the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct NousGuardFacts<'a> {
    pub headers: &'a [(String, String)],
    /// Body-named wait used when no header yields one.
    pub body_wait: Option<f64>,
    /// Injected last-known-good `RateLimitState` view.
    pub last_known_state: Option<&'a RateLimitStateFacts>,
    /// Injected `error_context["welcome_refusal"]` view.
    pub welcome_refusal: Option<&'a WelcomeRefusalFacts>,
}

/// The combined rate-limit classification.
#[derive(Debug, Clone, PartialEq)]
pub struct NousGuardVerdict {
    pub genuine_rate_limit: bool,
    pub exhausted_from_headers: bool,
    pub exhausted_from_state: bool,
    pub welcome_long_wait: bool,
    pub welcome_refusal: WelcomeRefusalVerdict,
}

/// Composes the real helpers into the per-429 decision.
pub fn evaluate(facts: &NousGuardFacts<'_>) -> NousGuardVerdict {
    let lowered = lower_headers(facts.headers);
    let buckets = parse_buckets_from_lowered(&lowered);
    let exhausted_from_headers = has_exhausted_bucket(&buckets);
    let exhausted_from_state = match facts.last_known_state {
        Some(state) => has_exhausted_bucket_in_object(state),
        None => false,
    };
    NousGuardVerdict {
        genuine_rate_limit: exhausted_from_headers || exhausted_from_state,
        exhausted_from_headers,
        exhausted_from_state,
        welcome_long_wait: is_long_welcome_rate_limit(facts.welcome_refusal),
        welcome_refusal: welcome_refusal_from_lowered(&lowered, &buckets, facts.body_wait),
    }
}

/// `agent.nous_rate_guard.format_remaining` (an alias of
/// `agent.rate_limit_tracker._fmt_seconds`).
pub fn format_remaining(seconds: f64) -> String {
    let total = if seconds <= 0.0 {
        0_i64
    } else {
        seconds as i64
    };
    if total < 60 {
        return format!("{total}s");
    }
    if total < 3600 {
        let minutes = total / 60;
        let rest = total % 60;
        return if rest == 0 {
            format!("{minutes}m")
        } else {
            format!("{minutes}m {rest}s")
        };
    }
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    if minutes == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {minutes}m")
    }
}
