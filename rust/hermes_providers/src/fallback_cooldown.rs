//! Pure fallback-cooldown / retry-state decisions (F3).
//!
//! Ports the arithmetic and state decisions of `agent/fallback_cooldown.py`,
//! `agent/retry_utils.py`, `agent/fallback_notice.py` and the two inline guards
//! in `agent/agent_runtime_helpers.py` / `agent/chat_completion_helpers.py`.
//! Every external fact (wall clock, monotonic clock, config threshold, route
//! identity, redaction, RNG output) is injected by the caller: no clock reads,
//! no sleep, no network, no config or file I/O here.
//!
//! The impure Python steps are deliberately the injection seams:
//!   * `_provider_reset_delay` reads `time.time()`; [`ResetAtFacts::now`] is it.
//!   * `_arm_rate_limit_cooldown` reads `time.monotonic()` and `_on_primary_route`;
//!     [`CooldownFacts::now_monotonic_ms`] and [`CooldownFacts::on_primary_route`]
//!     are the injected values.
//!   * `jittered_backoff` draws from `random.Random(time_ns ^ counter)`;
//!     [`RetryPolicyFacts::jitter_seconds`] is that recorded draw.
//!   * `record_fallback_trigger` masks with the live route's credentials;
//!     [`StashedTrigger::detail`] is already-masked text.
//!
//! Fixture parity lives in `tests/fallback_cooldown_parity.rs`.

#![forbid(unsafe_code)]

use crate::classifier::FailoverReason;

/// Python `_RATE_LIMIT_FAILOVER_REASONS` (rate_limit, billing, upstream_rate_limit).
pub fn is_rate_limit_reason(reason: FailoverReason) -> bool {
    matches!(
        reason,
        FailoverReason::RateLimit | FailoverReason::Billing | FailoverReason::UpstreamRateLimit
    )
}

/// Parse a `FailoverReason` wire value (the inverse of `FailoverReason::as_str`).
pub fn failover_reason_from_str(value: &str) -> Option<FailoverReason> {
    match value {
        "auth" => Some(FailoverReason::Auth),
        "auth_permanent" => Some(FailoverReason::AuthPermanent),
        "billing" => Some(FailoverReason::Billing),
        "rate_limit" => Some(FailoverReason::RateLimit),
        "upstream_rate_limit" => Some(FailoverReason::UpstreamRateLimit),
        "model_not_found" => Some(FailoverReason::ModelNotFound),
        "server_error" => Some(FailoverReason::ServerError),
        "overloaded" => Some(FailoverReason::Overloaded),
        "format_error" => Some(FailoverReason::FormatError),
        "timeout" => Some(FailoverReason::Timeout),
        "context_overflow" => Some(FailoverReason::ContextOverflow),
        "payload_too_large" => Some(FailoverReason::PayloadTooLarge),
        "role_alternation" => Some(FailoverReason::RoleAlternation),
        "thinking_signature" => Some(FailoverReason::ThinkingSignature),
        "ssl_cert_verification" => Some(FailoverReason::SslCertVerification),
        "content_policy_blocked" => Some(FailoverReason::ContentPolicyBlocked),
        "guardrail_blocked" => Some(FailoverReason::GuardrailBlocked),
        "model_entitlement" => Some(FailoverReason::ModelEntitlement),
        "provider_policy_blocked" => Some(FailoverReason::ProviderPolicyBlocked),
        "data_policy_denied" => Some(FailoverReason::DataPolicyDenied),
        "image_too_large" => Some(FailoverReason::ImageTooLarge),
        "image_corrupt" => Some(FailoverReason::ImageCorrupt),
        "invalid_encrypted_content" => Some(FailoverReason::InvalidEncryptedContent),
        "multimodal_tool_content_unsupported" => {
            Some(FailoverReason::MultimodalToolContentUnsupported)
        }
        "reasoning_mandatory" => Some(FailoverReason::ReasoningMandatory),
        "upstream_blocked" => Some(FailoverReason::UpstreamBlocked),
        "incomplete_response" => Some(FailoverReason::IncompleteResponse),
        "long_context_tier" => Some(FailoverReason::LongContextTier),
        "oauth_long_context_beta_forbidden" => Some(FailoverReason::OAuthLongContextBetaForbidden),
        "llama_cpp_grammar_pattern" => Some(FailoverReason::LlamaCppGrammarPattern),
        "unknown" => Some(FailoverReason::Unknown),
        _ => None,
    }
}

