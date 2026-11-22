//! F8 handoff **pure policy core**: target selection, eligibility refusals, payload shaping
//! and guest-claim routing verdicts — with every external fact injected.
//!
//! Rust port of the pinned Python facts recorded in
//! `migration/fixtures/handoff_policy.json` (generator:
//! `migration/gen_handoff_policy_fixtures.py`). This module never reads the gateway config,
//! an auth store, a clock, an env var or the user's home; it opens no socket and sends no
//! request. It is a decision core only, so the Python reference can be verified byte-for-byte
//! before any side effect is wired.
//!
//! * [`select_handoff_target`] / [`handoff_eligible`] mirror
//!   `gateway/handoff_target.py::resolve_handoff_home` (plus `_relay_fronts` and
//!   `HandoffTargetError`) and `gateway/session_handoff.py::request` / `_destination` /
//!   `HandoffRefusal`. The target reasons are `unknown_platform`, `platform_not_enabled` and
//!   `no_home_channel`; the wire refusal reason is `invalid_params` (or `session_busy`).
//! * [`build_handoff_payload`] mirrors the pure return shapes of
//!   `gateway/session_handoff.py::request` / `state` / `fail` and `HandoffRefusal`.
//! * [`classify_claim`] / [`claim_due`] mirror
//!   `hermes_cli/guest_handoff.py::_classify` / `_due` and the `_REFUSALS` / `_FAILURE_COPY`
//!   tables. A 200 with `status == "claimed"` claims; other 200s and unlisted errors retry;
//!   `unknown_token` / `already_retired` are gone; the three listed refusal codes fail.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! The `Platform` enum, `get_home_channel`, the authority store's `request_handoff` CAS and
//! the `POST /api/anonymous/claim` call all remain in Python/Rust impure callers. This slice
//! ports only the pure decisions: which target a handoff would reach, whether it is allowed,
//! the payload it would return and the verdict a claim response produces.

use serde_json::{Value, json};

/// The pure verdict of a handoff request before any store write. `as_str` names are internal
/// decision labels; the wire refusal reason is carried by [`HandoffEligibility::reason_code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffVerdict {
    Eligible,
    InvalidPlatform,
    UnknownPlatform,
    PlatformNotEnabled,
    NoHomeChannel,
    SessionBusy,
    InFlight,
}

impl HandoffVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            HandoffVerdict::Eligible => "eligible",
            HandoffVerdict::InvalidPlatform => "invalid_platform",
            HandoffVerdict::UnknownPlatform => "unknown_platform",
            HandoffVerdict::PlatformNotEnabled => "platform_not_enabled",
            HandoffVerdict::NoHomeChannel => "no_home_channel",
            HandoffVerdict::SessionBusy => "session_busy",
            HandoffVerdict::InFlight => "in_flight",
        }
    }
}

/// The resolved destination of an eligible handoff (the home channel the watcher delivers to).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffTarget {
    pub platform: String,
    pub home_name: String,
    pub chat_id: String,
}

/// Outcome of [`select_handoff_target`]: the verdict, the target when eligible, and the human
/// refusal copy (empty on eligibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffTargetSelection {
    pub verdict: HandoffVerdict,
    pub target: Option<HandoffTarget>,
    pub message: String,
}

/// Outcome of [`handoff_eligible`]: the full `HandoffRefusal` wire shape for a denial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffEligibility {
    pub eligible: bool,
    pub verdict: HandoffVerdict,
    /// Wire reason: `""` on success, `invalid_params` for a bad platform/target, `session_busy`
    /// for a live task or an in-flight handoff.
    pub reason_code: String,
    /// Wire `field`: `platform`, `handoff`, or empty.
    pub field: String,
    /// Wire `message` — the human detail shown verbatim by Desktop and CLI.
    pub message: String,
}

/// Routing verdict for one guest-claim response (`hermes_cli/guest_handoff.py::_classify`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimOutcome {
    Claimed,
    Gone,
    Retry,
    Fail,
}

impl ClaimOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            ClaimOutcome::Claimed => "claimed",
            ClaimOutcome::Gone => "gone",
            ClaimOutcome::Retry => "retry",
            ClaimOutcome::Fail => "fail",
        }
    }
}

/// Claim verdict plus the `_FAILURE_COPY` line `result_lines` would show for a final refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimVerdict {
    pub outcome: ClaimOutcome,
    pub failure_copy: String,
}

