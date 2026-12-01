#![deny(warnings)]

// wire_recovery_ladders -- make the overflow / truncation / provider-error recovery
// ladders LIVE in the native turn.
//
// Today the decision cores are pure but INERT: `agent_loop::recover_from_overflow`,
// `agent_loop::recover_from_truncation`, `agent_loop::classify_overflow`,
// `agent_loop::classify_transient`, `agent_loop::boosted_output_cap`,
// `agent_loop::parse_context_limit_from_error`, `agent_loop::join_truncated_parts`
// (agent_loop.rs); `agent_loop::overflow_reason_for`, `agent_loop::is_output_cap_error`,
// `agent_loop::parse_available_output_tokens_from_error`; the `gateway_turn.rs`
// no-fabricated-success contract; and the hermes_core pure cores
// `autorecover_ladder::{ladder_wait_seconds, is_transient_reason, ...}` and
// `api_error_recovery::{retryable_client_reason, ...}`. Nothing in the native turn
// (`agent_loop::run_with_recovery` / `handle_transport_error`) consults the FULL ladder
// at runtime; `handle_transport_error` only runs overflow, never truncation-window or
// provider-error policy, and it sleeps nothing because it composes nothing.
//
// This module is the WIRE layer. `RecoveryRuntime` holds ONLY injected seams:
//   * a `Clock` (never `std::time::Instant::now`, no wall clock read inside `recover`),
//   * a `RetrySeam` (never `std::thread::sleep`; a host implements waiting, tests
//     inject a recorder and observe `wait(delay_ms)` with no sleeping),
//   * a `RecoveryPolicy` (retry bounds, compression bounds, thresholds, output caps).
// `recover(turn_input, error) -> RecoveryAction` composes the existing pure helpers
// above and returns ONE typed action. `apply_action` is the pub seam that pushes a
// chosen action back through the injected `RetrySeam`.
//
// --------------------------------------------------------------------------- //
// The three actions (closed vocabulary; never a fabricated summary / success)
// --------------------------------------------------------------------------- //
//   * Continue { retry_params } -- retry the SAME request, bounded; `RetryParams`
//     carries the backoff, the attempt bound, a `not_before_ms` scheduling instant
//     (clock-derived), an optional provider window adoption, an optional BOOSTED
//     output cap (`boosted_output_cap`), and `ephemeral_reasoning_off`. No sleeps.
//   * Compact { request }       -- request history compaction. The `Request` carries
//     the raw transcript + trigger + threshold + window + attempt bound. It NEVER
//     contains a summary and NEVER fabricates one; summarization is the host's
//     `CompactionEngine`, applied afterwards. No compaction client -> not this arm.
//   * Refuse { code }           -- terminal, typed refusal. `RefusalCode` is a closed
//     enum of static names. No provider text, no secret, no fabricated success.
//
// --------------------------------------------------------------------------- //
// Trigger / threshold / window / terminal (the ladder axes, composed not reinvented)
// --------------------------------------------------------------------------- //
//   * trigger   : `overflow_reason_for(status, msg)` -> payload_too_large /
//                 context_overflow; `is_output_cap_error`; truncation
//                 (finish_reason == "length"); transient kind; `classify_overflow`
//                 reason. `CompactTrigger` names which.
//   * threshold : `RecoveryPolicy::threshold_tokens` + `classify_overflow(.., threshold, ..)`
//                 + `max_compression_attempts` + retry `max_attempts`.
//   * window    : `TurnInput::context_limit` + `CompactionEngine::context_length`
//                 concept; provider-reported smaller window via
//                 `parse_context_limit_from_error` (adopt only when `< current`);
//                 context-limit pressure never fabricates room.
//   * terminal  : `OverflowDecision::Abort`, `RetryDecision::Abort`, hermes_core
//                 `RecoveryVerdict::Return`, `ApiErrorRecoveryVerdict::Return`, and
//                 UNCLASSIFIED -> `Refuse`. FAIL CLOSED.
//
// --------------------------------------------------------------------------- //
// Safety invariants
// --------------------------------------------------------------------------- //
//   * Never fabricate a summary or a success. `Continue`/`Compact` are REQUESTS to a
//     host; the runtime performs no model call, no compaction, no sleep, no I/O.
//   * No client -> `Refuse { NoClient }`. No compaction/summarizer client on an
//     overflow that needs compaction -> `Refuse { NoCompaction }`. (agent_loop's
//     `NoCompaction` / `llm_compaction_or_default` "no client, no summary, no
//     compaction" rule, restated at this seam.)
//   * Unclassified / unknown error kind -> `Refuse { Unclassified }`. Fail closed.
//   * No secret echo. The raw `error.message` is scanned by pure classifiers that
//     return closed verdicts / numbers; it is NEVER copied into any output field,
//     refusal, `RetryParams`, or `Request`. Refusal codes are static.
//   * No sleeps in `recover`. Backoff is REPORTED in `RetryParams::delay_ms` /
//     `not_before_ms`; actual waiting happens only in `apply_action` through the
//     injected `RetrySeam::wait`, which tests replace.
//
// --------------------------------------------------------------------------- //
// INERT until the parent adds `pub mod wire_recovery_ladders;` to lib.rs and calls
// `RecoveryRuntime::recover` + `apply_action` from the native turn. Nothing here
// runs at import time; no `std::thread::sleep`, no clock read outside injected
// `Clock`, no env/home/config/secret read, no network, no new dependency.

use serde_json::{Value, json};

use crate::agent_loop::{
    InjectedCooldown, NullSink, OverflowDecision, OverflowFacts, RetryDecision, TruncationInput,
    boosted_output_cap, classify_overflow, classify_transient, is_output_cap_error,
    overflow_reason_for, parse_available_output_tokens_from_error, parse_context_limit_from_error,
    recover_from_truncation,
};

// Re-exported pure helper so hosts composing through this wire layer keep the exact
// `agent_loop::join_truncated_parts` behavior (it is also applied inside
// `recover_from_truncation`, which `recover` calls on the truncation ladder).
pub use crate::agent_loop::join_truncated_parts;

// =========================================================================== //
// Injected seams
// =========================================================================== //

// Injected wall-clock seam. Recovery never reads the system clock; tests inject a
// fixed / manually-advanced time. All instants are milliseconds since an epoch the
// caller owns; the runtime never interprets them beyond `not_before_ms` arithmetic.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

// Injected retry seam. Recovery never sleeps. `wait(delay_ms)` is invoked at most
// once per applied `Continue`, with the already-computed backoff; a host implements
// real waiting (cancellable, jittered, Retry-After-aware), tests record and return.
// Returning early / not actually waiting is always safe: `recover` already decided.
pub trait RetrySeam {
    fn wait(&mut self, delay_ms: u64);
}

