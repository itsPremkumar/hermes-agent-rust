//! Pure API-call decisions (F4 / turn loop).
//!
//! Port of the CPU-bound decision layer of `agent/turn_api_call.py` — the streaming call-gate,
//! request shaping and the pre/post-call verdicts that decide whether the retry loop makes the
//! call, retries after a redirect, leaves it after an interrupt, or skips it for a Nous rate limit.
//! Every fact is injected — no filesystem, environment, clock, sleep, config, lock, agent,
//! network or LLM read. Source citations are in each doc comment. This module deliberately does
//! NOT port the side-effecting orchestration of `perform_api_call` / `handle_api_interrupt` /
//! `nous_rate_limit_guard` (spinner, middleware, redirect lock, transport, session persist,
//! message append, status buffer, fallback activation, sleeps, result construction): those
//! outcomes enter as injected facts exactly as the auto-recovery ladder injects its wait result.
//!
//! # What is ported (with source citations)
//!
//! * [`should_stream`] — the real named pure helper `_should_stream`
//!   (`agent/turn_api_call.py:46-69`). The two registry lookups it makes (`get_provider_profile`
//!   and `_is_external_process_provider`) enter as injected facts, so the branch structure is
//!   byte-faithful with no plugin/config read.
//! * [`call_role`] — the request-shaping `call_role` decision in `perform_api_call`
//!   (`turn_api_call.py:116-123`).
//! * [`perform_api_call_decision`] — the post-call response-vs-redirect crossing check
//!   (`turn_api_call.py:154-163`).
//! * [`handle_api_interrupt_decision`] — the mid-call interrupt decision
//!   (`turn_api_call.py:190-217`), including the partial-reply / repetition final-response
//!   selection. `is_runaway_repetition` and the two display constants are injected facts.
//! * [`nous_rate_guard_decision`] — the skip-the-call gate and its rebound retry locals
//!   (`turn_api_call.py:246-296`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! There is no Python helper named `call_role`, `perform_api_call_decision`,
//! `handle_api_interrupt_decision` or `nous_rate_guard_decision`: each is the pure slice of a real
//! side-effecting function's body, named after its local variable/outcome and inlined with the
//! same rules rather than inventing a new rule. The response payload, spinner object and failure
//! result dict are side-effect products and are represented only by the decision fields that
//! observe them (action, restart flag, interrupted flag, `has_result`).

use serde_json::Value;

/// The real `action` vocabulary across the three verdict dataclasses in `turn_api_call.py`:
/// `ApiCallVerdict.action` / `ApiInterruptVerdict.action` (`"fallthrough" | "break"`, :36-44,
/// :166-174) and `NousRateGuardVerdict.action` (`"fallthrough" | "break" | "return"`, :220-230).
/// `Fallthrough` makes the call / accepts the response, `Break` leaves the retry loop for a
/// rebuild, `Return` emits a terminal result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiCallVerdict {
    Fallthrough,
    Break,
    Return,
}

impl ApiCallVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fallthrough => "fallthrough",
            Self::Break => "break",
            Self::Return => "return",
        }
    }
}

/// The metadata `call_role` of `perform_api_call` (`turn_api_call.py:116-123`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallRole {
    Delegated,
    Fallback,
    Primary,
}

impl CallRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delegated => "delegated",
            Self::Fallback => "fallback",
            Self::Primary => "primary",
        }
    }
}

/// Rebound locals of the post-call redirect decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallDecision {
    pub verdict: ApiCallVerdict,
    /// `_retry.restart_with_redirected_messages` (`:159`).
    pub restart_with_redirected_messages: bool,
    /// The (possibly rebound) `interrupted` flag (`:161`).
    pub interrupted: bool,
}

/// Rebound locals of the mid-call interrupt decision plus the terminal copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptDecision {
    pub verdict: ApiCallVerdict,
    /// `_retry.restart_with_redirected_messages` (`:191`).
    pub restart_with_redirected_messages: bool,
    pub interrupted: bool,
    pub final_response: String,
}

/// Rebound locals of the Nous rate-limit call-gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NousRateDecision {
    pub verdict: ApiCallVerdict,
    pub retry_count: i64,
    pub compression_attempts: i64,
    /// Whether a terminal `result` dict was produced (`:282-293`); its content is a side-effect
    /// product of `stamp_failure` / `site_copy` and is not reconstructed here.
    pub has_result: bool,
}