/// Every fact the pure policies need, supplied by the caller. No field is read from the
/// process environment, a config file, a store or a clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffFacts {
    // `gateway/handoff_target.py::resolve_handoff_home`
    /// The raw platform string from the request (normalized before any decision).
    pub platform_raw: String,
    /// Whether `Platform(platform_name)` would succeed.
    pub platform_known: bool,
    /// Whether the platform has a native, enabled gateway block.
    pub native_enabled: bool,
    /// Whether a RELAY block fronts this platform name.
    pub relay_fronts: bool,
    /// Whether `get_home_channel` returned a home.
    pub has_home: bool,
    /// `home.chat_id`; empty is the same as no home.
    pub home_chat_id: String,
    /// `home.name`, carried into the request payload.
    pub home_name: String,

    // `gateway/session_handoff.py`
    pub session_id: String,
    /// A live task owns the session (`live.task is not None and not live.task.done()`).
    pub session_busy: bool,
    /// `request_handoff` returned falsy — a handoff is already queued.
    pub handoff_in_flight: bool,
    /// Record's `state`, for the `handoff.state` payload.
    pub state: String,
    /// Record's `platform`, for the `handoff.state` payload.
    pub platform_state: String,
    /// Record's `error`, for the `handoff.state` payload and the fail-reason input.
    pub error: String,
    /// Whether `fail_handoff` performed the write.
    pub fail_succeeded: bool,
    /// The current record state when no fail write happened.
    pub current_state: String,
    /// Payload shape to build: `request`, `state`, `fail` or `refusal`.
    pub payload_kind: String,

    // `hermes_cli/guest_handoff.py`
    pub claim_status: i64,
    pub claim_body_status: String,
    pub claim_error: String,
    /// Record state is in `_ACTIVE` (`pending` / `retrying`).
    pub claim_state_active: bool,
    /// `next_attempt_at` as injected integer seconds (0 when absent).
    pub next_attempt_at_s: i64,
    /// Injected "now" in integer seconds — never a live clock read.
    pub now_s: i64,
}

impl Default for HandoffFacts {
    fn default() -> Self {
        Self {
            platform_raw: "telegram".to_string(),
            platform_known: true,
            native_enabled: true,
            relay_fronts: false,
            has_home: true,
            home_chat_id: "chat-1".to_string(),
            home_name: "Ops".to_string(),
            session_id: "session-1".to_string(),
            session_busy: false,
            handoff_in_flight: false,
            state: "pending".to_string(),
            platform_state: "telegram".to_string(),
            error: String::new(),
            fail_succeeded: true,
            current_state: "pending".to_string(),
            payload_kind: "request".to_string(),
            claim_status: 200,
            claim_body_status: "claimed".to_string(),
            claim_error: String::new(),
            claim_state_active: true,
            next_attempt_at_s: 0,
            now_s: 0,
        }
    }
}