// =========================================================================== //
// Closed vocabularies
// =========================================================================== //

// Why recovery triggered. `Unclassified` is never upgraded silently except by an
// explicit pure classifier match; anything left is terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryErrorKind {
    // Overflow family (compaction / clamped retry ladder).
    ContextOverflow,
    PayloadTooLarge,
    OutputCap,
    // Truncation family (length-continuation / boosted-cap / rollback ladder).
    Truncation,
    TruncatedToolCall,
    // Transient provider family (bounded retry ladder).
    RateLimit,
    Overloaded,
    ServerError,
    Timeout,
    Connection,
    FormatError,
    ContentFilter,
    // Terminal provider family.
    Auth,
    Billing,
    InvalidRequest,
    ProviderTerminal,
    // Fail closed.
    Unclassified,
}

impl RecoveryErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContextOverflow => "context_overflow",
            Self::PayloadTooLarge => "payload_too_large",
            Self::OutputCap => "output_cap",
            Self::Truncation => "truncation",
            Self::TruncatedToolCall => "truncated_tool_call",
            Self::RateLimit => "rate_limit",
            Self::Overloaded => "overloaded",
            Self::ServerError => "server_error",
            Self::Timeout => "timeout",
            Self::Connection => "connection",
            Self::FormatError => "format_error",
            Self::ContentFilter => "content_filter",
            Self::Auth => "auth",
            Self::Billing => "billing",
            Self::InvalidRequest => "invalid_request",
            Self::ProviderTerminal => "provider_terminal",
            Self::Unclassified => "unclassified",
        }
    }

    // The kinds the transient ladder considers retryable. `Overloaded` rides the
    // server-error rung; context-overflow / payload-too-large / output-cap / truncation
    // are NOT transient here (they take their own ladders); terminal kinds never are.
    fn is_transient(self) -> bool {
        matches!(
            self,
            Self::RateLimit
                | Self::Overloaded
                | Self::ServerError
                | Self::Timeout
                | Self::Connection
                | Self::FormatError
                | Self::ContentFilter
        )
    }

    // The kinds that are always terminal regardless of budget.
    fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Auth | Self::Billing | Self::InvalidRequest | Self::ProviderTerminal
        )
    }

    // Canonical kind string handed to `classify_transient`. `Overloaded` maps onto
    // `server_error`, which that pure core marks retryable (overloaded IS transient;
    // `hermes_core::is_transient_reason("overloaded")` agrees). Returns None for
    // non-transient kinds so the caller never calls `classify_transient` on them.
    fn classify_transient_name(self) -> Option<&'static str> {
        match self {
            Self::RateLimit => Some("rate_limit"),
            Self::Overloaded => Some("server_error"),
            Self::ServerError => Some("server_error"),
            Self::Timeout => Some("timeout"),
            Self::Connection => Some("connection"),
            Self::FormatError => Some("format_error"),
            Self::ContentFilter => Some("content_filter"),
            _ => None,
        }
    }
}

// Structured error handed to `recover`. `message` is raw provider text; it is used
// ONLY by pure classifiers (`overflow_reason_for`, `is_output_cap_error`,
// `parse_context_limit_from_error`, `parse_available_output_tokens_from_error`,
// `hermes_core::is_transient_reason`, `retryable_client_reason`) that return closed
// verdicts / numbers. It is NEVER echoed into any output, and it is never a source
// of fabricated state. `retry_after_ms` is an already-parsed, positive provider
// Retry-After (ms); inject it, the runtime does not parse headers or read a clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryError {
    pub kind: RecoveryErrorKind,
    pub status: Option<i64>,
    pub message: String,
    pub retry_after_ms: Option<u64>,
}

impl RecoveryError {
    pub fn new(kind: RecoveryErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            status: None,
            message: message.into(),
            retry_after_ms: None,
        }
    }
}

// Which recovery rung a `Compact` request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactTrigger {
    ContextOverflow,
    PayloadTooLarge,
    PreflightPressure,
    TrimToolResults,
    OutputCap,
}

impl CompactTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContextOverflow => "context_overflow",
            Self::PayloadTooLarge => "payload_too_large",
            Self::PreflightPressure => "preflight_pressure",
            Self::TrimToolResults => "trim_tool_results",
            Self::OutputCap => "output_cap",
        }
    }
}

// Why a `Continue` retries. Closed; never a raw provider string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryReason {
    TruncatedOutput,
    TruncatedToolCall,
    OutputCap,
    RateLimit,
    Overloaded,
    ServerError,
    Timeout,
    Connection,
    FormatError,
    ContentFilter,
}

impl RetryReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TruncatedOutput => "truncated_output",
            Self::TruncatedToolCall => "truncated_tool_call",
            Self::OutputCap => "output_cap",
            Self::RateLimit => "rate_limit",
            Self::Overloaded => "overloaded",
            Self::ServerError => "server_error",
            Self::Timeout => "timeout",
            Self::Connection => "connection",
            Self::FormatError => "format_error",
            Self::ContentFilter => "content_filter",
        }
    }
}

// Typed terminal refusal. Closed; carries NO provider text, NO secret, NO summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    Unclassified,
    NoClient,
    NoCompaction,
    ContextOverflow,
    PayloadTooLarge,
    OutputCapExceeded,
    RetryBudgetExhausted,
    AutoRecoveryExhausted,
    TruncationUnrecoverable,
    TerminalProviderError,
}

impl RefusalCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unclassified => "unclassified",
            Self::NoClient => "no_client",
            Self::NoCompaction => "no_compaction",
            Self::ContextOverflow => "context_overflow",
            Self::PayloadTooLarge => "payload_too_large",
            Self::OutputCapExceeded => "output_cap_exceeded",
            Self::RetryBudgetExhausted => "retry_budget_exhausted",
            Self::AutoRecoveryExhausted => "auto_recovery_exhausted",
            Self::TruncationUnrecoverable => "truncation_unrecoverable",
            Self::TerminalProviderError => "terminal_provider_error",
        }
    }
}

// =========================================================================== //
// Action payloads
// =========================================================================== //

// Bounded retry parameters. `delay_ms` is computed (classify_transient backoff +
// provider Retry-After bounded by `hermes_core::ladder_wait_seconds`, capped at
// `RETRY_AFTER_CAP_S`); `not_before_ms` is `clock.now_ms() + delay_ms`. No sleep
// happens in `recover`; `apply_action` forwards `delay_ms` to `RetrySeam::wait`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryParams {
    pub reason: RetryReason,
    pub delay_ms: u64,
    pub not_before_ms: u64,
    pub attempt: u64,
    pub max_attempts: u64,
    pub max_output_tokens: Option<usize>,
    pub ephemeral_reasoning_off: bool,
    pub context_limit: Option<u64>,
}