// ── provider reset delay ───────────────────────────────────────────────────────

/// `agent/credential_pool_timestamps.py::_parse_absolute_timestamp` input shape.
#[derive(Debug, Clone, PartialEq)]
pub enum ResetAtValue {
    /// Python `isinstance(value, (int, float))`.
    Number(f64),
    /// Python `isinstance(value, str)` — numeric text or ISO-8601.
    Text(String),
}

/// Injected facts for [`provider_reset_delay`]: the value plus the wall clock
/// that Python reads from `time.time()`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResetAtFacts {
    pub reset_at: Option<ResetAtValue>,
    pub now: f64,
}

/// Port of `agent.credential_pool_timestamps._parse_absolute_timestamp`.
///
/// Note the source's asymmetry: numeric values must be positive, numeric
/// *strings* are not positivity-checked. NaN survives the numeric conversion
/// and is rejected later by the `is_finite` guard in [`provider_reset_delay`].
/// An ISO string without an offset is interpreted as UTC here (Python's
/// `.timestamp()` would use the host's local zone); callers inject aware ISO
/// values, which is the parity-recorded form.
pub fn parse_absolute_timestamp(reset_at: Option<&ResetAtValue>) -> Option<f64> {
    match reset_at? {
        ResetAtValue::Number(numeric) => {
            if *numeric <= 0.0 {
                None
            } else {
                Some(epoch_or_millis(*numeric))
            }
        }
        ResetAtValue::Text(text) => {
            let raw = text.trim();
            if raw.is_empty() {
                return None;
            }
            if raw.eq_ignore_ascii_case("nan") {
                return Some(f64::NAN);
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

/// Port of `agent.fallback_cooldown._provider_reset_delay`: seconds until the
/// provider-declared reset, or `None` when missing, invalid, non-finite or past.
pub fn provider_reset_delay(facts: &ResetAtFacts) -> Option<f64> {
    let parsed = parse_absolute_timestamp(facts.reset_at.as_ref())?;
    let delay = parsed - facts.now;
    if delay.is_finite() && delay > 0.0 {
        Some(delay)
    } else {
        None
    }
}

/// Parse the `datetime.fromisoformat(...).timestamp()` shapes used by providers:
/// `YYYY-MM-DD[THH:MM[:SS[.ffffff]]][Z|±HH[:MM[:SS]]]`.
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

// ── cooldown arming + eligibility ─────────────────────────────────────────────

/// Source chosen by `_arm_rate_limit_cooldown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownSource {
    ProviderReset,
    ExponentialFallback,
}

impl CooldownSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderReset => "provider reset",
            Self::ExponentialFallback => "exponential fallback",
        }
    }
}

/// Injected facts for [`arm_cooldown`].
#[derive(Debug, Clone, PartialEq)]
pub struct CooldownFacts {
    pub reason: FailoverReason,
    pub fallback_activated: bool,
    pub on_primary_route: bool,
    pub backoff_count: i64,
    pub reset: ResetAtFacts,
    /// Injected `time.monotonic()` in milliseconds.
    pub now_monotonic_ms: f64,
}

/// Result of [`arm_cooldown`] — `None` fields mean "not armed".
#[derive(Debug, Clone, PartialEq)]
pub struct CooldownDecision {
    pub armed: bool,
    pub backoff_seconds: Option<f64>,
    pub backoff_count_after: i64,
    pub rate_limited_until_ms: Option<f64>,
    pub source: Option<CooldownSource>,
}