/// `gateway/session_handoff.py::request` — `platform_name.strip().lower()`.
pub fn normalize_platform(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// `gateway/session_handoff.py::fail` — `(reason.strip())[:500] or 'handoff failed'`
/// (Python slices by code point).
pub fn normalize_fail_reason(reason: &str) -> String {
    let clipped: String = reason.trim().chars().take(500).collect();
    if clipped.is_empty() {
        "handoff failed".to_string()
    } else {
        clipped
    }
}

/// The eligibility precedence, shared by the target selector and the refusal shaper.
///
/// The order is the source order: blank platform, live task, then the three
/// `resolve_handoff_home` reasons, then an already-in-flight handoff.
fn decide(facts: &HandoffFacts) -> HandoffVerdict {
    if normalize_platform(&facts.platform_raw).is_empty() {
        HandoffVerdict::InvalidPlatform
    } else if facts.session_busy {
        HandoffVerdict::SessionBusy
    } else if !facts.platform_known {
        HandoffVerdict::UnknownPlatform
    } else if !facts.native_enabled && !facts.relay_fronts {
        HandoffVerdict::PlatformNotEnabled
    } else if !facts.has_home || facts.home_chat_id.is_empty() {
        HandoffVerdict::NoHomeChannel
    } else if facts.handoff_in_flight {
        HandoffVerdict::InFlight
    } else {
        HandoffVerdict::Eligible
    }
}

/// `_REFUSALS[reason].format(platform=platform)` from `gateway/session_handoff.py::_destination`.
fn target_message(verdict: HandoffVerdict, platform: &str) -> String {
    match verdict {
        HandoffVerdict::UnknownPlatform => format!("unknown platform '{platform}'"),
        HandoffVerdict::PlatformNotEnabled => {
            format!("platform '{platform}' is not configured/enabled in the gateway")
        }
        HandoffVerdict::NoHomeChannel => format!(
            "no home channel configured for {platform}; \
             set one with /sethome on the destination chat first"
        ),
        _ => String::new(),
    }
}

/// Pure target choice over injected facts. Only an eligible request gets a [`HandoffTarget`];
/// a denial carries the human copy and a `None` target.
pub fn select_handoff_target(facts: &HandoffFacts) -> HandoffTargetSelection {
    let verdict = decide(facts);
    let platform = normalize_platform(&facts.platform_raw);
    let target = if verdict == HandoffVerdict::Eligible {
        Some(HandoffTarget {
            platform: platform.clone(),
            home_name: facts.home_name.clone(),
            chat_id: facts.home_chat_id.clone(),
        })
    } else {
        None
    };
    HandoffTargetSelection {
        verdict,
        target,
        message: target_message(verdict, &platform),
    }
}

/// Pure allow/deny with the `HandoffRefusal` wire shape: reason code, field and human message.
pub fn handoff_eligible(facts: &HandoffFacts) -> HandoffEligibility {
    let verdict = decide(facts);
    let platform = normalize_platform(&facts.platform_raw);
    let (reason_code, field, message) = match verdict {
        HandoffVerdict::Eligible => (String::new(), String::new(), String::new()),
        HandoffVerdict::InvalidPlatform => (
            "invalid_params".to_string(),
            "platform".to_string(),
            "platform required".to_string(),
        ),
        HandoffVerdict::SessionBusy => (
            "session_busy".to_string(),
            String::new(),
            "wait for the current turn to finish, then retry the handoff".to_string(),
        ),
        HandoffVerdict::InFlight => (
            "session_busy".to_string(),
            "handoff".to_string(),
            "a handoff of this session is already in flight; wait for it to settle".to_string(),
        ),
        HandoffVerdict::UnknownPlatform
        | HandoffVerdict::PlatformNotEnabled
        | HandoffVerdict::NoHomeChannel => (
            "invalid_params".to_string(),
            "platform".to_string(),
            target_message(verdict, &platform),
        ),
    };
    HandoffEligibility {
        eligible: verdict == HandoffVerdict::Eligible,
        verdict,
        reason_code,
        field,
        message,
    }
}

/// Pure deterministic payload shaping over injected strings. Returns `None` for an unknown
/// `payload_kind` (never a fabricated payload).
pub fn build_handoff_payload(facts: &HandoffFacts) -> Option<Value> {
    match facts.payload_kind.as_str() {
        "request" => Some(json!({
            "queued": true,
            "session_key": &facts.session_id,
            "platform": normalize_platform(&facts.platform_raw),
            "home_name": &facts.home_name,
        })),
        "state" => Some(json!({
            "state": &facts.state,
            "platform": &facts.platform_state,
            "error": &facts.error,
        })),
        "fail" => Some(json!({
            "failed": facts.fail_succeeded,
            "state": if facts.fail_succeeded { "failed" } else { facts.current_state.as_str() },
        })),
        "refusal" => {
            let eligibility = handoff_eligible(facts);
            Some(json!({
                "reason": &eligibility.reason_code,
                "field": &eligibility.field,
                "message": &eligibility.message,
            }))
        }
        _ => None,
    }
}

/// `_FAILURE_COPY` from `hermes_cli/guest_handoff.py`, used by `result_lines` for a final
/// refusal. Only the two listed codes have human copy; anything else shows the generic line.
fn failure_copy(outcome: ClaimOutcome, error: &str) -> String {
    if outcome != ClaimOutcome::Fail {
        return String::new();
    }
    match error {
        "client_not_allowed" => {
            "This sign-in can't receive them. Sign in again with `hermes auth add nous`."
                .to_string()
        }
        "account_locked" => "This Nous account is locked.".to_string(),
        _ => String::new(),
    }
}

/// `hermes_cli/guest_handoff.py::_classify` over injected response facts plus the copy a
/// final refusal would show. A 200 with `status == "claimed"` is claimed; a 200 with any
/// other status retries; refusal codes map through `_REFUSALS`; unlisted codes retry.
pub fn classify_claim(facts: &HandoffFacts) -> ClaimVerdict {
    let outcome = if facts.claim_status == 200 {
        if facts.claim_body_status == "claimed" {
            ClaimOutcome::Claimed
        } else {
            ClaimOutcome::Retry
        }
    } else {
        match facts.claim_error.as_str() {
            "unknown_token" | "already_retired" => ClaimOutcome::Gone,
            "client_not_allowed" | "account_locked" | "invalid_request" => ClaimOutcome::Fail,
            _ => ClaimOutcome::Retry,
        }
    };
    ClaimVerdict {
        outcome,
        failure_copy: failure_copy(outcome, &facts.claim_error),
    }
}

/// `hermes_cli/guest_handoff.py::_due`: an active record is due once `next_attempt_at <= now`.
pub fn claim_due(facts: &HandoffFacts) -> bool {
    facts.claim_state_active && facts.next_attempt_at_s <= facts.now_s
}