// A request to compact history. Carries the raw transcript to reduce + the ladder
// axes; NEVER a summary. The host runs `CompactionEngine::compress`; if it has no
// compaction client the host must refuse, not fabricate. Field set mirrors what
// `recover_from_overflow` passes to `CompactionEngine::compress`.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub trigger: CompactTrigger,
    pub provider_reason: Option<&'static str>,
    pub approx_tokens: usize,
    pub context_limit: usize,
    pub provider_context_limit: Option<u64>,
    pub threshold_tokens: usize,
    pub attempt: u64,
    pub max_attempts: u64,
    pub can_trim_tool_results: bool,
    pub messages: Vec<Value>,
}

// The single typed outcome of `recover`. Exactly three arms; no fabricated success.
#[derive(Debug, Clone, PartialEq)]
pub enum RecoveryAction {
    Continue { retry_params: RetryParams },
    Compact { request: Request },
    Refuse { code: RefusalCode },
}

// =========================================================================== //
// Policy + per-turn input
// =========================================================================== //

// Static bounds. No secrets, no clients, no clock here -- those are injected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPolicy {
    pub max_retries: u64,
    pub base_delay_ms: u64,
    pub cooldown_secs: Option<u64>,
    pub fallback_available: bool,
    pub max_compression_attempts: u64,
    pub can_trim_tool_results: bool,
    pub compaction_available: bool,
    pub threshold_tokens: usize,
    pub max_output_tokens: usize,
    pub model_output_limit: Option<usize>,
    // hermes_core `auto_recovery_cycles` bound; 0 disables the post-exhaustion ladder.
    pub auto_recovery_cycles: u64,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: 1000,
            cooldown_secs: None,
            fallback_available: false,
            max_compression_attempts: 3,
            can_trim_tool_results: true,
            compaction_available: true,
            threshold_tokens: 0,
            max_output_tokens: 4096,
            model_output_limit: None,
            auto_recovery_cycles: 0,
        }
    }
}

// The per-turn facts `recover` reads. Everything is injected; nothing is read from
// env / config / disk / a client. `messages` are raw transcript rows (never mutated).
#[derive(Debug, Clone, PartialEq)]
pub struct TurnInput {
    pub messages: Vec<Value>,
    pub model: String,
    pub session_id: String,
    pub base_url: String,
    pub client_available: bool,
    pub compaction_available: bool,
    pub context_limit: usize,
    pub threshold_tokens: Option<usize>,
    pub request_tokens: usize,
    pub approx_tokens: usize,
    pub max_output_tokens: usize,
    pub requested_output_cap: Option<usize>,
    pub model_output_limit: Option<usize>,
    pub has_tool_calls: bool,
    pub response_content: Option<String>,
    pub finish_reason: Option<String>,
    pub usage_prompt_tokens: Option<usize>,
    pub api_call_count: u64,
    pub attempt: u64,
    pub max_retries: Option<u64>,
    pub compression_attempts: u64,
    pub max_compression_attempts: Option<u64>,
    pub length_continue_retries: u64,
    pub truncated_tool_call_retries: u64,
    pub can_trim_tool_results: bool,
    pub truncated_response_parts: Vec<(String, bool)>,
    pub normalized_response_is_none: bool,
}

impl Default for TurnInput {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            model: String::new(),
            session_id: String::new(),
            base_url: String::new(),
            client_available: true,
            compaction_available: true,
            context_limit: 0,
            threshold_tokens: None,
            request_tokens: 0,
            approx_tokens: 0,
            max_output_tokens: 4096,
            requested_output_cap: None,
            model_output_limit: None,
            has_tool_calls: false,
            response_content: None,
            finish_reason: None,
            usage_prompt_tokens: None,
            api_call_count: 0,
            attempt: 0,
            max_retries: None,
            compression_attempts: 0,
            max_compression_attempts: None,
            length_continue_retries: 0,
            truncated_tool_call_retries: 0,
            can_trim_tool_results: true,
            truncated_response_parts: Vec::new(),
            normalized_response_is_none: false,
        }
    }
}

// =========================================================================== //
// apply_action outcome
// =========================================================================== //

// What `apply_action` did through the injected seam. Not a success/failure claim
// about the turn; just which seam was driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppliedRecovery {
    RetryScheduled { delay_ms: u64, applied_at_ms: u64 },
    CompactionRequested,
    Refused { code: RefusalCode },
}

// =========================================================================== //
// RecoveryRuntime
// =========================================================================== //

// Recovery engine. Holds ONLY injected seams (`clock`, `retry`) + a static policy.
// `recover` is pure decision-making; `apply_action` is the only place a seam fires.
pub struct RecoveryRuntime<C: Clock, R: RetrySeam> {
    clock: C,
    retry: R,
    policy: RecoveryPolicy,
}

impl<C: Clock, R: RetrySeam> RecoveryRuntime<C, R> {
    pub fn new(clock: C, retry: R, policy: RecoveryPolicy) -> Self {
        Self {
            clock,
            retry,
            policy,
        }
    }

    pub fn policy(&self) -> &RecoveryPolicy {
        &self.policy
    }

    pub fn clock(&self) -> &C {
        &self.clock
    }

    pub fn retry(&self) -> &R {
        &self.retry
    }

