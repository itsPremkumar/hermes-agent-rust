//! Pure post-exhaustion auto-recovery ladder decisions (F4-Loop / Loop-B).
//!
//! Port of the CPU-bound decision core of `agent/turn_recovery_autorecover.py`: the bounded
//! wait-and-retry ladder that runs from `settle_unrecovered_error` once retries and the
//! fallback chain are spent. Every fact is injected — no filesystem, environment, clock,
//! sleep, config, network, lock, agent or LLM read. Source citations are in each doc comment.
//!
//! # What is ported (with source citations)
//!
//! * [`auto_recovery_cycles`] — `auto_recovery_cycles` (`turn_recovery_autorecover.py:39-41`).
//! * [`is_transient_reason`] — membership in `TRANSIENT_REASONS`
//!   (`agent/error_classifier.py:73`, used at `turn_recovery_autorecover.py:58`).
//! * [`ladder_base_delay`] — the deterministic base of `jittered_backoff`
//!   (`agent/retry_utils.py:121-134`, called at `turn_recovery_autorecover.py:51`).
//! * [`ladder_wait_seconds`] — `ladder_wait_seconds` (`:44-51`): a provider `Retry-After` wins
//!   up to 120 s, else the jittered 15/30/60/60/60 s schedule (only its jitter-free base is
//!   pure; the time/counter-seeded uniform term is intentionally not reproduced here).
//! * [`ladder_eligible`] / [`ladder_exhausted`] — `ladder_eligible` (`:54-61`) and the
//!   `used >= total` give-up check of `auto_recover_after_exhaustion` (`:83-88`).
//! * [`ladder_notice`] — `ladder_notice` (`:64-67`) with `_STOP_HINTS` (`:29-36`).
//! * [`auto_recover_decision`] — the pure decision core of `auto_recover_after_exhaustion`
//!   (`:70-112`): eligibility, exhaustion, cycle, wait, notice and the final action verdict.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * No diagnostic emit, wait line, logger, spinner or `interruptible_backoff_sleep`. The
//!   interrupt/redirect outcomes of the sleep and the redirect flag are injected facts.
//! * `provider_retry_after_seconds` (`agent/retry_utils.py:185-195`) parses SDK headers and
//!   error bodies; the caller injects its already-parsed, positive-filtered result.
//! * The uniform jitter of `jittered_backoff` is clock/counter seeded and therefore not a
//!   pure decision; only its deterministic base delay is reproduced.

use serde_json::Value;

/// Jitter-free ladder schedule (`turn_recovery_autorecover.py:23-26`).
pub const LADDER_BASE_DELAY_S: f64 = 15.0;
pub const LADDER_CAP_S: f64 = 60.0;
pub const RETRY_AFTER_CAP_S: f64 = 120.0;

/// The real ladder outcomes of `auto_recover_after_exhaustion` (`:70-112`): `None` when the
/// ladder does not apply or is spent, the three `{"action": ...}` dicts for the wait result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryVerdict {
    NotApplicable,
    Continue,
    Break,
    Return,
}

impl RecoveryVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::Continue => "continue",
            Self::Break => "break",
            Self::Return => "return",
        }
    }
}

/// Which branch of [`ladder_wait_seconds`] supplied the wait (`turn_recovery_autorecover.py:48-51`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitSource {
    Schedule,
    RetryAfter,
}

impl WaitSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::RetryAfter => "retry_after",
        }
    }
}

/// `(seconds, source)` view of one ladder wait.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LadderWait {
    pub seconds: f64,
    pub source: WaitSource,
}

/// Injected facts about one post-exhaustion recovery decision. Each field is one read the real
/// helpers make on the agent / classified error / retry state / provider error / wait result.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveryFacts {
    /// Raw `agent._auto_recovery_cycles` (0 disables the ladder).
    pub configured_cycles: i64,
    /// `_retry.auto_recovery_cycles_used`.
    pub cycles_used: i64,
    /// `classified.reason.value`.
    pub classified_reason: String,
    /// `agent._has_content_after_think_block(agent._current_streamed_assistant_text)`.
    pub streamed_has_content: bool,
    /// Output of `provider_retry_after_seconds(api_error)` (already parsed and positive).
    pub retry_after: Option<f64>,
    /// `agent.platform`.
    pub platform: String,
    /// `interruptible_backoff_sleep(...)` returned a non-`None` result.
    pub interrupted: bool,
    /// `_retry.restart_with_redirected_messages`.
    pub redirect_pending: bool,
}

impl RecoveryFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let int_field = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        Some(Self {
            configured_cycles: int_field("configured_cycles"),
            cycles_used: int_field("cycles_used"),
            classified_reason: value
                .get("classified_reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            streamed_has_content: bool_field("streamed_has_content"),
            retry_after: value.get("retry_after").and_then(Value::as_f64),
            platform: value
                .get("platform")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            interrupted: bool_field("interrupted"),
            redirect_pending: bool_field("redirect_pending"),
        })
    }
}

/// `auto_recovery_cycles` (`turn_recovery_autorecover.py:39-41`): `max(int(config or 0), 0)`.
/// The `or 0` / `int` coercion happens at the injection site; the decision is the lower clamp.
pub fn auto_recovery_cycles(configured: i64) -> i64 {
    configured.max(0)
}