/// All reads the four decisions make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiCallFacts {
    // `_should_stream` inputs (:46-69).
    /// `getattr(agent, "_disable_streaming", False)` (:49).
    pub disable_streaming: bool,
    /// `str(agent.base_url or "").lower()` (:51) — lowercasing happens at the injection site.
    pub base_url: String,
    pub provider: String,
    /// `getattr(profile, "supports_streaming", None)` (:58): `None` when the profile is absent or
    /// the attribute is missing/`None`, `Some(true)` / `Some(false)` for an explicit capability.
    pub supports_streaming: Option<bool>,
    /// `_is_external_process_provider(agent.provider)` (:61).
    pub is_external_process_provider: bool,
    /// `agent._has_stream_consumers()` (:63).
    pub has_stream_consumers: bool,
    /// `isinstance(getattr(agent, "client", None), Mock)` (:67).
    pub is_mock_client: bool,

    // `perform_api_call` request-shaping inputs (:116-123).
    pub is_subagent: bool,
    pub fallback_index: i64,

    // `perform_api_call` post-call decision inputs (:150-163).
    pub redirect_crossed_response: bool,
    /// `agent.clear_interrupt(preserve_redirect=True)` (:158, :190).
    pub clear_interrupt_preserve_redirect_succeeded: bool,
    /// The `interrupted` argument shared by `perform_api_call` and `handle_api_interrupt`.
    pub interrupted: bool,

    // `handle_api_interrupt` decision inputs (:190-217).
    /// `agent._has_pending_redirect()` (:190).
    pub pending_redirect: bool,
    /// `agent._strip_think_blocks(...).strip()` of the streamed partial (:200-202).
    pub partial_text: String,
    /// `is_runaway_repetition(_partial)` (:203).
    pub runaway_repetition: bool,
    /// `api_elapsed = time.time() - api_start_time` (:193).
    pub api_elapsed: f64,
    /// `agent.repetition_guard.REPETITION_LOOP_INTERRUPTED` (:208), injected to keep freshness.
    pub repetition_marker: String,
    /// `conversation_loop.INTERRUPT_WAITING_FOR_MODEL_PREFIX` (:215), injected to keep freshness.
    pub interrupt_prefix: String,
    /// The incoming `final_response` argument, returned unchanged on the redirect path (:192).
    pub prior_final_response: String,

    // `nous_rate_limit_guard` inputs (:246-296).
    /// `_nous_remaining is not None and _nous_remaining > 0` (:261).
    pub nous_rate_limit_active: bool,
    /// `agent._try_activate_fallback()` (:270).
    pub fallback_activation_succeeded: bool,
    pub retry_count: i64,
    pub compression_attempts: i64,
}

impl ApiCallFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let int_field = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Some(Self {
            disable_streaming: bool_field("disable_streaming"),
            base_url: str_field("base_url"),
            provider: str_field("provider"),
            supports_streaming: value.get("supports_streaming").and_then(Value::as_bool),
            is_external_process_provider: bool_field("is_external_process_provider"),
            has_stream_consumers: bool_field("has_stream_consumers"),
            is_mock_client: bool_field("is_mock_client"),
            is_subagent: bool_field("is_subagent"),
            fallback_index: int_field("fallback_index"),
            redirect_crossed_response: bool_field("redirect_crossed_response"),
            clear_interrupt_preserve_redirect_succeeded: bool_field(
                "clear_interrupt_preserve_redirect_succeeded",
            ),
            interrupted: bool_field("interrupted"),
            pending_redirect: bool_field("pending_redirect"),
            partial_text: str_field("partial_text"),
            runaway_repetition: bool_field("runaway_repetition"),
            api_elapsed: value
                .get("api_elapsed")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            repetition_marker: str_field("repetition_marker"),
            interrupt_prefix: str_field("interrupt_prefix"),
            prior_final_response: str_field("prior_final_response"),
            nous_rate_limit_active: bool_field("nous_rate_limit_active"),
            fallback_activation_succeeded: bool_field("fallback_activation_succeeded"),
            retry_count: int_field("retry_count"),
            compression_attempts: int_field("compression_attempts"),
        })
    }
}