    // recover(turn_input, error) -> RecoveryAction.
    //
    // Order (fail closed):
    //   0. no model client -> Refuse(NoClient).
    //   1. classify `error` (explicit kind, else pure `overflow_reason_for` /
    //      `is_output_cap_error` upgrade; unknown -> Refuse(Unclassified)).
    //   2. overflow family -> `classify_overflow` (trigger/threshold/window/terminal)
    //      + `parse_context_limit_from_error` window adoption -> Compact or Refuse.
    //   3. output-cap -> clamped retry (`parse_available_output_tokens_from_error`)
    //      or Refuse(OutputCapExceeded); never compact (input already fits).
    //   4. truncation -> `recover_from_truncation` (which composes `join_truncated_parts`
    //      + `boosted_output_cap`) -> Continue (boosted cap / nudge / reasoning-off)
    //      or Refuse(TruncationUnrecoverable); never a fabricated partial.
    //   5. transient -> `classify_transient` bounded retry + `ladder_wait_seconds`
    //      provider-Retry-After folding + `retryable_client_reason`/`is_transient_reason`
    //      parity -> Continue; spent budget -> Refuse(RetryBudgetExhausted);
    //      `AutoRecoveryExhausted` when `auto_recovery_cycles` is spent.
    //   6. terminal kinds -> Refuse(TerminalProviderError).
    pub fn recover(&mut self, turn_input: &TurnInput, error: &RecoveryError) -> RecoveryAction {
        let now = self.clock.now_ms();

        // No model client -> refuse. Never fabricate a call or a success.
        if !turn_input.client_available {
            return RecoveryAction::Refuse {
                code: RefusalCode::NoClient,
            };
        }

        let kind = self.effective_kind(error);
        let error_lower = error.message.to_lowercase();

        if kind.is_terminal() {
            return RecoveryAction::Refuse {
                code: RefusalCode::TerminalProviderError,
            };
        }

        match kind {
            RecoveryErrorKind::PayloadTooLarge => self.recover_overflow(
                turn_input,
                &error_lower,
                error,
                CompactTrigger::PayloadTooLarge,
                Some("payload_too_large"),
            ),
            RecoveryErrorKind::ContextOverflow => self.recover_overflow(
                turn_input,
                &error_lower,
                error,
                CompactTrigger::ContextOverflow,
                Some("context_overflow"),
            ),
            RecoveryErrorKind::OutputCap => self.recover_output_cap(turn_input, &error_lower, now),
            RecoveryErrorKind::Truncation => self.recover_truncation(turn_input, error, false, now),
            RecoveryErrorKind::TruncatedToolCall => {
                self.recover_truncation(turn_input, error, true, now)
            }
            // Transient family handled by the bounded retry ladder.
            _ if kind.is_transient() => self.recover_transient(turn_input, error, kind, now),
            // Unclassified / anything not matched: FAIL CLOSED.
            _ => RecoveryAction::Refuse {
                code: RefusalCode::Unclassified,
            },
        }
    }

    // pub apply_action seam. Push a chosen `RecoveryAction` through the injected
    // `RetrySeam`. `Continue` -> `wait(delay_ms)` (no sleeping here; the seam owns
    // it) + `RetryScheduled`. `Compact` -> `CompactionRequested` (host runs
    // `CompactionEngine`; nothing fabricated). `Refuse` -> `Refused`. Uses the
    // injected `Clock` for `applied_at_ms`; performs no I/O.
    pub fn apply_action(&mut self, action: &RecoveryAction) -> AppliedRecovery {
        let applied_at_ms = self.clock.now_ms();
        match action {
            RecoveryAction::Continue { retry_params } => {
                self.retry.wait(retry_params.delay_ms);
                AppliedRecovery::RetryScheduled {
                    delay_ms: retry_params.delay_ms,
                    applied_at_ms,
                }
            }
            RecoveryAction::Compact { .. } => AppliedRecovery::CompactionRequested,
            RecoveryAction::Refuse { code } => AppliedRecovery::Refused { code: *code },
        }
    }

    // ---- classification --------------------------------------------------- //

    fn effective_kind(&self, error: &RecoveryError) -> RecoveryErrorKind {
        match error.kind {
            RecoveryErrorKind::Unclassified => {
                let lower = error.message.to_lowercase();
                // Upgrade unknown only via explicit pure classifiers; else fail closed.
                if let Some(reason) = overflow_reason_for(error.status, &error.message) {
                    match reason {
                        "payload_too_large" => RecoveryErrorKind::PayloadTooLarge,
                        _ => RecoveryErrorKind::ContextOverflow,
                    }
                } else if is_output_cap_error(&lower) {
                    RecoveryErrorKind::OutputCap
                } else {
                    RecoveryErrorKind::Unclassified
                }
            }
            kind => kind,
        }
    }

    // ---- overflow --------------------------------------------------------- //

    fn recover_overflow(
        &mut self,
        turn_input: &TurnInput,
        error_lower: &str,
        _error: &RecoveryError,
        trigger: CompactTrigger,
        provider_reason: Option<&'static str>,
    ) -> RecoveryAction {
        let payload_too_large = trigger == CompactTrigger::PayloadTooLarge;
        let max_compression_attempts = turn_input
            .max_compression_attempts
            .unwrap_or(self.policy.max_compression_attempts);
        let attempt = turn_input.compression_attempts;

        // No compaction client AND no trim rung -> cannot compact. Refuse; never
        // fabricate a summary. (agent_loop `NoCompaction` / `llm_compaction_or_default`.)
        let compaction_available =
            turn_input.compaction_available && self.policy.compaction_available;
        let can_trim = turn_input.can_trim_tool_results && self.policy.can_trim_tool_results;
        if !compaction_available && !can_trim {
            return RecoveryAction::Refuse {
                code: if payload_too_large {
                    RefusalCode::PayloadTooLarge
                } else {
                    RefusalCode::NoCompaction
                },
            };
        }

        // window: current context window; adopt a provider-reported SMALLER window.
        let raw_window = turn_input.context_limit;
        let provider_limit = parse_context_limit_from_error(error_lower);
        let provider_window = provider_limit
            .and_then(|l| usize::try_from(l).ok())
            .filter(|l| *l < raw_window);
        let window = provider_window.unwrap_or(raw_window);

        // estimated request pressure; a 413 means the request already exceeds the
        // server limit, so pressure is at least `window`.
        let mut estimated = turn_input.request_tokens.max(turn_input.approx_tokens);
        if payload_too_large && window > 0 {
            estimated = estimated.max(window);
        }
        let threshold = turn_input
            .threshold_tokens
            .unwrap_or(self.policy.threshold_tokens);

        let facts = OverflowFacts {
            compression_available: compaction_available,
            can_trim_tool_results: can_trim,
            fallback_available: self.policy.fallback_available,
            max_attempts: usize::try_from(max_compression_attempts).unwrap_or(usize::MAX),
        };

        // trigger / threshold / window / terminal from the existing pure core.
        let decision = classify_overflow(
            estimated,
            window,
            threshold,
            usize::try_from(attempt).unwrap_or(usize::MAX),
            &facts,
        );

        match decision {
            OverflowDecision::Compress { reason } => RecoveryAction::Compact {
                request: Request {
                    trigger,
                    provider_reason: static_provider_reason(provider_reason, &reason),
                    approx_tokens: estimated,
                    context_limit: window,
                    provider_context_limit: provider_limit,
                    threshold_tokens: threshold,
                    attempt,
                    max_attempts: max_compression_attempts,
                    can_trim_tool_results: can_trim,
                    messages: turn_input.messages.clone(),
                },
            },
            OverflowDecision::TrimToolResults => RecoveryAction::Compact {
                request: Request {
                    trigger: CompactTrigger::TrimToolResults,
                    provider_reason,
                    approx_tokens: estimated,
                    context_limit: window,
                    provider_context_limit: provider_limit,
                    threshold_tokens: threshold,
                    attempt,
                    max_attempts: max_compression_attempts,
                    can_trim_tool_results: true,
                    messages: turn_input.messages.clone(),
                },
            },
            OverflowDecision::Fallback { .. } | OverflowDecision::Abort { .. } => {
                // Compression budget spent / nothing to compact -> terminal.
                // No fallback in this vocabulary; no fabricated success.
                RecoveryAction::Refuse {
                    code: if payload_too_large {
                        RefusalCode::PayloadTooLarge
                    } else {
                        RefusalCode::ContextOverflow
                    },
                }
            }
        }
    }

