//! F8 credential timestamps — pure, injected-facts ports of the timestamp
//! decisions in `agent/credential_pool_timestamps.py` and its real consumers in
//! `agent/credential_pool.py`.
//!
//! # What is actually ported
//!
//! * [`parse_absolute_timestamp`] — `agent/credential_pool_timestamps.py::
//!   _parse_absolute_timestamp`, the only function in that module (epoch
//!   seconds, epoch milliseconds or ISO-8601 → epoch seconds).
//! * [`expiry_verdict`] — `agent/credential_pool.py::_exhausted_until` plus its
//!   helper `_exhausted_ttl`: when an exhausted credential becomes usable again.
//! * [`rotation_due`] — `agent/credential_pool.py::_singleton_predates_entry`:
//!   whether the auth.json singleton provably predates a pool entry's last
//!   refresh, i.e. whether the newer entry should be adopted (a rotation fact).
//!
//! The task's names `expiry_verdict` / `rotation_due` do not exist verbatim in
//! Python; they are the Rust wrappers over the three real helpers above. Every
//! verdict variant names a real Python branch — no invented outcome vocabulary.
//!
//! # Purity contract
//!
//! No clock, no environment, no filesystem I/O, no threads and no secret
//! values. Every stamp, code and flag is supplied through [`TimestampFacts`] as
//! an opaque fact. Callers must inject offset-aware ISO-8601 values: Python's
//! `datetime.fromisoformat(...).timestamp()` resolves a naive stamp against the
//! host's local zone, which is not reproducible, so naive ISO is intentionally
//! not recorded in the parity fixtures.

#![forbid(unsafe_code)]

/// An injected timestamp fact, matching the only two types the Python helper
/// accepts: `isinstance(value, (int, float))` and `isinstance(value, str)`.
#[derive(Debug, Clone, PartialEq)]
pub enum TimestampValue {
    /// Numeric epoch seconds or milliseconds.
    Number(f64),
    /// Numeric text or an offset-aware ISO-8601 string.
    Text(String),
}

/// All inputs to a credential-timestamp decision, supplied by the host as facts.
///
/// No field holds a credential value. `value` is the parse target for
/// [`parse_absolute_timestamp`]; the remaining fields feed the expiry and
/// rotation decisions and mirror the attributes read by the Python helpers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimestampFacts {
    /// The value passed to `_parse_absolute_timestamp`.
    pub value: Option<TimestampValue>,
    /// Injected result of `entry.last_status == STATUS_EXHAUSTED`.
    pub exhausted: bool,
    /// `entry.last_error_reset_at` (raw stamp; wins over the TTL branch).
    pub last_error_reset_at: Option<TimestampValue>,
    /// `entry.last_status_at`, already parsed to epoch seconds by the entry
    /// loader. `None` or `0.0` is falsy in Python and skips the TTL branch.
    pub last_status_at: Option<f64>,
    /// `entry.last_error_code` (HTTP status that caused exhaustion).
    pub error_code: Option<i64>,
    /// Whether the pool has no other credential to rotate to.
    pub sole_credential: bool,
    /// The classifier's `failure_reason` verdict, if any.
    pub failure_reason: Option<String>,
    /// Singleton (`auth.json`) `last_refresh` stamp for the rotation decision.
    pub singleton_last_refresh: Option<TimestampValue>,
    /// Pool entry `last_refresh` stamp for the rotation decision.
    pub entry_last_refresh: Option<TimestampValue>,
}

impl TimestampFacts {
    /// An all-missing, non-exhausted fact bundle.
    pub fn new() -> Self {
        Self::default()
    }
}

/// The real outcome vocabulary of the two timestamp decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampVerdict {
    /// `_exhausted_until`: `last_status != exhausted` → no expiry.
    NotExhausted,
    /// `_exhausted_until`: a parseable `last_error_reset_at` was returned.
    ResetAt,
    /// `_exhausted_until`: `last_status_at + exhausted_ttl(...)` was returned.
    TtlBased,
    /// `_exhausted_until`: exhausted but neither stamp is usable.
    Unknown,
    /// `_singleton_predates_entry`: the singleton provably predates the entry.
    RotationDue,
    /// `_singleton_predates_entry`: cannot prove it (missing/invalid/newer).
    RotationNotDue,
}