/// Port of `agent.fallback_cooldown._arm_rate_limit_cooldown`.
///
/// The exponent uses the pre-increment count (as Python does); the exponential
/// cap is `min(60 * 2**count, 14400)` and the provider-reset branch uses
/// `ceil(delay)` when a valid future reset was declared.
pub fn arm_cooldown(facts: &CooldownFacts) -> CooldownDecision {
    let unchanged = CooldownDecision {
        armed: false,
        backoff_seconds: None,
        backoff_count_after: facts.backoff_count,
        rate_limited_until_ms: None,
        source: None,
    };
    if !is_rate_limit_reason(facts.reason) {
        return unchanged;
    }
    if facts.fallback_activated && !facts.on_primary_route {
        return unchanged;
    }

    let count = facts.backoff_count;
    let (seconds, source) = match provider_reset_delay(&facts.reset) {
        Some(delay) => (delay.ceil(), CooldownSource::ProviderReset),
        None => {
            let seconds = if count < 0 {
                (60.0_f64 * 2_f64.powi(count as i32)).min(14_400.0)
            } else {
                let exponent = count.clamp(0, 8) as u32;
                ((60_i64 << exponent).min(14_400)) as f64
            };
            (seconds, CooldownSource::ExponentialFallback)
        }
    };
    CooldownDecision {
        armed: true,
        backoff_seconds: Some(seconds),
        backoff_count_after: count.saturating_add(1),
        rate_limited_until_ms: Some(facts.now_monotonic_ms + seconds * 1000.0),
        source: Some(source),
    }
}

/// The two inline guards in `agent/agent_runtime_helpers.py`: a quota that
/// reopened early clears the deadline, and the primary stays on the fallback
/// while `_rate_limited_until > time.monotonic()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EligibilityFacts {
    pub rate_limited_until_ms: f64,
    pub now_ms: f64,
    pub quota_reopened_early: bool,
}

fn effective_until(facts: &EligibilityFacts) -> f64 {
    if facts.quota_reopened_early {
        0.0
    } else {
        facts.rate_limited_until_ms
    }
}

/// True when the primary may be restored (no active rate-limit cooldown).
pub fn cooldown_allows(facts: &EligibilityFacts) -> bool {
    effective_until(facts).partial_cmp(&facts.now_ms) != Some(std::cmp::Ordering::Greater)
}

/// The `max(0, ceil(until - now))` line in `agent/chat_completion_helpers.py`.
pub fn cooldown_remaining_seconds(facts: &EligibilityFacts) -> i64 {
    let delta = (effective_until(facts) - facts.now_ms) / 1000.0;
    if delta <= 0.0 { 0 } else { delta.ceil() as i64 }
}

// ── entitlement rejection markers ────────────────────────────────────────────

/// `agent.error_classifier.CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER`.
pub const CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER: &str =
    "model is not supported when using codex with a chatgpt account";

/// A `(provider, model)` pair the account rejected for the session, as stored
/// in `_entitlement_rejected_models` by `_mark_entitlement_rejected_model`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RejectionMarker {
    pub provider: String,
    pub model: String,
}

/// Injected facts for [`mark_entitlement_rejected`]. Pool availability and the
/// existing marker set are read from live objects in Python.
#[derive(Debug, Clone, PartialEq)]
pub struct RejectionFacts<'a> {
    pub status_code: Option<i64>,
    pub message: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub pool_has_available: bool,
    pub rejected: &'a [RejectionMarker],
}

/// Port of `agent.fallback_cooldown._mark_entitlement_rejected_model`: the
/// canonical marker when this 400 marks the session, else `None`.
pub fn mark_entitlement_rejected(facts: &RejectionFacts<'_>) -> Option<RejectionMarker> {
    if facts.status_code != Some(400) {
        return None;
    }
    if !facts
        .message
        .to_lowercase()
        .contains(CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER)
    {
        return None;
    }
    let provider = facts.provider.trim().to_lowercase();
    let model = facts.model.trim();
    if provider.is_empty() || model.is_empty() || facts.pool_has_available {
        return None;
    }
    Some(RejectionMarker {
        provider,
        model: model.to_string(),
    })
}