    // ---- output cap ------------------------------------------------------- //

    fn recover_output_cap(
        &mut self,
        turn_input: &TurnInput,
        error_lower: &str,
        now: u64,
    ) -> RecoveryAction {
        // Output-cap error with a parseable allowed budget -> clamp and retry the
        // SAME request with a reduced output cap (NOT compaction; input already fits).
        // Unparseable -> fail fast (never death-loop on the same 400). agent_loop
        // `_recover_context_length` + `_clamp_output_cap`.
        let available = parse_available_output_tokens_from_error(error_lower);
        let Some(available_out) = available else {
            return RecoveryAction::Refuse {
                code: RefusalCode::OutputCapExceeded,
            };
        };

        let window = turn_input.context_limit;
        let request_input_estimate = turn_input.request_tokens;
        let available_out_i64 = i64::try_from(available_out).unwrap_or(i64::MAX);
        let local_available_out = window as i64 - request_input_estimate as i64;
        let safe_out = if local_available_out > 0 {
            std::cmp::max(
                1,
                std::cmp::min(available_out_i64, local_available_out) - 64,
            )
        } else {
            std::cmp::max(1, available_out_i64 - 64)
        };
        let mut max_output_tokens = usize::try_from(safe_out).unwrap_or(1);
        if let Some(limit) = turn_input
            .model_output_limit
            .or(self.policy.model_output_limit)
        {
            max_output_tokens = max_output_tokens.min(limit);
        }

        let attempt = turn_input.attempt;
        let max_attempts = turn_input.max_retries.unwrap_or(self.policy.max_retries);
        RecoveryAction::Continue {
            retry_params: RetryParams {
                reason: RetryReason::OutputCap,
                delay_ms: 0,
                not_before_ms: now,
                attempt: attempt + 1,
                max_attempts,
                max_output_tokens: Some(max_output_tokens),
                ephemeral_reasoning_off: false,
                context_limit: Some(window as u64),
            },
        }
    }

    // ---- truncation ------------------------------------------------------- //

    fn recover_truncation(
        &mut self,
        turn_input: &TurnInput,
        _error: &RecoveryError,
        truncated_tool_call: bool,
        now: u64,
    ) -> RecoveryAction {
        let max_tokens = turn_input
            .max_output_tokens
            .max(self.policy.max_output_tokens.max(1));
        let model_output_limit = turn_input
            .model_output_limit
            .or(self.policy.model_output_limit);
        let requested = turn_input.requested_output_cap;

        let truncated_parts_json: Vec<Value> = turn_input
            .truncated_response_parts
            .iter()
            .map(|(text, stub)| json!([text, stub]))
            .collect();

        let input = TruncationInput {
            response_content: turn_input.response_content.clone(),
            has_tool_calls: turn_input.has_tool_calls || truncated_tool_call,
            response_id: String::new(),
            finish_reason: turn_input
                .finish_reason
                .clone()
                .unwrap_or_else(|| "length".to_string()),
            usage_prompt_tokens: turn_input.usage_prompt_tokens,
            context_length: turn_input.context_limit,
            api_mode: "chat_completions".to_string(),
            length_continue_retries: i64::try_from(turn_input.length_continue_retries)
                .unwrap_or(i64::MAX),
            truncated_response_parts: truncated_parts_json,
            truncated_tool_call_retries: i64::try_from(turn_input.truncated_tool_call_retries)
                .unwrap_or(i64::MAX),
            api_kwargs: json!({ "max_tokens": max_tokens }),
            messages: turn_input.messages.clone(),
            max_tokens,
            api_call_count: i64::try_from(turn_input.api_call_count).unwrap_or(i64::MAX),
            normalized_response_is_none: turn_input.normalized_response_is_none,
        };

        // The existing pure truncation ladder. `NullSink` discards phase chatter;
        // no side effect escapes. It composes `join_truncated_parts` +
        // `boosted_output_cap` internally.
        let mut sink = NullSink;
        let verdict = recover_from_truncation(&input, &mut sink);

        let attempt = turn_input.attempt;
        let max_attempts = turn_input.max_retries.unwrap_or(self.policy.max_retries);

        match verdict.action.as_str() {
            // nudge + append fragment -> retry.
            "break" => RecoveryAction::Continue {
                retry_params: RetryParams {
                    reason: RetryReason::TruncatedOutput,
                    delay_ms: 0,
                    not_before_ms: now,
                    attempt: attempt + 1,
                    max_attempts,
                    max_output_tokens: verdict.ephemeral_max_output_tokens,
                    ephemeral_reasoning_off: verdict.ephemeral_reasoning_off,
                    context_limit: None,
                },
            },
            // truncated tool call -> retry SAME call with BOOSTED output cap.
            "continue" => {
                let n = if truncated_tool_call {
                    i64::try_from(turn_input.truncated_tool_call_retries + 1).unwrap_or(1)
                } else {
                    i64::try_from(attempt + 1).unwrap_or(1)
                };
                let boosted =
                    boosted_output_cap(requested, n, None, max_tokens, model_output_limit);
                RecoveryAction::Continue {
                    retry_params: RetryParams {
                        reason: if truncated_tool_call {
                            RetryReason::TruncatedToolCall
                        } else {
                            RetryReason::TruncatedOutput
                        },
                        delay_ms: 0,
                        not_before_ms: now,
                        attempt: attempt + 1,
                        max_attempts,
                        max_output_tokens: verdict.ephemeral_max_output_tokens.or(Some(boosted)),
                        ephemeral_reasoning_off: verdict.ephemeral_reasoning_off,
                        context_limit: None,
                    },
                }
            }
            // terminal truncation (repetition / thinking-exhausted / rollback /
            // window-filled / cannot-recover). NEVER a fabricated partial success.
            _ => RecoveryAction::Refuse {
                code: RefusalCode::TruncationUnrecoverable,
            },
        }
    }

