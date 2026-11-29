//! F4-Loop — pure **turn-loop phase decisions** over injected facts.
//!
//! Source of truth (read via `ast`, executed over injected literal facts):
//!
//! * `agent/turn_overflow.py` — `recover_from_overflow` (:463), `_recover_payload_too_large`
//!   (:220), `_recover_context_length` (:360), `_clamp_output_cap` (:279),
//!   `_adopt_provider_context_limit` (:316), `_Recovery::count_attempt` (:102).
//! * `agent/turn_truncation.py` — `boosted_output_cap` (:390), `_continue_text` (:313),
//!   `_abort_reason` (:257), `partial_result` (:171).
//! * `agent/turn_api_error.py` — `handle_api_error` (:53) and its terminal
//!   `settle_unrecovered_error` (:271); `ApiErrorVerdict` / `UnrecoveredErrorVerdict` actions.
//! * `agent/turn_recovery.py` — `compute_error_backoff` (:1488),
//!   `free_tier_cooldown_ends_turn` (:1555), `abort_turn_on_interrupt` (:1413).
//! * `agent/conversation_loop.py` — `_run_phase` (:1525) dispatch + latched-field copy-back,
//!   `_should_skip_model_call_for_reference_handoff` (:190),
//!   `_restore_user_after_reference_handoff` (:172), `_should_rearm_compression_budget` (:226),
//!   `_pressure_with_real_floor` (:388), `_billing_terminal_label` (:599),
//!   `_maybe_inject_run_budget_wrapup` (:137).
//!
//! This is a **decision core only**: no clock, random, env, filesystem, network, config,
//! credential, LLM, agent-object, thread or send. Every external term is an injected fact. It does
//! **not** duplicate the message-flow / prompt-cache / compression execution invariants already
//! owned by `agent_loop.rs` (preflight compression gate, deferred compression results) and
//! `agent_runtime_helpers.rs` (content flattening, think blocks, intent-ack). Those remain the
//! single owners; the two pure leaves that already live in `agent_loop.rs`
//! (`boosted_output_cap`, `join_truncated_parts`) are forwarded to, not re-implemented. Here the
//! prompt-caching invariant is expressed as one bit:
//! `TurnPhaseVerdict::cache_break` is true **only** for the compression phase and the compression
//! rung of the recovery ladder —
//! compression is the sanctioned cache break, every other phase returns `cache_break = false`.
//!
//! Fixtures: `migration/fixtures/gateway_turn_phases.json` (generator
//! `migration/gen_gateway_turn_phases_fixtures.py`); replay:
//! `rust/hermes_backend/tests/gateway_turn_phases_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// `agent/turn_truncation.py::_continue_text` — continuation stops at `n < 4`, i.e. four attempts.
pub const MAX_LENGTH_CONTINUATIONS: i64 = 4;
/// `agent/turn_truncation.py::boosted_output_cap` — `max(32768, anchor * 2)` floor.
pub const BOOST_FLOOR: i64 = 32_768;
/// `agent/turn_overflow.py::_clamp_output_cap` — the safety margin subtracted from the bound.
pub const OUTPUT_CAP_MARGIN: i64 = 64;
/// `agent/retry_utils.py::RETRY_AFTER_CAP_S`.
pub const RETRY_AFTER_CAP_S: f64 = 600.0;
/// `agent/conversation_loop.py::_UNEXPLAINED_REJECTION_FRACTION` (:40).
pub const UNEXPLAINED_REJECTION_FRACTION: f64 = 0.5;
/// `agent/conversation_loop.py::_maybe_inject_run_budget_wrapup` — `0.8 * budget`.
pub const WRAPUP_FRACTION: f64 = 0.8;

/// `agent/error_classifier.py::RETRYABLE_CLIENT_REASONS` (the exact set, as wire strings).
pub const RETRYABLE_CLIENT_REASONS: [&str; 7] = [
    "rate_limit",
    "upstream_rate_limit",
    "overloaded",
    "context_overflow",
    "payload_too_large",
    "long_context_tier",
    "thinking_signature",
];

/// A turn-loop phase whose decision is supported by this core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnPhase {
    Preflight,
    ApiCall,
    ApiError,
    OverflowRecovery,
    TruncationRecovery,
    Compression,
    HandoffTransition,
    HookMiddleware,
    UsageAccounting,
    Cancellation,
    Finalize,
    /// Fail-closed: an unknown wire name is refused, never guessed.
    Unsupported,
}