/// `_should_stream` (`turn_api_call.py:46-69`), faithful to its branch order. Returns `true` when
/// the request should use the streaming transport; the two registry lookups the Python helper
/// performs are injected as [`ApiCallFacts::supports_streaming`] and
/// [`ApiCallFacts::is_external_process_provider`].
pub fn should_stream(facts: &ApiCallFacts) -> bool {
    // :49-50 — an explicit session/provider disable wins.
    if facts.disable_streaming {
        return false;
    }
    // :51-53 — ACP transports stay non-streaming (scheme compared on the lowercased URL).
    let base = facts.base_url.to_lowercase();
    if base.starts_with("acp://") || base.starts_with("acp+tcp://") {
        return false;
    }
    // :58-60 — a profile that declares no streaming support opts out.
    if facts.supports_streaming == Some(false) {
        return false;
    }
    // :61-62 — process providers must opt in explicitly (`streaming is not True`).
    if facts.is_external_process_provider && facts.supports_streaming != Some(true) {
        return false;
    }
    // :63-69 — without display consumers, moa and Mock clients stay non-streaming.
    if !facts.has_stream_consumers {
        if facts.provider == "moa" {
            return false;
        }
        if facts.is_mock_client {
            return false;
        }
    }
    true
}

/// The metadata `call_role` of `perform_api_call` (`turn_api_call.py:116-123`): a delegated child
/// outranks a fallback index, which outranks the primary provider.
pub fn call_role(facts: &ApiCallFacts) -> CallRole {
    if facts.is_subagent {
        CallRole::Delegated
    } else if facts.fallback_index > 0 {
        CallRole::Fallback
    } else {
        CallRole::Primary
    }
}

/// The response-vs-redirect crossing check at `turn_api_call.py:154-163`. A redirect that crosses
/// the response discards it and leaves the loop for a rebuild: a successful
/// `clear_interrupt(preserve_redirect=True)` arms the rebuild on `_retry`, otherwise the turn is
/// marked interrupted. With no crossing, the response falls through to verification.
pub fn perform_api_call_decision(facts: &ApiCallFacts) -> CallDecision {
    if facts.redirect_crossed_response {
        let cleared = facts.clear_interrupt_preserve_redirect_succeeded;
        return CallDecision {
            verdict: ApiCallVerdict::Break,
            restart_with_redirected_messages: cleared,
            interrupted: if cleared { facts.interrupted } else { true },
        };
    }
    CallDecision {
        verdict: ApiCallVerdict::Fallthrough,
        restart_with_redirected_messages: false,
        interrupted: facts.interrupted,
    }
}

/// The mid-call `InterruptedError` decision at `turn_api_call.py:190-217`. A pending redirect keeps
/// its correction queued for the outer-loop rebuild. Otherwise the turn is interrupted and the
/// streamed partial becomes the final-response copy: a runaway loop is masked with the hidden
/// repetition marker (:203-208), a distinct partial is kept (:209-213), and an empty partial gets
/// the elapsed-time notice (:214-215).
pub fn handle_api_interrupt_decision(facts: &ApiCallFacts) -> InterruptDecision {
    if facts.pending_redirect && facts.clear_interrupt_preserve_redirect_succeeded {
        return InterruptDecision {
            verdict: ApiCallVerdict::Break,
            restart_with_redirected_messages: true,
            interrupted: facts.interrupted,
            final_response: facts.prior_final_response.clone(),
        };
    }
    let final_response = if !facts.partial_text.is_empty() {
        if facts.runaway_repetition {
            facts.repetition_marker.clone()
        } else {
            facts.partial_text.clone()
        }
    } else {
        format!(
            "{}{:.1}s elapsed).",
            facts.interrupt_prefix, facts.api_elapsed
        )
    };
    InterruptDecision {
        verdict: ApiCallVerdict::Break,
        restart_with_redirected_messages: false,
        interrupted: true,
        final_response,
    }
}

/// The Nous rate-limit call-gate at `turn_api_call.py:246-296`. Only the Nous provider with an
/// active recorded limit skips the call: a successful fallback activation resets the retry locals
/// and breaks to the restart handler (:270-276); with no fallback the gate emits a terminal result
/// (:277-293). Everyone else falls through to make the call (:295-296).
pub fn nous_rate_guard_decision(facts: &ApiCallFacts) -> NousRateDecision {
    if facts.provider == "nous" && facts.nous_rate_limit_active {
        if facts.fallback_activation_succeeded {
            return NousRateDecision {
                verdict: ApiCallVerdict::Break,
                retry_count: 0,
                compression_attempts: 0,
                has_result: false,
            };
        }
        return NousRateDecision {
            verdict: ApiCallVerdict::Return,
            retry_count: facts.retry_count,
            compression_attempts: facts.compression_attempts,
            has_result: true,
        };
    }
    NousRateDecision {
        verdict: ApiCallVerdict::Fallthrough,
        retry_count: facts.retry_count,
        compression_attempts: facts.compression_attempts,
        has_result: false,
    }
}