    // ---- transient provider error ---------------------------------------- //

    fn recover_transient(
        &mut self,
        turn_input: &TurnInput,
        error: &RecoveryError,
        kind: RecoveryErrorKind,
        now: u64,
    ) -> RecoveryAction {
        let attempt = turn_input.attempt;
        let max_attempts = turn_input.max_retries.unwrap_or(self.policy.max_retries);

        // Bounded. `classify_transient` also enforces this; check explicitly so a
        // spent budget refuses BEFORE composing anything. No retry past `max_attempts`.
        if attempt >= max_attempts {
            // hermes_core post-exhaustion auto-recovery ladder, if configured + eligible.
            if let Some(action) = self.auto_recovery(turn_input, error, kind, now) {
                return action;
            }
            return RecoveryAction::Refuse {
                code: RefusalCode::RetryBudgetExhausted,
            };
        }

        let kind_name = kind.classify_transient_name().unwrap_or("unknown");
        let cooldown = InjectedCooldown {
            cooldown_secs: self.policy.cooldown_secs,
            fallback_available: false, // no fallback in this vocabulary; never fabricate
            base_delay_ms: self.policy.base_delay_ms,
        };

        // Compose the existing pure `classify_transient`. We pre-bounded `attempt`, and
        // `kind_name` is a retryable kind, so this yields `Retry`. Defensive: if it
        // does not, refuse rather than fabricate a retry. Fail closed.
        let mut delay_ms = match classify_transient(
            kind_name,
            usize::try_from(attempt).unwrap_or(usize::MAX),
            usize::try_from(max_attempts).unwrap_or(usize::MAX),
            &cooldown,
        ) {
            RetryDecision::Retry { delay_ms, .. } => delay_ms,
            _ => {
                return RecoveryAction::Refuse {
                    code: RefusalCode::RetryBudgetExhausted,
                };
            }
        };

        // Provider Retry-After wins, bounded, via hermes_core `ladder_wait_seconds`
        // (`RETRY_AFTER_CAP_S` cap). `retry_after_ms` is injected + positive.
        if let Some(retry_after_ms) = error.retry_after_ms.filter(|ms| *ms > 0) {
            let retry_after_secs = retry_after_ms as f64 / 1000.0;
            let cycle = i64::try_from(attempt + 1).unwrap_or(i64::MAX);
            let wait =
                hermes_core::autorecover_ladder::ladder_wait_seconds(cycle, Some(retry_after_secs));
            // Provider Retry-After (bounded by the ladder cap) overrides backoff.
            delay_ms = wait.seconds.mul_add(1000.0, 0.0).max(0.0) as u64;
        }

        RecoveryAction::Continue {
            retry_params: RetryParams {
                reason: retry_reason_for(kind),
                delay_ms,
                not_before_ms: now.saturating_add(delay_ms),
                attempt: attempt + 1,
                max_attempts,
                max_output_tokens: None,
                ephemeral_reasoning_off: false,
                context_limit: None,
            },
        }
    }

    // hermes_core `auto_recover_after_exhaustion` pure core, restated at this seam:
    // post-exhaustion bounded ladder. Only for transient kinds; only when
    // `auto_recovery_cycles > 0`; `used >= total` -> not eligible. We never inject a
    // `streamed_has_content` (no answer streamed in this decision); never `interrupted`
    // / `redirect_pending` here. Returns Continue when eligible, else None (terminal).
    fn auto_recovery(
        &mut self,
        turn_input: &TurnInput,
        error: &RecoveryError,
        kind: RecoveryErrorKind,
        now: u64,
    ) -> Option<RecoveryAction> {
        let total = self.policy.auto_recovery_cycles;
        if total == 0 {
            return None;
        }
        let classified_reason = match kind {
            RecoveryErrorKind::Timeout => "timeout",
            RecoveryErrorKind::Overloaded => "overloaded",
            RecoveryErrorKind::ServerError => "server_error",
            // hermes_core `is_transient_reason` only admits timeout/overloaded/server_error.
            _ => return None,
        };
        // `is_transient_reason` parity (also covers `retryable_client_reason` kinds that
        // are transient provider errors but not ladder-eligible; only the three enter).
        if !hermes_core::autorecover_ladder::is_transient_reason(classified_reason) {
            return None;
        }
        // Context-overflow verdicts never enter; `retryable_client_reason` is consulted
        // for parity with api_error_recovery but ladder eligibility is stricter.
        let _ = hermes_core::api_error_recovery::retryable_client_reason(classified_reason);

        let cycles_used = turn_input
            .attempt
            .saturating_sub(turn_input.max_retries.unwrap_or(self.policy.max_retries));
        let total_i64 = i64::try_from(total).unwrap_or(i64::MAX);
        let used_i64 = i64::try_from(cycles_used).unwrap_or(i64::MAX);
        if used_i64 >= total_i64 {
            return Some(RecoveryAction::Refuse {
                code: RefusalCode::AutoRecoveryExhausted,
            });
        }

        let facts = hermes_core::autorecover_ladder::RecoveryFacts {
            configured_cycles: total_i64,
            cycles_used: used_i64,
            classified_reason: classified_reason.to_string(),
            streamed_has_content: false,
            retry_after: error.retry_after_ms.map(|ms| ms as f64 / 1000.0),
            platform: String::new(),
            interrupted: false,
            redirect_pending: false,
        };
        let decision = hermes_core::autorecover_ladder::auto_recover_decision(&facts);
        match decision.verdict {
            hermes_core::autorecover_ladder::RecoveryVerdict::Continue => {
                let delay_ms = decision
                    .wait
                    .map(|w| w.seconds.mul_add(1000.0, 0.0).max(0.0) as u64)
                    .unwrap_or(0);
                Some(RecoveryAction::Continue {
                    retry_params: RetryParams {
                        reason: retry_reason_for(kind),
                        delay_ms,
                        not_before_ms: now.saturating_add(delay_ms),
                        attempt: turn_input.attempt + 1,
                        max_attempts: turn_input.max_retries.unwrap_or(self.policy.max_retries)
                            + total,
                        max_output_tokens: None,
                        ephemeral_reasoning_off: false,
                        context_limit: None,
                    },
                })
            }
            _ => Some(RecoveryAction::Refuse {
                code: RefusalCode::AutoRecoveryExhausted,
            }),
        }
    }
}

// =========================================================================== //
// Free helpers
// =========================================================================== //