/// Membership in `TRANSIENT_REASONS` (`agent/error_classifier.py:73`): only transport timeouts,
/// overloads and server errors may engage the ladder; auth / format / policy / billing /
/// entitlement / overflow verdicts are deterministic for the request and never enter.
pub fn is_transient_reason(reason: &str) -> bool {
    matches!(reason, "timeout" | "overloaded" | "server_error")
}

/// The deterministic base of `jittered_backoff` (`agent/retry_utils.py:129-130`) with the
/// ladder's `base_delay=15.0`, `max_delay=60.0`: `min(15 * 2^(cycle-1), 60)`, 1-based and
/// clamped for huge cycles. The uniform jitter term is injected away (it is clock-seeded).
pub fn ladder_base_delay(cycle: i64) -> f64 {
    let exponent = cycle.saturating_sub(1).max(0) as u32;
    if exponent >= 63 {
        return LADDER_CAP_S;
    }
    (LADDER_BASE_DELAY_S * 2f64.powi(exponent as i32)).min(LADDER_CAP_S)
}

/// `ladder_wait_seconds` (`turn_recovery_autorecover.py:44-51`): a provider `Retry-After` wins
/// (capped at 120 s, honoured past the 60 s schedule cap), else the jitter-free schedule base.
pub fn ladder_wait_seconds(cycle: i64, retry_after: Option<f64>) -> LadderWait {
    match retry_after.filter(|value| *value > 0.0) {
        Some(value) => LadderWait {
            seconds: value.min(RETRY_AFTER_CAP_S),
            source: WaitSource::RetryAfter,
        },
        None => LadderWait {
            seconds: ladder_base_delay(cycle),
            source: WaitSource::Schedule,
        },
    }
}

/// `ladder_eligible` (`turn_recovery_autorecover.py:54-61`): cycles configured, a transient
/// verdict, and no answer text streamed to the user yet.
pub fn ladder_eligible(facts: &RecoveryFacts) -> bool {
    auto_recovery_cycles(facts.configured_cycles) > 0
        && is_transient_reason(&facts.classified_reason)
        && !facts.streamed_has_content
}

/// The give-up check of `auto_recover_after_exhaustion` (`:83-88`): `used >= total`.
pub fn ladder_exhausted(facts: &RecoveryFacts) -> bool {
    facts.cycles_used >= auto_recovery_cycles(facts.configured_cycles)
}

/// `_STOP_HINTS` + `_DEFAULT_STOP_HINT` (`turn_recovery_autorecover.py:29-36`), keyed by the
/// lowercased platform as `ladder_notice` builds its key at `:65`.
fn stop_hint(platform: &str) -> &'static str {
    match platform.to_lowercase().as_str() {
        "cli" | "tui" | "desktop" => "press Esc to stop",
        "api_server" => "cancel the request to stop",
        "cron" => "",
        _ => "send /stop to cancel",
    }
}

/// `ladder_notice` (`turn_recovery_autorecover.py:64-67`) with the same copy and `:.0f` rounding.
pub fn ladder_notice(wait_s: f64, cycle: i64, total: i64, platform: &str) -> String {
    let text = format!(
        "⏳ Provider temporarily unavailable — retrying automatically in {wait_s:.0}s (cycle {cycle}/{total})"
    );
    let hint = stop_hint(platform);
    if hint.is_empty() {
        text
    } else {
        format!("{text}; {hint}")
    }
}

/// Full pure outcome of one recovery cycle: verdict plus the cycle / wait / notice that the
/// real function emits before sleeping. All three are `None` when the ladder does not apply.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoRecoveryDecision {
    pub verdict: RecoveryVerdict,
    pub cycle: Option<i64>,
    pub wait: Option<LadderWait>,
    pub notice: Option<String>,
}

/// The pure decision core of `auto_recover_after_exhaustion`
/// (`turn_recovery_autorecover.py:70-112`): an ineligible or spent ladder is `None`; otherwise
/// compute `cycle = used + 1`, the wait and notice, then an interrupt returns, a redirect
/// breaks, and a completed wait continues (an interrupt outranks a pending redirect).
pub fn auto_recover_decision(facts: &RecoveryFacts) -> AutoRecoveryDecision {
    let not_applicable = AutoRecoveryDecision {
        verdict: RecoveryVerdict::NotApplicable,
        cycle: None,
        wait: None,
        notice: None,
    };
    if !ladder_eligible(facts) || ladder_exhausted(facts) {
        return not_applicable;
    }
    let total = auto_recovery_cycles(facts.configured_cycles);
    let cycle = facts.cycles_used + 1;
    let wait = ladder_wait_seconds(cycle, facts.retry_after);
    let notice = ladder_notice(wait.seconds, cycle, total, &facts.platform);
    let verdict = if facts.interrupted {
        RecoveryVerdict::Return
    } else if facts.redirect_pending {
        RecoveryVerdict::Break
    } else {
        RecoveryVerdict::Continue
    };
    AutoRecoveryDecision {
        verdict,
        cycle: Some(cycle),
        wait: Some(wait),
        notice: Some(notice),
    }
}