/// Port of `agent.fallback_cooldown._is_entitlement_rejected`;
/// `normalized_model` is the injected `normalize_model_for_provider` result.
pub fn is_entitlement_rejected(
    provider: &str,
    model: &str,
    normalized_model: &str,
    rejected: &[RejectionMarker],
) -> bool {
    rejected.iter().any(|marker| {
        marker.provider == provider && (marker.model == model || marker.model == normalized_model)
    })
}

// ── retry / backoff decisions ─────────────────────────────────────────────────

/// `_ZAI_CODING_OVERLOAD_LONG_BACKOFF` in `agent/retry_utils.py`.
pub const ZAI_CODING_OVERLOAD_LONG_BACKOFF: [f64; 4] = [30.0, 60.0, 90.0, 120.0];
/// `_ZAI_CODING_OVERLOAD_SHORT_ATTEMPTS` in `agent/retry_utils.py`.
pub const ZAI_CODING_OVERLOAD_SHORT_ATTEMPTS: i64 = 3;

/// Injected view of the exception `retry_utils._error_text` / the Z.AI overload
/// predicate read. `message` is the flattened, lowercase error text.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryErrorFacts {
    pub status_code: Option<i64>,
    pub message: String,
    pub base_url: String,
    pub model: String,
}

/// Injected policy: the caller's `default_wait`, the short-attempt count and
/// the recorded `jittered_backoff` RNG draw (seconds).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicyFacts {
    pub default_wait: f64,
    pub short_attempts: i64,
    pub jitter_seconds: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryLabel {
    ZaiCodingOverloadShort,
    ZaiCodingOverloadLong,
}

impl RetryLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ZaiCodingOverloadShort => "zai_coding_overload_short",
            Self::ZaiCodingOverloadLong => "zai_coding_overload_long",
        }
    }
}

/// Outcome of [`retry_decision`] (the Python `(wait_seconds, reason_label)` pair).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RetryDecision {
    Wait {
        delay_ms: f64,
        label: Option<RetryLabel>,
    },
}

impl RetryDecision {
    pub fn delay_ms(self) -> f64 {
        match self {
            Self::Wait { delay_ms, .. } => delay_ms,
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Wait { label, .. } => label.map(RetryLabel::as_str),
        }
    }
}

/// Port of `agent.retry_utils.is_zai_coding_overload_error`.
pub fn is_zai_coding_overload_error(facts: &RetryErrorFacts) -> bool {
    if facts.status_code != Some(429) {
        return false;
    }
    let url = facts.base_url.to_lowercase();
    let model = facts.model.to_lowercase();
    let text = facts.message.to_lowercase();
    url.contains("api.z.ai/api/coding/paas/v4")
        && model.contains("glm-5.2")
        && (text.contains("1305") || text.contains("temporarily overloaded"))
}

/// Port of `agent.retry_utils.adaptive_rate_limit_backoff` with the RNG output
/// injected; the deterministic `jittered_backoff(1, base, base, 0.2)` core is
/// `base + jitter_seconds`.
pub fn adaptive_delay(
    attempt: i64,
    error: &RetryErrorFacts,
    policy: &RetryPolicyFacts,
) -> RetryDecision {
    if !is_zai_coding_overload_error(error) {
        return RetryDecision::Wait {
            delay_ms: policy.default_wait * 1000.0,
            label: None,
        };
    }
    if attempt <= policy.short_attempts {
        return RetryDecision::Wait {
            delay_ms: policy.default_wait * 1000.0,
            label: Some(RetryLabel::ZaiCodingOverloadShort),
        };
    }
    let last = ZAI_CODING_OVERLOAD_LONG_BACKOFF.len() as i64 - 1;
    let index = (attempt - policy.short_attempts - 1).clamp(0, last) as usize;
    RetryDecision::Wait {
        delay_ms: (ZAI_CODING_OVERLOAD_LONG_BACKOFF[index] + policy.jitter_seconds) * 1000.0,
        label: Some(RetryLabel::ZaiCodingOverloadLong),
    }
}

/// Alias kept for the F3 contract name.
pub fn retry_decision(
    attempt: i64,
    error: &RetryErrorFacts,
    policy: &RetryPolicyFacts,
) -> RetryDecision {
    adaptive_delay(attempt, error, policy)
}