impl TimestampVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotExhausted => "not_exhausted",
            Self::ResetAt => "reset_at",
            Self::TtlBased => "ttl_based",
            Self::Unknown => "unknown",
            Self::RotationDue => "rotation_due",
            Self::RotationNotDue => "rotation_not_due",
        }
    }
}

/// Expiry outcome: the verdict, the epoch-seconds instant (Python's
/// `Optional[float]` return) and the TTL that the helper computed on the way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExpiryDecision {
    pub verdict: TimestampVerdict,
    pub until: Option<f64>,
    pub ttl_seconds: i64,
}

// Python `agent/credential_pool.py` constants.
/// `EXHAUSTED_TTL_401_SECONDS`.
pub const EXHAUSTED_TTL_401_SECONDS: i64 = 5 * 60;
/// `EXHAUSTED_TTL_429_SECONDS`.
pub const EXHAUSTED_TTL_429_SECONDS: i64 = 60 * 60;
/// `EXHAUSTED_TTL_DEFAULT_SECONDS`.
pub const EXHAUSTED_TTL_DEFAULT_SECONDS: i64 = 60 * 60;
/// `EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS`.
pub const EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS: i64 = 60;
/// `FAILURE_REASON_BILLING`.
pub const FAILURE_REASON_BILLING: &str = "billing";
/// `FAILURE_REASON_BILLING_UNVERIFIED`.
pub const FAILURE_REASON_BILLING_UNVERIFIED: &str = "billing_unverified";
/// `STATUS_EXHAUSTED`.
pub const STATUS_EXHAUSTED: &str = "exhausted";

/// Port of `agent.credential_pool_timestamps._parse_absolute_timestamp`.
///
/// The source's asymmetry is preserved: numeric values must be positive, while
/// numeric *strings* are not positivity-checked (`"0"` yields `0.0`, `"-3"`
/// yields `-3.0`). NaN survives the numeric conversion; callers that need a
/// finite stamp must reject it themselves, as Python's consumers do.
pub fn parse_absolute_timestamp(facts: &TimestampFacts) -> Option<f64> {
    parse_value(facts.value.as_ref())
}

fn parse_value(value: Option<&TimestampValue>) -> Option<f64> {
    match value? {
        TimestampValue::Number(numeric) => {
            if *numeric <= 0.0 {
                None
            } else {
                Some(epoch_or_millis(*numeric))
            }
        }
        TimestampValue::Text(text) => {
            let raw = text.trim();
            if raw.is_empty() {
                return None;
            }
            if let Ok(numeric) = raw.parse::<f64>() {
                return Some(epoch_or_millis(numeric));
            }
            parse_iso_epoch_seconds(raw)
        }
    }
}

fn epoch_or_millis(numeric: f64) -> f64 {
    if numeric > 1_000_000_000_000.0 {
        numeric / 1000.0
    } else {
        numeric
    }
}

/// Port of `agent.credential_pool._exhausted_ttl`.
pub fn exhausted_ttl(
    error_code: Option<i64>,
    sole_credential: bool,
    failure_reason: Option<&str>,
) -> i64 {
    if error_code == Some(401) {
        return EXHAUSTED_TTL_401_SECONDS;
    }
    let base = if error_code == Some(429) {
        EXHAUSTED_TTL_429_SECONDS
    } else {
        EXHAUSTED_TTL_DEFAULT_SECONDS
    };
    if failure_reason == Some(FAILURE_REASON_BILLING_UNVERIFIED) && error_code != Some(402) {
        return base.min(EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS);
    }
    let is_billing = error_code == Some(402) || failure_reason == Some(FAILURE_REASON_BILLING);
    if sole_credential && !is_billing {
        return base.min(EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS);
    }
    base
}