impl TurnPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::ApiCall => "api_call",
            Self::ApiError => "api_error",
            Self::OverflowRecovery => "overflow_recovery",
            Self::TruncationRecovery => "truncation_recovery",
            Self::Compression => "compression",
            Self::HandoffTransition => "handoff_transition",
            Self::HookMiddleware => "hook_middleware",
            Self::UsageAccounting => "usage_accounting",
            Self::Cancellation => "cancellation",
            Self::Finalize => "finalize",
            Self::Unsupported => "unsupported",
        }
    }

    /// Parse a fixture wire name; unknown names become [`Self::Unsupported`] (fail closed).
    pub fn parse(raw: &str) -> Self {
        match raw {
            "preflight" => Self::Preflight,
            "api_call" => Self::ApiCall,
            "api_error" => Self::ApiError,
            "overflow_recovery" => Self::OverflowRecovery,
            "truncation_recovery" => Self::TruncationRecovery,
            "compression" => Self::Compression,
            "handoff_transition" => Self::HandoffTransition,
            "hook_middleware" => Self::HookMiddleware,
            "usage_accounting" => Self::UsageAccounting,
            "cancellation" => Self::Cancellation,
            "finalize" => Self::Finalize,
            _ => Self::Unsupported,
        }
    }

    pub fn is_supported(self) -> bool {
        self != Self::Unsupported
    }
}

/// The rung selected by the overflow / truncation recovery ladder. Mirrors the action vocabulary
/// of `OverflowVerdict` / `TruncationVerdict` / `ApiErrorVerdict` ("return"/"break"/"continue"/
/// "fallthrough") plus a stable machine step name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryOutcome {
    pub action: &'static str,
    pub step: &'static str,
    pub safe_output_cap: i64,
    pub boosted_output_cap: i64,
    pub compression_attempts: i64,
    pub exhausted: bool,
}

impl Default for RecoveryOutcome {
    fn default() -> Self {
        Self {
            action: "fallthrough",
            step: "fallthrough",
            safe_output_cap: 0,
            boosted_output_cap: 0,
            compression_attempts: 0,
            exhausted: false,
        }
    }
}

/// `agent/turn_api_error.py::settle_unrecovered_error` error classes, in check order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    Shutdown,
    Interrupt,
    LocalValidation,
    ClientNonRetryable,
    Overflow,
    RateLimited,
    RetriesExhausted,
    Retryable,
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shutdown => "shutdown",
            Self::Interrupt => "interrupt",
            Self::LocalValidation => "local_validation",
            Self::ClientNonRetryable => "client_nonretryable",
            Self::Overflow => "overflow",
            Self::RateLimited => "rate_limited",
            Self::RetriesExhausted => "retries_exhausted",
            Self::Retryable => "retryable",
        }
    }
}

/// Cancellation gate of `handle_api_error` (:145-160): a preserved redirect rebuilds the turn,
/// otherwise the interrupt is a hard cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelDecision {
    None,
    Redirect,
    Abort,
}

impl CancelDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Redirect => "redirect",
            Self::Abort => "abort",
        }
    }
}

/// Every external term the decisions read. No field is derived from the environment, a clock,
/// random, a config file, a store, an agent object or the process table.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnPhaseFacts {
    pub phase: String,

    // --- overflow / truncation ladder ---------------------------------------------------------
    pub classified_reason: String,
    pub wrapped_output_cap_budget: Option<i64>,
    pub available_output_tokens: Option<i64>,
    pub is_output_cap_error: bool,
    pub old_context_tokens: i64,
    pub request_tokens: i64,
    pub compression_attempts: i64,
    pub max_compression_attempts: i64,
    pub compression_shrank: bool,
    pub images_strippable: bool,
    pub provider_reported_limit: Option<i64>,
    pub local_server: bool,
    pub error_quotes_measurement: bool,
    pub max_tokens: i64,
    pub requested_cap: Option<i64>,
    pub base_cap: Option<i64>,
    pub retry_n: i64,
    pub model_output_limit: Option<i64>,
    /// Injected continuation fragments `[(text, is_partial_stub)]` for the truncation join.
    pub truncated_parts: Vec<(String, bool)>,

    // --- error classification / retry / cancellation ------------------------------------------
    pub interpreter_shutting_down: bool,
    pub interrupt_requested: bool,
    pub preserve_redirect: bool,
    pub is_local_validation_error: bool,
    pub shrink_spent: bool,
    pub reasoning_spent: bool,
    pub retryable: bool,
    pub should_compress: bool,
    pub should_fallback: bool,
    pub is_rate_limited: bool,
    pub is_zai_overload: bool,
    pub retry_count: i64,
    pub max_retries: i64,
    pub free_tier_cooldown: bool,
    pub stale_credential_retry: bool,
    pub has_pending_fallback: bool,
    pub fallback_activated: bool,
    pub primary_recovery_attempted: bool,
    pub primary_recovery_ok: bool,
    /// Injected `auto_recover_after_exhaustion` result: "none", "continue", "break", "return".
    pub auto_recover_action: String,
    pub retry_after_s: Option<f64>,
    pub adaptive_wait_s: Option<f64>,
    pub jittered_wait_s: f64,

    // --- usage / cost accounting --------------------------------------------------------------
    pub rough_pressure_tokens: i64,
    pub last_real_prompt_tokens: i64,
    pub awaiting_real_usage_after_compression: bool,
    pub billing_summary: String,
    pub billing_unverified: bool,
    /// Injected `completed_compaction_pending` latch for `_should_rearm_compression_budget`.
    pub completed_compaction_pending: bool,
    /// Injectable normalized prompt / threshold counts for the rearm predicate (the real rough
    /// token estimator is not owned by this module).
    pub prompt_tokens: i64,
    pub threshold_tokens: i64,
    pub run_budget_seconds: Option<f64>,
    pub elapsed_seconds: f64,
    pub wrapup_injected: bool,
    pub tool_tail_available: bool,
    pub tool_tail_persisted: bool,

    // --- handoff / delegation transition ------------------------------------------------------
    pub handoff_would_drive: bool,
    pub user_message_restorable: bool,
    pub user_message_already_last: bool,
}