/// Port of `agent.retry_utils.zai_coding_overload_retry_ceiling`.
pub fn zai_coding_overload_retry_ceiling(short_attempts: i64) -> i64 {
    short_attempts + ZAI_CODING_OVERLOAD_LONG_BACKOFF.len() as i64 + 1
}

/// The turn loop gives up before computing a backoff at `retry_count >= ceiling`.
pub fn retry_allowed(retry_count: i64, ceiling: i64) -> bool {
    retry_count < ceiling
}

// ── fallback notice ───────────────────────────────────────────────────────────

/// One-shot `(reason, redacted_detail)` stash recorded by
/// `agent.fallback_notice.record_fallback_trigger`.
#[derive(Debug, Clone, PartialEq)]
pub struct StashedTrigger<'a> {
    pub reason: FailoverReason,
    pub detail: &'a str,
}

/// The machine-readable cooldown facts appended to the notice by
/// `agent/chat_completion_helpers.py`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoticeCooldown {
    pub until_ms: f64,
    pub now_ms: f64,
}

/// Injected facts for [`fallback_notice`].
#[derive(Debug, Clone, PartialEq)]
pub struct NoticeFacts<'a> {
    pub reason: Option<FailoverReason>,
    pub old_model: &'a str,
    pub old_provider: &'a str,
    pub new_model: &'a str,
    pub new_provider: &'a str,
    pub stashed: Option<StashedTrigger<'a>>,
    pub cooldown: Option<NoticeCooldown>,
    pub display_kind: Option<&'a str>,
}

/// `_FALLBACK_REASON_LABELS` in `agent/fallback_notice.py`, with the source's
/// `str(reason.value).replace("_", " ")` fallback for unlisted reasons.
pub fn fallback_reason_text(reason: Option<FailoverReason>) -> String {
    let Some(reason) = reason else {
        return "provider failure".to_string();
    };
    let label = match reason {
        FailoverReason::Auth => "authentication failed",
        FailoverReason::AuthPermanent => "authentication permanently failed",
        FailoverReason::Billing => "billing or quota exhausted",
        FailoverReason::RateLimit => "rate limit",
        FailoverReason::UpstreamRateLimit => "upstream model rate limit",
        FailoverReason::Overloaded => "provider overloaded",
        FailoverReason::ServerError => "provider server error",
        FailoverReason::Timeout => "request timeout",
        FailoverReason::SslCertVerification => "TLS certificate verification failed",
        FailoverReason::ContextOverflow => "context window exceeded",
        FailoverReason::PayloadTooLarge => "request payload too large",
        FailoverReason::ImageTooLarge => "image payload too large",
        FailoverReason::ModelNotFound => "model not found",
        FailoverReason::ProviderPolicyBlocked => "provider policy blocked the request",
        FailoverReason::ContentPolicyBlocked => "content policy blocked the request",
        FailoverReason::FormatError => "request format rejected",
        FailoverReason::RoleAlternation => "adjacent same-role messages rejected",
        FailoverReason::InvalidEncryptedContent => "encrypted reasoning state rejected",
        FailoverReason::MultimodalToolContentUnsupported => "multimodal tool content unsupported",
        FailoverReason::ThinkingSignature => "thinking signature rejected",
        FailoverReason::LongContextTier => "long-context tier unavailable",
        FailoverReason::OAuthLongContextBetaForbidden => "OAuth long-context beta unavailable",
        FailoverReason::LlamaCppGrammarPattern => "grammar pattern rejected",
        FailoverReason::Unknown => "provider failure",
        _ => "",
    };
    if label.is_empty() {
        reason.as_str().replace('_', " ")
    } else {
        label.to_string()
    }
}

fn truncate_detail(detail: &str) -> String {
    let chars: Vec<char> = detail.chars().collect();
    if chars.len() <= 200 {
        return detail.to_string();
    }
    let head: String = chars[..199].iter().collect();
    format!("{}…", head.trim_end())
}