/// Port of `agent.credential_pool._exhausted_until`, with the verdict made
/// explicit. A parseable reset stamp wins; otherwise a truthy `last_status_at`
/// is advanced by the TTL. Neither branch reads a clock.
pub fn expiry_verdict(facts: &TimestampFacts) -> ExpiryDecision {
    let ttl_seconds = exhausted_ttl(
        facts.error_code,
        facts.sole_credential,
        facts.failure_reason.as_deref(),
    );
    if !facts.exhausted {
        return ExpiryDecision {
            verdict: TimestampVerdict::NotExhausted,
            until: None,
            ttl_seconds,
        };
    }
    if let Some(reset_at) = parse_value(facts.last_error_reset_at.as_ref()) {
        return ExpiryDecision {
            verdict: TimestampVerdict::ResetAt,
            until: Some(reset_at),
            ttl_seconds,
        };
    }
    if let Some(status_at) = facts.last_status_at {
        if status_at != 0.0 {
            return ExpiryDecision {
                verdict: TimestampVerdict::TtlBased,
                until: Some(status_at + ttl_seconds as f64),
                ttl_seconds,
            };
        }
    }
    ExpiryDecision {
        verdict: TimestampVerdict::Unknown,
        until: None,
        ttl_seconds,
    }
}

/// Port of `agent.credential_pool._singleton_predates_entry`: true only when
/// both stamps parse and the singleton's is strictly older than the entry's.
/// Missing or unparseable stamps cannot prove the ordering → false (the Python
/// "cannot prove" path keeps the historical adopt-on-difference behaviour).
pub fn rotation_due(facts: &TimestampFacts) -> bool {
    let Some(entry_ts) = parse_value(facts.entry_last_refresh.as_ref()) else {
        return false;
    };
    let Some(singleton_ts) = parse_value(facts.singleton_last_refresh.as_ref()) else {
        return false;
    };
    singleton_ts < entry_ts
}

/// The same rotation decision expressed in the module's verdict vocabulary.
pub fn rotation_verdict(facts: &TimestampFacts) -> TimestampVerdict {
    if rotation_due(facts) {
        TimestampVerdict::RotationDue
    } else {
        TimestampVerdict::RotationNotDue
    }
}

/// Parse the `datetime.fromisoformat(...).timestamp()` shapes used by credential
/// stamps: `YYYY-MM-DD[THH:MM[:SS[.ffffff]]][Z|±HH[:MM[:SS]]]`.
fn parse_iso_epoch_seconds(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut hour: u32 = 0;
    let mut minute: u32 = 0;
    let mut second: u32 = 0;
    let mut fraction = 0.0_f64;
    let mut rest = &text[10..];
    if !rest.is_empty() {
        let sep = rest.as_bytes()[0];
        if sep != b'T' && sep != b' ' {
            return None;
        }
        rest = &rest[1..];
        if rest.len() < 5 {
            return None;
        }
        hour = rest.get(0..2)?.parse().ok()?;
        if rest.as_bytes()[2] != b':' {
            return None;
        }
        minute = rest.get(3..5)?.parse().ok()?;
        rest = &rest[5..];
        if rest.starts_with(':') {
            second = rest.get(1..3)?.parse().ok()?;
            rest = &rest[3..];
        }
        if rest.starts_with('.') || rest.starts_with(',') {
            let digits: String = rest[1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.is_empty() {
                return None;
            }
            let mut scale = 0.1_f64;
            for digit in digits.bytes() {
                fraction += f64::from(digit - b'0') * scale;
                scale *= 0.1;
            }
            rest = &rest[1 + digits.len()..];
        }
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
    }
    let offset = match rest {
        "" | "Z" | "z" => 0,
        _ => parse_iso_offset(rest)?,
    };
    let wall = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3600
        + i64::from(minute) * 60
        + i64::from(second);
    Some((wall - i64::from(offset)) as f64 + fraction)
}

fn parse_iso_offset(text: &str) -> Option<i32> {
    let sign: i32 = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let body = &text[1..];
    let (hours, minutes, seconds) = match body.len() {
        2 => (body.parse::<i32>().ok()?, 0, 0),
        5 => (
            body.get(0..2)?.parse().ok()?,
            body.get(3..5)?.parse().ok()?,
            0,
        ),
        8 => (
            body.get(0..2)?.parse().ok()?,
            body.get(3..5)?.parse().ok()?,
            body.get(6..8)?.parse().ok()?,
        ),
        _ => return None,
    };
    if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

// Gregorian civil-days conversion, matching `hermes_core::cron_store`.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