// Standalone `apply_action` seam (mirrors `RecoveryRuntime::apply_action` for hosts
// that manage the `RetrySeam` themselves). `retry.wait` only; no sleeping; no I/O.
// `applied_at_ms` is 0 here because no clock is injected on this free form; use the
// method on `RecoveryRuntime` for a clock-stamped outcome. Fail closed on any action.
pub fn apply_action<R: RetrySeam + ?Sized>(
    retry: &mut R,
    action: &RecoveryAction,
) -> AppliedRecovery {
    match action {
        RecoveryAction::Continue { retry_params } => {
            retry.wait(retry_params.delay_ms);
            AppliedRecovery::RetryScheduled {
                delay_ms: retry_params.delay_ms,
                applied_at_ms: 0,
            }
        }
        RecoveryAction::Compact { .. } => AppliedRecovery::CompactionRequested,
        RecoveryAction::Refuse { code } => AppliedRecovery::Refused { code: *code },
    }
}

// `classify_overflow` `reason` is a closed &'static str from agent_loop; keep OUR
// provider tag instead. Never returns provider text.
fn static_provider_reason(
    provider_reason: Option<&'static str>,
    _reason: &str,
) -> Option<&'static str> {
    provider_reason
}

fn retry_reason_for(kind: RecoveryErrorKind) -> RetryReason {
    match kind {
        RecoveryErrorKind::RateLimit => RetryReason::RateLimit,
        RecoveryErrorKind::Overloaded => RetryReason::Overloaded,
        RecoveryErrorKind::ServerError => RetryReason::ServerError,
        RecoveryErrorKind::Timeout => RetryReason::Timeout,
        RecoveryErrorKind::Connection => RetryReason::Connection,
        RecoveryErrorKind::FormatError => RetryReason::FormatError,
        RecoveryErrorKind::ContentFilter => RetryReason::ContentFilter,
        // Non-transient kinds never reach here; keep total match, fail to a generic.
        _ => RetryReason::ServerError,
    }
}

// =========================================================================== //
// Unit tests (all inputs injected; NO sleeping; injected clock; no secrets out)
// =========================================================================== //

#[cfg(test)]
mod tests {
    use super::*;

    // Injected fixed clock. No wall-clock read.
    struct FixedClock(u64);
    impl Clock for FixedClock {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    // Injected retry seam that RECORDS waits. No sleeping; `wait` is a no-op that logs.
    #[derive(Default)]
    struct RecordingRetry {
        waits: Vec<u64>,
    }
    impl RetrySeam for RecordingRetry {
        fn wait(&mut self, delay_ms: u64) {
            self.waits.push(delay_ms);
        }
    }

    fn runtime() -> RecoveryRuntime<FixedClock, RecordingRetry> {
        RecoveryRuntime::new(
            FixedClock(1_000),
            RecordingRetry::default(),
            RecoveryPolicy::default(),
        )
    }

    fn overflow_input() -> TurnInput {
        TurnInput {
            // request pressure at/over the window -> context overflow trigger.
            context_limit: 8192,
            request_tokens: 9000,
            approx_tokens: 9000,
            max_output_tokens: 1024,
            messages: vec![json!({"role": "user", "content": "hi"})],
            // summarization rung, not the trim rung, for the overflow->compact assertions
            can_trim_tool_results: false,
            ..TurnInput::default()
        }
    }

    // 1. overflow -> compact (not a fabricated summary; raw transcript + ladder axes).
    #[test]
    fn overflow_to_compact() {
        let mut rt = runtime();
        let err = RecoveryError::new(
            RecoveryErrorKind::ContextOverflow,
            "context length exceeded",
        );
        let action = rt.recover(&overflow_input(), &err);
        match action {
            RecoveryAction::Compact { request } => {
                assert_eq!(request.trigger, CompactTrigger::ContextOverflow);
                assert!(request.context_limit >= 1);
                assert!(request.max_attempts >= 1);
                // raw transcript is passed through; NO summary is fabricated.
                assert_eq!(request.messages.len(), 1);
            }
            other => panic!("expected Compact, got {other:?}"),
        }
    }

    // 1b. provider-reported smaller window is adopted for the Compact request.
    #[test]
    fn overflow_adopts_provider_window() {
        let mut rt = runtime();
        let input = overflow_input();
        let err = RecoveryError::new(
            RecoveryErrorKind::ContextOverflow,
            "maximum context length is 4096 tokens; reduce the length",
        );
        match rt.recover(&input, &err) {
            RecoveryAction::Compact { request } => {
                assert_eq!(request.provider_context_limit, Some(4096));
                assert_eq!(request.context_limit, 4096);
            }
            other => panic!("expected Compact, got {other:?}"),
        }
    }

    // 2. truncation -> retry + boosted output cap.
    #[test]
    fn truncation_to_retry_with_boosted_cap() {
        let mut rt = runtime();
        let input = TurnInput {
            has_tool_calls: true,
            max_output_tokens: 4096,
            requested_output_cap: Some(4096),
            finish_reason: Some("length".to_string()),
            response_content: Some("partial tool arguments".to_string()),
            truncated_tool_call_retries: 0,
            ..TurnInput::default()
        };
        let err = RecoveryError::new(RecoveryErrorKind::TruncatedToolCall, "truncated");
        match rt.recover(&input, &err) {
            RecoveryAction::Continue { retry_params } => {
                assert_eq!(retry_params.reason, RetryReason::TruncatedToolCall);
                let boosted = retry_params.max_output_tokens.expect("boosted cap present");
                // boosted_output_cap doubles the base (n=1) and never goes below the failed cap.
                assert!(boosted >= 4096, "boosted {boosted}");
                assert!(retry_params.attempt >= 1);
            }
            other => panic!("expected Continue + boosted cap, got {other:?}"),
        }
    }

    // 2b. text truncation -> continuation retry (nudge), never a fabricated partial.
    #[test]
    fn text_truncation_continues() {
        let mut rt = runtime();
        let input = TurnInput {
            has_tool_calls: false,
            response_content: Some("partial answer".to_string()),
            finish_reason: Some("length".to_string()),
            messages: vec![json!({"role": "user", "content": "go"})],
            ..TurnInput::default()
        };
        let err = RecoveryError::new(RecoveryErrorKind::Truncation, "length");
        match rt.recover(&input, &err) {
            RecoveryAction::Continue { retry_params } => {
                assert_eq!(retry_params.reason, RetryReason::TruncatedOutput);
            }
            other => panic!("expected Continue, got {other:?}"),
        }
    }