/// `agent.fallback_notice.fallback_trigger_text`: the label alone unless the
/// stash matches this reason and carries non-empty detail; detail is collapsed
/// with `" ".join(...split())` and capped at `_FALLBACK_DETAIL_MAX_CHARS`.
/// Returns `(text, detail_used)`.
pub fn fallback_trigger_text(
    reason: Option<FailoverReason>,
    stashed: Option<StashedTrigger<'_>>,
) -> (String, bool) {
    let label = fallback_reason_text(reason);
    let matched = matches!((reason, stashed.as_ref()), (Some(r), Some(s)) if s.reason == r);
    if !matched {
        return (label, false);
    }
    let detail = stashed
        .map(|entry| {
            entry
                .detail
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    if detail.is_empty() {
        return (label, false);
    }
    (format!("{label}: {}", truncate_detail(&detail)), true)
}

/// `gateway.response_filters.is_machinery_display_kind` over
/// `gateway.response_filters.MACHINERY_DISPLAY_KINDS`.
pub fn is_machinery_display_kind(kind: Option<&str>) -> bool {
    matches!(
        kind,
        Some("internal_notification" | "process_complete" | "async_delegation_complete")
    )
}

/// The switch notice and its display flags.
#[derive(Debug, Clone, PartialEq)]
pub struct FallbackNotice {
    pub text: String,
    pub hidden: bool,
    pub announce: bool,
    pub held_notice: Option<String>,
    pub detail_used: bool,
}

/// Composes the `⚠️ Model fallback: …` sentence from
/// `agent/chat_completion_helpers.py:2021-2026` with the pure notice helpers.
pub fn fallback_notice(facts: &NoticeFacts<'_>) -> FallbackNotice {
    let (trigger, detail_used) = fallback_trigger_text(facts.reason, facts.stashed.clone());
    let mut text = format!(
        "⚠️ Model fallback: {} via {} could not respond ({}); using {} via {}.",
        facts.old_model, facts.old_provider, trigger, facts.new_model, facts.new_provider
    );
    if let Some(cooldown) = facts.cooldown {
        let remaining = cooldown_remaining_seconds(&EligibilityFacts {
            rate_limited_until_ms: cooldown.until_ms,
            now_ms: cooldown.now_ms,
            quota_reopened_early: false,
        });
        text.push_str(&format!(
            " Primary retry eligible in ~{remaining} s; recovery is not guaranteed."
        ));
    }
    let hidden = is_machinery_display_kind(facts.display_kind);
    FallbackNotice {
        held_notice: if hidden { Some(text.clone()) } else { None },
        text,
        hidden,
        announce: !hidden,
        detail_used,
    }
}

/// Pure state transition shared by `announce_fallback_switch` and
/// `surface_hidden_fallback`.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceDecision {
    pub announce: bool,
    pub message: Option<String>,
    pub held_notice: Option<String>,
}

/// `agent.fallback_notice.announce_fallback_switch`: a background wake turn
/// holds the notice instead of posting it.
pub fn announce_fallback_switch(notice: &str, hidden: bool) -> SurfaceDecision {
    if hidden {
        SurfaceDecision {
            announce: false,
            message: None,
            held_notice: Some(notice.to_string()),
        }
    } else {
        SurfaceDecision {
            announce: true,
            message: Some(notice.to_string()),
            held_notice: None,
        }
    }
}

/// `agent.fallback_notice.surface_hidden_fallback`: a held switch is announced
/// on the next human turn only if the fallback is still serving.
pub fn surface_hidden_fallback(
    held_notice: Option<&str>,
    hidden: bool,
    fallback_active: bool,
) -> SurfaceDecision {
    let Some(held) = held_notice else {
        return SurfaceDecision {
            announce: false,
            message: None,
            held_notice: None,
        };
    };
    if held.is_empty() || hidden {
        return SurfaceDecision {
            announce: false,
            message: None,
            held_notice: Some(held.to_string()),
        };
    }
    if fallback_active {
        return SurfaceDecision {
            announce: true,
            message: Some(held.to_string()),
            held_notice: None,
        };
    }
    SurfaceDecision {
        announce: false,
        message: None,
        held_notice: None,
    }
}