impl TurnPhaseFacts {
    /// Parse a fixture row's `facts` object. Missing / wrong-typed keys take the same defaults as
    /// the Python signatures (empty strings, `None`, `False`, `0`, and `retry_n = 1`). No panic
    /// path is used on a production path.
    pub fn from_value(raw: &Value) -> Self {
        let string = |key: &str| -> String {
            raw.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let boolean =
            |key: &str| -> bool { raw.get(key).and_then(Value::as_bool).unwrap_or(false) };
        let integer = |key: &str| -> i64 { raw.get(key).and_then(Value::as_i64).unwrap_or(0) };
        let number = |key: &str| -> f64 { raw.get(key).and_then(Value::as_f64).unwrap_or(0.0) };
        let opt_integer = |key: &str| -> Option<i64> { raw.get(key).and_then(Value::as_i64) };
        let opt_number = |key: &str| -> Option<f64> { raw.get(key).and_then(Value::as_f64) };
        Self {
            phase: string("phase"),
            classified_reason: string("classified_reason"),
            wrapped_output_cap_budget: opt_integer("wrapped_output_cap_budget"),
            available_output_tokens: opt_integer("available_output_tokens"),
            is_output_cap_error: boolean("is_output_cap_error"),
            old_context_tokens: integer("old_context_tokens"),
            request_tokens: integer("request_tokens"),
            compression_attempts: integer("compression_attempts"),
            max_compression_attempts: integer("max_compression_attempts"),
            compression_shrank: boolean("compression_shrank"),
            images_strippable: boolean("images_strippable"),
            provider_reported_limit: opt_integer("provider_reported_limit"),
            local_server: boolean("local_server"),
            error_quotes_measurement: boolean("error_quotes_measurement"),
            max_tokens: integer("max_tokens"),
            requested_cap: opt_integer("requested_cap"),
            base_cap: opt_integer("base_cap"),
            retry_n: {
                let n = integer("retry_n");
                if n == 0 { 1 } else { n }
            },
            model_output_limit: opt_integer("model_output_limit"),
            truncated_parts: raw
                .get("truncated_parts")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| {
                            let pair = row.as_array()?;
                            Some((
                                pair.first()?.as_str()?.to_owned(),
                                pair.get(1)?.as_bool().unwrap_or(false),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            interpreter_shutting_down: boolean("interpreter_shutting_down"),
            interrupt_requested: boolean("interrupt_requested"),
            preserve_redirect: boolean("preserve_redirect"),
            is_local_validation_error: boolean("is_local_validation_error"),
            shrink_spent: boolean("shrink_spent"),
            reasoning_spent: boolean("reasoning_spent"),
            retryable: boolean("retryable"),
            should_compress: boolean("should_compress"),
            should_fallback: boolean("should_fallback"),
            is_rate_limited: boolean("is_rate_limited"),
            is_zai_overload: boolean("is_zai_overload"),
            retry_count: integer("retry_count"),
            max_retries: integer("max_retries"),
            free_tier_cooldown: boolean("free_tier_cooldown"),
            stale_credential_retry: boolean("stale_credential_retry"),
            has_pending_fallback: boolean("has_pending_fallback"),
            fallback_activated: boolean("fallback_activated"),
            primary_recovery_attempted: boolean("primary_recovery_attempted"),
            primary_recovery_ok: boolean("primary_recovery_ok"),
            auto_recover_action: {
                let action = string("auto_recover_action");
                if action.is_empty() {
                    "none".to_owned()
                } else {
                    action
                }
            },
            retry_after_s: opt_number("retry_after_s"),
            adaptive_wait_s: opt_number("adaptive_wait_s"),
            jittered_wait_s: number("jittered_wait_s"),
            rough_pressure_tokens: integer("rough_pressure_tokens"),
            last_real_prompt_tokens: integer("last_real_prompt_tokens"),
            awaiting_real_usage_after_compression: boolean("awaiting_real_usage_after_compression"),
            billing_summary: string("billing_summary"),
            billing_unverified: boolean("billing_unverified"),
            completed_compaction_pending: boolean("completed_compaction_pending"),
            prompt_tokens: integer("prompt_tokens"),
            threshold_tokens: integer("threshold_tokens"),
            run_budget_seconds: opt_number("run_budget_seconds"),
            elapsed_seconds: number("elapsed_seconds"),
            wrapup_injected: boolean("wrapup_injected"),
            tool_tail_available: boolean("tool_tail_available"),
            tool_tail_persisted: boolean("tool_tail_persisted"),
            handoff_would_drive: boolean("handoff_would_drive"),
            user_message_restorable: boolean("user_message_restorable"),
            user_message_already_last: boolean("user_message_already_last"),
        }
    }
}

/// Every observable decision of the phase core. `derive(Serialize)` is required by the byte-replay
/// test; field order is the fixture's deterministic key order.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TurnPhaseVerdict {
    pub phase: &'static str,
    pub supported: bool,
    pub action: &'static str,
    pub reason: &'static str,
    pub recovery_step: &'static str,
    pub safe_output_cap: i64,
    pub boosted_output_cap: i64,
    pub compression_attempts: i64,
    pub compression_exhausted: bool,
    pub error_class: &'static str,
    pub retry_action: &'static str,
    pub wait_s: f64,
    pub retry_count: i64,
    pub cancel: &'static str,
    pub hook_order: Vec<&'static str>,
    pub pressure_tokens: i64,
    pub billing_label: String,
    pub wrapup_injected: bool,
    pub skip_model_call: bool,
    pub restore_user: bool,
    pub cache_break: bool,
    pub rearm_compression_budget: bool,
    pub truncated_join: String,
}

/// `_clamp_output_cap` (:279-303): the provider's `available_out` is authoritative, the local
/// request estimate is the smaller bound minus a margin; a non-positive local estimate falls back
/// to the provider budget. Both branches clamp to at least one token.
pub fn clamp_output_cap(available_out: i64, old_ctx: i64, request_tokens: i64) -> i64 {
    let local_available_out = old_ctx - request_tokens;
    let bound = if local_available_out > 0 {
        available_out.min(local_available_out)
    } else {
        available_out
    };
    (bound - OUTPUT_CAP_MARGIN).max(1)
}

/// `agent/turn_truncation.py::boosted_output_cap` (:390-406). `base` defaults to `max_tokens` then
/// the requested cap then 4096; the anchor is the requested cap or the base; a provider limit that
/// is already met forbids doubling; the ceiling is `max(32768, 2 * anchor)`.
pub fn boosted_output_cap(facts: &TurnPhaseFacts) -> i64 {
    // `agent_loop.rs` is the single owner of this leaf's arithmetic (saturating doubling and the
    // 32768 / model-limit ceilings). Adapt the injected i64 facts to its usize signature instead
    // of duplicating the formula here.
    let to_usize = |value: i64| -> usize { usize::try_from(value.max(0)).unwrap_or(usize::MAX) };
    let requested_cap = facts.requested_cap.map(to_usize);
    let base = facts.base_cap.map(to_usize);
    let max_tokens = to_usize(facts.max_tokens);
    let model_output_limit = facts.model_output_limit.map(to_usize);
    let result = crate::agent_loop::boosted_output_cap(
        requested_cap,
        facts.retry_n,
        base,
        max_tokens,
        model_output_limit,
    );
    i64::try_from(result).unwrap_or(i64::MAX)
}

/// `_should_rearm_compression_budget` (:226-235): rough estimates cannot rearm the budget; only a
/// completed-compaction latch plus a positive normalized prompt count below the threshold.
pub fn should_rearm_compression_budget(
    compression_attempts: i64,
    completed_compaction_pending: bool,
    prompt_tokens: i64,
    threshold_tokens: i64,
) -> bool {
    compression_attempts != 0
        && completed_compaction_pending
        && prompt_tokens > 0
        && prompt_tokens < threshold_tokens
}

/// `_pressure_with_real_floor` (:388-418): the provider's last real prompt size floors the rough
/// estimate unless the one-turn post-compaction window is open.
pub fn pressure_with_real_floor(
    rough_tokens: i64,
    last_real_tokens: i64,
    awaiting_real_usage: bool,
) -> i64 {
    if last_real_tokens > rough_tokens && !awaiting_real_usage {
        last_real_tokens
    } else {
        rough_tokens
    }
}

/// `_billing_terminal_label` (:599-608): an unverified exhaustion must not assert the fact.
pub fn billing_terminal_label(summary: &str, unverified: bool) -> String {
    if unverified {
        format!(
            "Provider reported usage/credit exhaustion (unverified — the same error can be a content-filter rejection, not billing): {summary}"
        )
    } else {
        format!("Billing or credits exhausted: {summary}")
    }
}

/// Python owner: `_join_truncated_parts` (:307-322) + `_continuation_overlap_length` (:279-305).
/// Only interrupted-stream seams are deduped; the newline rule is unchanged.
pub fn join_truncated_parts(parts: &[(String, bool)]) -> String {
    // `agent_loop.rs` is the single owner of the continuation-seam dedupe (KMP overlap + the
    // newline rule). This fact-driven wrapper reuses it verbatim rather than duplicating it.
    crate::agent_loop::join_truncated_parts(parts)
}

/// The ordered overflow / truncation recovery ladder of `recover_from_overflow` (:463-493),
/// `_recover_payload_too_large` (:220-277) and `_recover_context_length` (:360-454). Order is
/// load-bearing: 413 before the generic 4xx handler; context length before non-retryable client
/// errors; output-cap clamp before compression; compression before the terminal fail.
pub fn recovery_ladder(facts: &TurnPhaseFacts) -> RecoveryOutcome {
    let mut outcome = RecoveryOutcome {
        safe_output_cap: 0,
        boosted_output_cap: boosted_output_cap(facts),
        ..RecoveryOutcome::default()
    };
    let attempts = facts.compression_attempts + 1;
    outcome.compression_attempts = attempts;
    let exhausted = attempts > facts.max_compression_attempts;
    outcome.exhausted = exhausted;

    if facts.classified_reason == "payload_too_large" {
        if exhausted {
            outcome.action = "return";
            outcome.step = "fail_turn";
        } else if facts.compression_shrank {
            outcome.action = "break";
            outcome.step = "compress_retry";
        } else if facts.images_strippable {
            outcome.action = "continue";
            outcome.step = "strip_images";
        } else {
            outcome.action = "return";
            outcome.step = "fail_turn";
        }
        return outcome;
    }

    let overflow =
        facts.classified_reason == "context_overflow" || facts.wrapped_output_cap_budget.is_some();
    if !overflow {
        return outcome;
    }

    if let Some(available) = facts.available_output_tokens {
        outcome.safe_output_cap =
            clamp_output_cap(available, facts.old_context_tokens, facts.request_tokens);
        if exhausted {
            outcome.action = "return";
            outcome.step = "fail_turn";
        } else {
            outcome.action = "break";
            outcome.step = "output_cap_clamp";
        }
        return outcome;
    }

    if facts.is_output_cap_error {
        outcome.action = "return";
        outcome.step = "output_cap_fail";
        return outcome;
    }

    let window = facts
        .provider_reported_limit
        .unwrap_or(facts.old_context_tokens);
    let unexplained = facts.local_server
        && !facts.error_quotes_measurement
        && window > 0
        && facts.request_tokens < (window as f64 * UNEXPLAINED_REJECTION_FRACTION) as i64;
    if unexplained {
        outcome.action = "return";
        outcome.step = "server_rejection_retryable";
        return outcome;
    }

    if exhausted {
        outcome.action = "return";
        outcome.step = "fail_turn";
    } else if facts.compression_shrank
        || facts
            .provider_reported_limit
            .is_some_and(|limit| limit < facts.old_context_tokens)
    {
        outcome.action = "break";
        outcome.step = "compress_retry";
    } else {
        outcome.action = "return";
        outcome.step = "context_fail";
    }
    outcome
}

/// `settle_unrecovered_error` class order (:271-380), with the interrupt/shutdown gates that
/// `handle_api_error` applies before it.
pub fn classify_streamed_error(facts: &TurnPhaseFacts) -> ErrorClass {
    if facts.interpreter_shutting_down {
        return ErrorClass::Shutdown;
    }
    if facts.interrupt_requested {
        return ErrorClass::Interrupt;
    }
    if facts.classified_reason == "context_overflow"
        || facts.classified_reason == "payload_too_large"
        || facts.wrapped_output_cap_budget.is_some()
    {
        return ErrorClass::Overflow;
    }
    let client = facts.is_local_validation_error
        || facts.shrink_spent
        || facts.reasoning_spent
        || (!facts.retryable
            && !facts.should_compress
            && !RETRYABLE_CLIENT_REASONS.contains(&facts.classified_reason.as_str()));
    if client {
        return ErrorClass::ClientNonRetryable;
    }
    if facts.is_rate_limited {
        return ErrorClass::RateLimited;
    }
    if facts.retry_count >= facts.max_retries {
        return ErrorClass::RetriesExhausted;
    }
    ErrorClass::Retryable
}

/// `handle_api_error` (:145-160) cancellation gate: preserve a pending steering redirect, else
/// hard-cancel. No interrupt -> no decision.
pub fn cancel_gate(facts: &TurnPhaseFacts) -> CancelDecision {
    if !facts.interrupt_requested {
        CancelDecision::None
    } else if facts.preserve_redirect {
        CancelDecision::Redirect
    } else {
        CancelDecision::Abort
    }
}

/// Retry verdict of `settle_unrecovered_error` with the backoff of `compute_error_backoff` (:1488)
/// collapsed into one injected `wait_s`. `retry_count` is rebindable (stale-credential / primary /
/// fallback reset it to zero).
pub fn retry_verdict(
    facts: &TurnPhaseFacts,
    error_class: ErrorClass,
    recovery: &RecoveryOutcome,
) -> (&'static str, f64, i64) {
    match error_class {
        ErrorClass::Shutdown => ("return", 0.0, facts.retry_count),
        ErrorClass::Interrupt => match cancel_gate(facts) {
            CancelDecision::Redirect => ("break", 0.0, facts.retry_count),
            _ => ("return", 0.0, facts.retry_count),
        },
        ErrorClass::Overflow => (recovery.action, 0.0, facts.retry_count),
        ErrorClass::LocalValidation | ErrorClass::ClientNonRetryable => {
            if facts.stale_credential_retry {
                ("continue", 0.0, 0)
            } else if (facts.should_fallback || facts.is_local_validation_error)
                && facts.fallback_activated
            {
                ("break", 0.0, 0)
            } else {
                ("return", 0.0, facts.retry_count)
            }
        }
        ErrorClass::RateLimited => {
            if facts.free_tier_cooldown {
                retry_exhausted(facts)
            } else {
                ("backoff", backoff_seconds(facts), facts.retry_count)
            }
        }
        ErrorClass::RetriesExhausted => retry_exhausted(facts),
        ErrorClass::Retryable => ("backoff", backoff_seconds(facts), facts.retry_count),
    }
}

fn retry_exhausted(facts: &TurnPhaseFacts) -> (&'static str, f64, i64) {
    if !facts.primary_recovery_attempted && facts.primary_recovery_ok {
        return ("continue", 0.0, 0);
    }
    if facts.fallback_activated {
        return ("break", 0.0, 0);
    }
    match facts.auto_recover_action.as_str() {
        "continue" => ("continue", 0.0, 0),
        "break" => ("break", 0.0, facts.retry_count),
        "return" => ("return", 0.0, facts.retry_count),
        _ => ("return", 0.0, facts.retry_count),
    }
}

/// `compute_error_backoff`: Retry-After wins (capped at `RETRY_AFTER_CAP_S`), then the adaptive
/// policy for rate limits / Z.AI overload, then jittered backoff. All three are injected values;
/// no clock or random is read.
pub fn backoff_seconds(facts: &TurnPhaseFacts) -> f64 {
    if let Some(retry_after) = facts.retry_after_s {
        return retry_after.min(RETRY_AFTER_CAP_S);
    }
    if (facts.is_rate_limited || facts.is_zai_overload) && facts.adaptive_wait_s.is_some() {
        return facts.adaptive_wait_s.unwrap_or(0.0);
    }
    facts.jittered_wait_s
}

/// Deterministic middleware order of `handle_api_error` (:53-240). Side-effecting hooks are
/// replaced by injected presence flags, but their relative order is the real one; shutdown and
/// interrupt short-circuit exactly where the real function returns.
pub fn hook_order(
    facts: &TurnPhaseFacts,
    phase: TurnPhase,
    error_class: ErrorClass,
) -> Vec<&'static str> {
    match phase {
        TurnPhase::ApiError => {
            let mut order = vec![
                "stop_spinner",
                "thinking_callback_clear",
                "recover_before_classification",
            ];
            if facts.interpreter_shutting_down {
                order.push("shutdown_exit");
                return order;
            }
            order.extend([
                "classify_api_error",
                "record_fallback_trigger",
                "api_request_error_hook",
                "recover_after_classification",
                "interrupt_gate",
            ]);
            if error_class == ErrorClass::Interrupt {
                return order;
            }
            order.extend(["route_classified_error", "settle_unrecovered_error"]);
            if error_class != ErrorClass::Overflow {
                order.push("backoff_wait");
            }
            order.push("restart_preflight");
            order
        }
        TurnPhase::OverflowRecovery | TurnPhase::TruncationRecovery => vec![
            "recovery_enter",
            "count_attempt",
            "compress_or_clamp",
            "restart_or_fail",
        ],
        TurnPhase::HandoffTransition => vec![
            "restore_user_check",
            "skip_model_call_gate",
            "latched_field_copy_back",
        ],
        TurnPhase::UsageAccounting => vec!["pressure_floor", "billing_label", "wrapup_gate"],
        TurnPhase::Compression => vec!["compression_enter", "sanctioned_cache_break"],
        TurnPhase::Cancellation => vec!["interrupt_gate", "persist_or_rebuild"],
        TurnPhase::HookMiddleware => vec!["pre_api_request_hook", "post_api_request_hook"],
        _ => vec!["phase_enter", "phase_exit"],
    }
}

/// Cost/usage decisions of `_pressure_with_real_floor`, `_billing_terminal_label` and
/// `_maybe_inject_run_budget_wrapup`.
pub fn usage_accounting(facts: &TurnPhaseFacts) -> (i64, String, bool) {
    let pressure = pressure_with_real_floor(
        facts.rough_pressure_tokens,
        facts.last_real_prompt_tokens,
        facts.awaiting_real_usage_after_compression,
    );
    let label = billing_terminal_label(&facts.billing_summary, facts.billing_unverified);
    let wrapup = match facts.run_budget_seconds {
        Some(budget) if budget > 0.0 => {
            !facts.wrapup_injected
                && facts.elapsed_seconds >= WRAPUP_FRACTION * budget
                && facts.tool_tail_available
                && !facts.tool_tail_persisted
        }
        _ => false,
    };
    (pressure, label, wrapup)
}

/// Handoff / delegation transition of `_restore_user_after_reference_handoff` (:172) and
/// `_should_skip_model_call_for_reference_handoff` (:190). A restored ask is a NEW user row (never
/// a mutation of past context), so it remains cache-safe.
pub fn handoff_transition(facts: &TurnPhaseFacts) -> (bool, bool, &'static str, &'static str) {
    let restore = facts.user_message_restorable && !facts.user_message_already_last;
    let skip = facts.handoff_would_drive && !restore;
    let (action, reason) = if skip {
        ("break", "handoff_skips_model_call")
    } else if restore {
        ("continue", "user_ask_restored")
    } else {
        ("fallthrough", "no_handoff_transition")
    };
    (skip, restore, action, reason)
}

/// Compute every phase decision from the injected facts.
pub fn resolve_turn_phases(facts: &TurnPhaseFacts) -> TurnPhaseVerdict {
    let phase = TurnPhase::parse(&facts.phase);
    let recovery = if matches!(
        phase,
        TurnPhase::OverflowRecovery | TurnPhase::TruncationRecovery | TurnPhase::ApiError
    ) {
        recovery_ladder(facts)
    } else {
        RecoveryOutcome::default()
    };
    let error_class = classify_streamed_error(facts);
    let cancel = cancel_gate(facts);
    let (retry_action, wait_s, retry_count) = retry_verdict(facts, error_class, &recovery);
    let (pressure_tokens, billing_label, wrapup_injected) = usage_accounting(facts);
    let (skip_model_call, restore_user, handoff_action, handoff_reason) = handoff_transition(facts);
    let hooks = hook_order(facts, phase, error_class);
    let cache_break = phase == TurnPhase::Compression || recovery.step == "compress_retry";
    let rearm = should_rearm_compression_budget(
        facts.compression_attempts,
        facts.completed_compaction_pending,
        facts.prompt_tokens,
        facts.threshold_tokens,
    );

    let (action, reason) = if !phase.is_supported() {
        ("refuse", "unsupported_phase")
    } else {
        match phase {
            TurnPhase::ApiError => (retry_action, error_class.as_str()),
            TurnPhase::OverflowRecovery | TurnPhase::TruncationRecovery => {
                (recovery.action, recovery.step)
            }
            TurnPhase::HandoffTransition => (handoff_action, handoff_reason),
            TurnPhase::Cancellation => match cancel {
                CancelDecision::Redirect => ("break", "redirect_preserved"),
                CancelDecision::Abort => ("return", "hard_cancel"),
                CancelDecision::None => ("fallthrough", "no_interrupt"),
            },
            TurnPhase::Compression => ("break", "sanctioned_cache_break"),
            TurnPhase::UsageAccounting => ("continue", "usage_recorded"),
            TurnPhase::HookMiddleware => ("continue", "hooks_ordered"),
            _ => ("fallthrough", "phase_ok"),
        }
    };

    TurnPhaseVerdict {
        phase: phase.as_str(),
        supported: phase.is_supported(),
        action,
        reason,
        recovery_step: recovery.step,
        safe_output_cap: recovery.safe_output_cap,
        boosted_output_cap: recovery.boosted_output_cap,
        compression_attempts: recovery.compression_attempts,
        compression_exhausted: recovery.exhausted,
        error_class: error_class.as_str(),
        retry_action,
        wait_s,
        retry_count,
        cancel: cancel.as_str(),
        hook_order: hooks,
        pressure_tokens,
        billing_label,
        wrapup_injected,
        skip_model_call,
        restore_user,
        cache_break,
        rearm_compression_budget: rearm,
        truncated_join: join_truncated_parts(&facts.truncated_parts),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> TurnPhaseFacts {
        TurnPhaseFacts::from_value(&serde_json::json!({}))
    }

    #[test]
    fn unknown_phase_fails_closed() {
        let mut input = facts();
        input.phase = "teleport_backwards".to_string();
        let verdict = resolve_turn_phases(&input);
        assert!(!verdict.supported);
        assert_eq!(verdict.phase, "unsupported");
        assert_eq!(verdict.action, "refuse");
        assert_eq!(verdict.reason, "unsupported_phase");
        assert!(!verdict.cache_break);
    }

    #[test]
    fn only_compression_breaks_the_cache() {
        for phase in ["preflight", "api_call", "usage_accounting", "finalize"] {
            let mut input = facts();
            input.phase = phase.to_string();
            assert!(!resolve_turn_phases(&input).cache_break, "{phase}");
        }
        let mut input = facts();
        input.phase = "compression".to_string();
        assert!(resolve_turn_phases(&input).cache_break);
    }

    #[test]
    fn output_cap_clamp_matches_python_formula() {
        // available 40000, old window 100000, request 70000 -> local 30000 wins -> 30000-64.
        assert_eq!(clamp_output_cap(40_000, 100_000, 70_000), 29_936);
        // local estimate non-positive -> provider budget minus margin.
        assert_eq!(clamp_output_cap(1_000, 100_000, 100_000), 936);
        assert_eq!(clamp_output_cap(10, 100, 200), 1);
    }

    #[test]
    fn boost_respects_provider_ceiling() {
        let mut input = facts();
        input.max_tokens = 4_096;
        input.retry_n = 1;
        assert_eq!(boosted_output_cap(&input), 8_192);
        input.requested_cap = Some(40_000);
        input.model_output_limit = Some(8_192);
        assert_eq!(boosted_output_cap(&input), 40_000);
    }

    #[test]
    fn cancel_gate_preserves_redirect() {
        let mut input = facts();
        assert_eq!(cancel_gate(&input), CancelDecision::None);
        input.interrupt_requested = true;
        assert_eq!(cancel_gate(&input), CancelDecision::Abort);
        input.preserve_redirect = true;
        assert_eq!(cancel_gate(&input), CancelDecision::Redirect);
    }

    #[test]
    fn real_floor_and_billing_label() {
        assert_eq!(pressure_with_real_floor(50, 100, false), 100);
        assert_eq!(pressure_with_real_floor(50, 100, true), 50);
        assert!(billing_terminal_label("429", true).contains("unverified"));
        assert!(billing_terminal_label("402", false).starts_with("Billing or credits exhausted"));
    }

    #[test]
    fn deterministic_ordering_of_hooks() {
        let input = facts();
        let order = hook_order(&input, TurnPhase::ApiError, ErrorClass::Retryable);
        let positions: Vec<usize> = [
            "classify_api_error",
            "api_request_error_hook",
            "interrupt_gate",
        ]
        .iter()
        .map(|name| order.iter().position(|item| item == name).unwrap())
        .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