    // 3. transient -> bounded retry (no sleep; bounded attempts; no unbounded loop).
    #[test]
    fn transient_to_bounded_retry() {
        let mut rt = runtime();
        let input = TurnInput {
            attempt: 0,
            max_retries: Some(3),
            ..TurnInput::default()
        };
        let err = RecoveryError::new(RecoveryErrorKind::Timeout, "upstream timeout");
        // attempt 0 -> retry (1/3)
        match rt.recover(&input, &err) {
            RecoveryAction::Continue { retry_params } => {
                assert_eq!(retry_params.attempt, 1);
                assert_eq!(retry_params.max_attempts, 3);
                assert!(retry_params.not_before_ms >= retry_params.delay_ms);
            }
            other => panic!("expected Continue, got {other:?}"),
        }
        // attempt at the bound -> refuse (bounded; no infinite retry).
        let spent = TurnInput {
            attempt: 3,
            max_retries: Some(3),
            ..TurnInput::default()
        };
        match rt.recover(&spent, &err) {
            RecoveryAction::Refuse { code } => assert_eq!(code, RefusalCode::RetryBudgetExhausted),
            other => panic!("expected Refuse(RetryBudgetExhausted), got {other:?}"),
        }
    }

    // 3b. no sleeps in tests: recover does not sleep; apply_action drives injected seam.
    #[test]
    fn no_sleeps_apply_action_uses_injected_seam() {
        let mut rt = runtime();
        let input = TurnInput {
            attempt: 0,
            max_retries: Some(3),
            ..TurnInput::default()
        };
        let err = RecoveryError::new(RecoveryErrorKind::ServerError, "500");
        let action = rt.recover(&input, &err);
        let applied = rt.apply_action(&action);
        match applied {
            AppliedRecovery::RetryScheduled { delay_ms, .. } => {
                assert_eq!(delay_ms, action_delay_ms(&action));
            }
            other => panic!("expected RetryScheduled, got {other:?}"),
        }
    }

    fn action_delay_ms(action: &RecoveryAction) -> u64 {
        match action {
            RecoveryAction::Continue { retry_params } => retry_params.delay_ms,
            _ => 0,
        }
    }

    // No sleeps in tests: `apply_action` records on the injected seam, does not sleep.
    #[test]
    fn apply_action_records_injected_wait_without_sleeping() {
        let mut rt = runtime();
        let input = TurnInput {
            attempt: 0,
            max_retries: Some(3),
            ..TurnInput::default()
        };
        let err = RecoveryError::new(RecoveryErrorKind::ServerError, "500");
        let action = rt.recover(&input, &err);
        let _ = rt.apply_action(&action);
        // recover() recorded nothing on the retry seam; only apply_action drives it once.
        let recorded = rt.retry().waits.clone();
        assert_eq!(recorded, vec![action_delay_ms(&action)]);
    }

    // 4. terminal -> refuse (non-retryable kinds; never a fabricated success).
    #[test]
    fn terminal_to_refuse() {
        let mut rt = runtime();
        for kind in [
            RecoveryErrorKind::Auth,
            RecoveryErrorKind::Billing,
            RecoveryErrorKind::InvalidRequest,
            RecoveryErrorKind::ProviderTerminal,
        ] {
            let err = RecoveryError::new(kind, "nope");
            match rt.recover(&TurnInput::default(), &err) {
                RecoveryAction::Refuse { code } => {
                    assert_eq!(code, RefusalCode::TerminalProviderError)
                }
                other => panic!("expected Refuse(TerminalProviderError), got {other:?}"),
            }
        }
    }

    // 4b. fail closed on unclassified.
    #[test]
    fn unclassified_fails_closed() {
        let mut rt = runtime();
        let err = RecoveryError::new(
            RecoveryErrorKind::Unclassified,
            "some brand new provider error",
        );
        match rt.recover(&TurnInput::default(), &err) {
            RecoveryAction::Refuse { code } => assert_eq!(code, RefusalCode::Unclassified),
            other => panic!("expected Refuse(Unclassified), got {other:?}"),
        }
    }

    // 5. no-client-refusal: no model client -> refuse; no compaction client on
    //    overflow -> refuse; never fabricate a call/summary.
    #[test]
    fn no_client_refusal() {
        let mut rt = runtime();
        // no model client at all
        let no_client = TurnInput {
            client_available: false,
            ..overflow_input()
        };
        let err = RecoveryError::new(
            RecoveryErrorKind::ContextOverflow,
            "context length exceeded",
        );
        match rt.recover(&no_client, &err) {
            RecoveryAction::Refuse { code } => assert_eq!(code, RefusalCode::NoClient),
            other => panic!("expected Refuse(NoClient), got {other:?}"),
        }
        // model client present but NO compaction/summarizer client and no trim rung.
        let no_compaction = TurnInput {
            compaction_available: false,
            can_trim_tool_results: false,
            ..overflow_input()
        };
        let mut rt2 = RecoveryRuntime::new(
            FixedClock(1_000),
            RecordingRetry::default(),
            RecoveryPolicy {
                compaction_available: false,
                can_trim_tool_results: false,
                ..RecoveryPolicy::default()
            },
        );
        match rt2.recover(&no_compaction, &err) {
            RecoveryAction::Refuse { .. } => {}
            other => panic!("expected Refuse (no compaction client), got {other:?}"),
        }
    }

    // 6. no-secret-error: a secret in provider error text never appears in any output.
    #[test]
    fn no_secret_error() {
        let secret = "sk-LIVE-SUPERSECRET-abc123XYZ";
        let messages = vec![json!({"role": "user", "content": "do not leak"})];
        let cases = [
            RecoveryError::new(
                RecoveryErrorKind::ContextOverflow,
                format!("context length exceeded; auth {secret}"),
            ),
            RecoveryError::new(
                RecoveryErrorKind::RateLimit,
                format!("429 slow down {secret}"),
            ),
            RecoveryError::new(RecoveryErrorKind::Timeout, format!("timeout {secret}")),
            RecoveryError::new(RecoveryErrorKind::Auth, format!("bad key {secret}")),
            RecoveryError::new(RecoveryErrorKind::Unclassified, format!("weird {secret}")),
            RecoveryError::new(
                RecoveryErrorKind::OutputCap,
                format!("max_tokens too large {secret}; allowed 1000"),
            ),
        ];
        for err in cases {
            let mut rt = runtime();
            let action = rt.recover(&overflow_input_with_messages(messages.clone()), &err);
            let rendered = format!("{action:?}");
            assert!(!rendered.contains(secret), "secret leaked in {rendered}");
            // applied output likewise carries no secret.
            let applied = rt.apply_action(&action);
            assert!(!format!("{applied:?}").contains(secret));
        }
    }

    fn overflow_input_with_messages(messages: Vec<Value>) -> TurnInput {
        TurnInput {
            messages,
            ..overflow_input()
        }
    }
}
