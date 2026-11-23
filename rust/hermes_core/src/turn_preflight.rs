//! Pure pre-API / post-tool preflight gate decisions over injected facts — the CPU-bound
//! decision core of `agent/turn_preflight.py` and `agent/turn_preflight_gate.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`run_preflight_gate_decision`] — the full guard chain of `run_preflight_gate`
//!   (`agent/turn_preflight_gate.py:20-102`) combined with `run_preflight_compression`
//!   (`agent/turn_preflight.py:57-226`). It selects the loop action (`"fallthrough"` /
//!   `"continue"` / `"break"` / `"return"`) and rebinds the observable loop locals exactly as
//!   the Python `PreflightGateVerdict` does.
//! * [`provider_overflow_preflight`] — the provider-overflow re-check arming
//!   (`turn_preflight_gate.py:64-71`).
//! * [`insufficient_progress_block`] — the insufficient-progress blocker
//!   (`turn_preflight_gate.py:74-89`), using the already-ported
//!   [`crate::context_compaction::compression_warrants_another_preflight_pass`].
//! * [`compression_gate_open`] — the big compression-gate conjunction
//!   (`turn_preflight.py:97-104`).
//! * [`compress_after_tool_results_decision`] — the post-tool compression decision
//!   (`turn_preflight.py:245-381`); [`post_tool_real_tokens`] is its pressure-source ladder
//!   (`turn_preflight.py:283-296`).
//! * [`proactive_prune_commits`] — the commit gate of `_proactive_tool_result_prune`
//!   (`turn_preflight.py:384-418`).
//! * [`blocked_compress_reason_for_preflight`] / [`blocked_compress_reason_for_post_tool`] —
//!   the two call sites of the real pure helper `_blocked_compress_reason`
//!   (`agent/turn_context_compaction.py:67-86`), with and without `attempts_spent`.
//!
//! # Purity contract
//!
//! No clock, environment, filesystem, config, network or LLM read. The compressor answers
//! (`should_compress`, cooldown, grown window, lock/timeout flags), the Ollama runtime error,
//! the anchored token counts and the prune engine result all enter as injected facts. Deterministic
//! inputs give deterministic outputs; fixtures were recorded by
//! `migration/gen_turn_preflight_fixtures.py`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! There is no Python helper named `run_preflight_gate_decision`, `compression_gate_open` or
//! `compress_after_tool_results_decision`: each is the pure slice of a real side-effecting
//! function's body, inlined here with the same rules and source citations rather than inventing a
//! new rule. Side effects (message append, status emission, session persist, `_compress_context`,
//! lock, `_reanchor`, `publish_prune`, dedup-cache reset, status warnings, budget refund call) are
//! represented only by the decision fields that observe them (action, rebound counts, flags,
//! block reason, `messages_changed`). The returned result *dicts* of `_compression_deferred_result`
//! / `_provider_overflow_exhausted_result` are side-effect products; only `has_result` and the
//! branch `result_reason` are reconstructed.

use serde_json::Value;

/// The real `action` vocabulary of `PreflightGateVerdict.action`
/// (`turn_preflight.py:33-38`): make the call, re-enter the loop after a refund, leave the
/// loop with a terminal `final_response`, or return the turn's result dict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightAction {
    Fallthrough,
    Continue,
    Break,
    Return,
}

impl PreflightAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fallthrough => "fallthrough",
            Self::Continue => "continue",
            Self::Break => "break",
            Self::Return => "return",
        }
    }
}

/// The observable rebinding of `PreflightGateVerdict` (`turn_preflight.py:31-54`) plus the
/// warning/result bookkeeping of the guarded branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightVerdict {
    pub action: PreflightAction,
    /// `pending_moa_prepared_request` (`:42`, `:114-115`, `:168-169`).
    pub pending_moa_prepared_request: bool,
    pub api_call_count: i64,
    pub compression_attempts: i64,
    pub final_response: String,
    pub failed: bool,
    pub _turn_exit_reason: String,
    pub _compression_timeout_exhausted: bool,
    pub _preflight_compression_blocked: bool,
    pub _provider_overflow_recovery_pending: bool,
    /// `None` at gate entry (`turn_preflight_gate.py:43`); re-armed only by a compression pass
    /// (`turn_preflight.py:146`) and cleared on a lock/transient skip (`:167`).
    pub _last_preflight_pressure: Option<i64>,
    /// Whether a terminal result dict was produced (`:197`, `:203`, `:225`).
    pub has_result: bool,
    /// Which terminal branch produced it: `""`, `"transient_block"` (`:197-199`) or
    /// `"exhausted"` (`:203`, `:225`).
    pub result_reason: String,
    /// Deduped blocked-compression warning reason (`:204-212`), if any.
    pub blocked_compress_reason: Option<String>,
    /// Uncompressed-session overflow warning fired (`:213-220`).
    pub uncompressed_overflow_warn: bool,
}

/// Observable outcome of `compress_after_tool_results` (`turn_preflight.py:229-243`, `:245-381`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostToolVerdict {
    /// A reference-only handoff would be the sole active user turn: stop without another call.
    pub end_turn: bool,
    pub compression_attempts: i64,
    pub final_response: String,
    pub turn_exit_reason: String,
    pub current_turn_user_idx: i64,
    /// A compaction or a committed proactive prune rebuilt `messages`.
    pub messages_changed: bool,
    pub blocked_compress_reason: Option<String>,
    /// The `_real_tokens` pressure figure selected at `:283-296`.
    pub real_tokens: i64,
}

/// Every read the preflight decisions make, injected as literal facts. No derived state is
/// recomputed; see each field's citation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightFacts {
    // ---- run_preflight_gate (turn_preflight_gate.py) ----
    /// `_ollama_context_limit_error(agent, request_pressure_tokens)` (`:46`); empty = falsy.
    pub ollama_runtime_context_error: String,
    pub request_pressure_tokens: i64,
    /// `int(getattr(_compressor, "threshold_tokens", 0) or 0)` (`:64`).
    pub preflight_threshold: i64,
    pub provider_overflow_recovery_pending: bool,
    /// `_last_preflight_pressure` argument (`:75`); `None` = no previous pass this turn.
    pub last_preflight_pressure: Option<i64>,
    pub pending_moa_prepared_request: bool,

    // ---- run_preflight_compression eligibility + main gate ----
    pub compression_enabled: bool,
    /// `len(v.messages)` (`:87`).
    pub message_count: usize,
    pub compression_attempts: i64,
    pub max_compression_attempts: i64,
    pub review_fork_first_request_pending: bool,
    pub preflight_compression_blocked: bool,
    /// Resolved `defer_preflight(request_pressure_tokens)` (`:101`); the anchored variant is the
    /// constant-false lambda (`:95-98`).
    pub defer_preflight: bool,
    /// Truthiness of `get_active_compression_failure_cooldown()` (`:94-96`).
    pub compression_cooldown: bool,
    /// `compressor.should_compress(request_pressure_tokens)` (`:103`).
    pub should_compress: bool,

    // ---- run_preflight_compression branches ----
    pub grown_window: bool,
    pub moa_prepared_request: bool,
    pub compression_timed_out: bool,
    /// `v.messages is _pre_api_input` (`:161`) / `messages is _post_tool_input` (`:319`).
    pub messages_unchanged: bool,
    pub lock_skipped: bool,
    pub transient_blocked: bool,
    pub handoff_not_actionable: bool,
    pub final_response: String,
    pub api_call_count: i64,
    pub compression_timeout_final_response: String,
    pub handoff_skip_final_response: String,

    // ---- `_blocked_compress_reason` engine answer (turn_context_compaction.py:67-86) ----
    pub blocked_info_callable: bool,
    pub blocked_info_raises: bool,
    pub blocked_should_now: bool,
    pub blocked_reason: Option<String>,

    // ---- uncompressed-session overflow guard (turn_preflight.py:213-220) ----
    pub uncompressed_context_length: Option<i64>,

    // ---- compress_after_tool_results (turn_preflight.py:245-381) ----
    pub awaiting_real_usage_after_compression: bool,
    pub anchored_tokens: Option<i64>,
    pub last_prompt_tokens: i64,
    pub rough_tokens: i64,
    pub post_tool_should_compress: bool,
    pub post_tool_handoff_not_actionable: bool,
    pub current_turn_user_idx: i64,
    pub reanchored_user_idx: i64,

    // ---- _proactive_tool_result_prune (turn_preflight.py:384-418) ----
    pub checkpoint_required: bool,
    pub prune_callable: bool,
    pub prune_raises: bool,
    pub pruned_n: i64,
    pub pruned_is_new: bool,
}

impl PreflightFacts {
    /// Build from an injected JSON value with Python-equivalent defaults. Missing keys never
    /// panic.
    pub fn from_value(value: &Value) -> Self {
        Self {
            ollama_runtime_context_error: field_str(value, "ollama_runtime_context_error"),
            request_pressure_tokens: field_i64(value, "request_pressure_tokens", 0),
            preflight_threshold: field_i64(value, "preflight_threshold", 0),
            provider_overflow_recovery_pending: field_bool(
                value,
                "provider_overflow_recovery_pending",
                false,
            ),
            last_preflight_pressure: field_opt_i64(value, "last_preflight_pressure"),
            pending_moa_prepared_request: field_bool(value, "pending_moa_prepared_request", false),
            compression_enabled: field_bool(value, "compression_enabled", false),
            message_count: field_usize(value, "message_count", 0),
            compression_attempts: field_i64(value, "compression_attempts", 0),
            max_compression_attempts: field_i64(value, "max_compression_attempts", 0),
            review_fork_first_request_pending: field_bool(
                value,
                "review_fork_first_request_pending",
                false,
            ),
            preflight_compression_blocked: field_bool(
                value,
                "preflight_compression_blocked",
                false,
            ),
            defer_preflight: field_bool(value, "defer_preflight", false),
            compression_cooldown: field_bool(value, "compression_cooldown", false),
            should_compress: field_bool(value, "should_compress", false),
            grown_window: field_bool(value, "grown_window", false),
            moa_prepared_request: field_bool(value, "moa_prepared_request", false),
            compression_timed_out: field_bool(value, "compression_timed_out", false),
            messages_unchanged: field_bool(value, "messages_unchanged", false),
            lock_skipped: field_bool(value, "lock_skipped", false),
            transient_blocked: field_bool(value, "transient_blocked", false),
            handoff_not_actionable: field_bool(value, "handoff_not_actionable", false),
            final_response: field_str(value, "final_response"),
            api_call_count: field_i64(value, "api_call_count", 0),
            compression_timeout_final_response: field_str(
                value,
                "compression_timeout_final_response",
            ),
            handoff_skip_final_response: field_str(value, "handoff_skip_final_response"),
            blocked_info_callable: field_bool(value, "blocked_info_callable", false),
            blocked_info_raises: field_bool(value, "blocked_info_raises", false),
            blocked_should_now: field_bool(value, "blocked_should_now", false),
            blocked_reason: field_opt_str(value, "blocked_reason"),
            uncompressed_context_length: field_opt_i64(value, "uncompressed_context_length"),
            awaiting_real_usage_after_compression: field_bool(
                value,
                "awaiting_real_usage_after_compression",
                false,
            ),
            anchored_tokens: field_opt_i64(value, "anchored_tokens"),
            last_prompt_tokens: field_i64(value, "last_prompt_tokens", 0),
            rough_tokens: field_i64(value, "rough_tokens", 0),
            post_tool_should_compress: field_bool(value, "post_tool_should_compress", false),
            post_tool_handoff_not_actionable: field_bool(
                value,
                "post_tool_handoff_not_actionable",
                false,
            ),
            current_turn_user_idx: field_i64(value, "current_turn_user_idx", 0),
            reanchored_user_idx: field_i64(value, "reanchored_user_idx", 0),
            checkpoint_required: field_bool(value, "checkpoint_required", false),
            prune_callable: field_bool(value, "prune_callable", false),
            prune_raises: field_bool(value, "prune_raises", false),
            pruned_n: field_i64(value, "pruned_n", 0),
            pruned_is_new: field_bool(value, "pruned_is_new", false),
        }
    }
}

/// `provider_overflow_preflight` of `run_preflight_gate` (`turn_preflight_gate.py:64-67`): an
/// armed recovery only forces a preflight when the threshold is disabled or already crossed.
pub fn provider_overflow_preflight(facts: &PreflightFacts) -> bool {
    facts.provider_overflow_recovery_pending
        && (facts.preflight_threshold <= 0
            || facts.request_pressure_tokens >= facts.preflight_threshold)
}

/// `_compression_warrants_another_preflight_pass` guard of `run_preflight_gate`
/// (`turn_preflight_gate.py:74-89`): block proactive retries when a previous pass failed to cut
/// the fully assembled request by >5%.
pub fn insufficient_progress_block(facts: &PreflightFacts) -> bool {
    match facts.last_preflight_pressure {
        Some(last) => {
            facts.request_pressure_tokens >= facts.preflight_threshold
                && !crate::context_compaction::compression_warrants_another_preflight_pass(
                    last,
                    facts.request_pressure_tokens,
                    facts.preflight_threshold,
                )
        }
        None => false,
    }
}

/// `_eligible` of `run_preflight_compression` (`turn_preflight.py:85-89`).
fn compression_eligible(facts: &PreflightFacts) -> bool {
    facts.compression_enabled
        && facts.message_count > 1
        && facts.compression_attempts < facts.max_compression_attempts
}

/// The main guard conjunction of `run_preflight_compression` (`turn_preflight.py:97-104`). The
/// two rebound values (`preflight_compression_blocked`, `provider_overflow_preflight`) are passed
/// explicitly because the gate may arm/clear them before this call.
pub fn compression_gate_open(
    facts: &PreflightFacts,
    preflight_compression_blocked: bool,
    provider_overflow_preflight: bool,
) -> bool {
    compression_eligible(facts)
        && !facts.review_fork_first_request_pending
        && (!preflight_compression_blocked || provider_overflow_preflight)
        && (!facts.defer_preflight || provider_overflow_preflight)
        && !facts.compression_cooldown
        && facts.should_compress
}

/// The engine-answer rule of the real `_blocked_compress_reason`
/// (`turn_context_compaction.py:67-86`), shared by both call sites.
fn blocked_reason(facts: &PreflightFacts, attempts_spent: Option<i64>) -> Option<String> {
    if !facts.blocked_info_callable || facts.blocked_info_raises {
        return None;
    }
    if let Some(spent) = attempts_spent {
        let reason_empty = match facts.blocked_reason.as_deref() {
            None => true,
            Some(text) => text.is_empty(),
        };
        if facts.blocked_should_now && reason_empty {
            return Some(format!("attempts_exhausted:{spent}"));
        }
    }
    facts
        .blocked_reason
        .clone()
        .filter(|reason| !reason.is_empty())
}

/// `_blocked_compress_reason(compressor, request_pressure_tokens)` at
/// `turn_preflight.py:207` — no `attempts_spent` argument.
pub fn blocked_compress_reason_for_preflight(facts: &PreflightFacts) -> Option<String> {
    blocked_reason(facts, None)
}

/// `_blocked_compress_reason(_compressor, _real_tokens, attempts_spent=compression_attempts)`
/// at `turn_preflight.py:367-369`.
pub fn blocked_compress_reason_for_post_tool(facts: &PreflightFacts) -> Option<String> {
    blocked_reason(facts, Some(facts.compression_attempts))
}

/// The `_real_tokens` pressure-source ladder of `compress_after_tool_results`
/// (`turn_preflight.py:283-296`): anchored usage, else the provider's `prompt_tokens`, else the
/// `-1` post-compaction sentinel (zero), else the route-aware rough estimate.
pub fn post_tool_real_tokens(facts: &PreflightFacts) -> i64 {
    match facts.anchored_tokens {
        Some(tokens) => tokens,
        None if facts.last_prompt_tokens > 0 => facts.last_prompt_tokens,
        None if facts.last_prompt_tokens == -1 => 0,
        None => facts.rough_tokens,
    }
}

/// Pure commit gate of `_proactive_tool_result_prune` (`turn_preflight.py:394-418`): a new list
/// with a non-zero count is committed only when no checkpoint is required and the engine did not
/// raise. Any other path returns the same `messages` object (no-op).
pub fn proactive_prune_commits(facts: &PreflightFacts) -> bool {
    !facts.checkpoint_required
        && facts.prune_callable
        && !facts.prune_raises
        && facts.pruned_n > 0
        && facts.pruned_is_new
}

/// The full pre-API guard chain of `run_preflight_gate` (`turn_preflight_gate.py:20-102`) plus
/// `run_preflight_compression` (`turn_preflight.py:57-226`), as a pure decision.
pub fn run_preflight_gate_decision(facts: &PreflightFacts) -> PreflightVerdict {
    let mut verdict = PreflightVerdict {
        action: PreflightAction::Fallthrough,
        pending_moa_prepared_request: facts.pending_moa_prepared_request,
        api_call_count: facts.api_call_count,
        compression_attempts: facts.compression_attempts,
        final_response: facts.final_response.clone(),
        failed: false,
        _turn_exit_reason: String::new(),
        _compression_timeout_exhausted: false,
        // run_preflight_gate seeds v from the incoming flag (gate.py:42), then arms it on
        // insufficient progress (gate.py:83); compression never clears it.
        _preflight_compression_blocked: facts.preflight_compression_blocked,
        _provider_overflow_recovery_pending: facts.provider_overflow_recovery_pending,
        _last_preflight_pressure: None,
        has_result: false,
        result_reason: String::new(),
        blocked_compress_reason: None,
        uncompressed_overflow_warn: false,
    };

    // turn_preflight_gate.py:46-58 — Ollama runtime-context floor wins first.
    if !facts.ollama_runtime_context_error.is_empty() {
        verdict.final_response = facts.ollama_runtime_context_error.clone();
        verdict.failed = true;
        verdict._turn_exit_reason = "ollama_runtime_context_too_small".to_string();
        verdict.api_call_count = crate::context_compaction::refund_api_call(facts.api_call_count);
        verdict.action = PreflightAction::Break;
        return verdict;
    }

    // turn_preflight_gate.py:64-71 — arm or clear the provider-overflow recovery flag.
    let overflow = provider_overflow_preflight(facts);
    if facts.provider_overflow_recovery_pending && !overflow {
        verdict._provider_overflow_recovery_pending = false;
    }
    // turn_preflight_gate.py:74-89 — insufficient-progress blocker.
    let progress_blocked = insufficient_progress_block(facts);
    if progress_blocked {
        verdict._preflight_compression_blocked = true;
    }
    let effective_blocked = facts.preflight_compression_blocked || progress_blocked;

    let eligible = compression_eligible(facts);
    if compression_gate_open(facts, effective_blocked, overflow) {
        // turn_preflight.py:107-113 — a grown managed window refunds and re-measures.
        if facts.grown_window {
            verdict.api_call_count =
                crate::context_compaction::refund_api_call(facts.api_call_count);
            verdict.action = PreflightAction::Continue;
            return verdict;
        }
        if facts.moa_prepared_request {
            verdict.pending_moa_prepared_request = true;
        }
        verdict.compression_attempts = facts.compression_attempts + 1;
        verdict._last_preflight_pressure = Some(facts.request_pressure_tokens);

        // turn_preflight.py:152-160 — progress-aware compression timeout: terminal, refunded.
        if facts.compression_timed_out {
            verdict.api_call_count =
                crate::context_compaction::refund_api_call(facts.api_call_count);
            verdict.final_response = facts.compression_timeout_final_response.clone();
            verdict.failed = true;
            verdict._compression_timeout_exhausted = true;
            verdict._turn_exit_reason = "context_compression_timeout".to_string();
            verdict.action = PreflightAction::Break;
            return verdict;
        }

        if facts.messages_unchanged && (facts.lock_skipped || facts.transient_blocked) {
            // turn_preflight.py:161-169 — temporary defer: refund the attempt, disarm pressure.
            verdict.compression_attempts = facts.compression_attempts;
            verdict._last_preflight_pressure = None;
            if facts.moa_prepared_request {
                verdict.pending_moa_prepared_request = false;
            }
        } else {
            // turn_preflight.py:170-192 — a pass was committed; refund the call/budget.
            verdict.api_call_count =
                crate::context_compaction::refund_api_call(facts.api_call_count);
            if facts.handoff_not_actionable {
                if verdict.final_response.is_empty() {
                    verdict.final_response = facts.handoff_skip_final_response.clone();
                }
                verdict._turn_exit_reason = "compaction_handoff_not_actionable".to_string();
                verdict.action = PreflightAction::Break;
                return verdict;
            }
            verdict.action = PreflightAction::Continue;
            return verdict;
        }
    } else if overflow && facts.compression_cooldown {
        // turn_preflight.py:193-199 — compressor unavailable on a proven-oversized request.
        verdict.has_result = true;
        verdict.result_reason = "transient_block".to_string();
        verdict.action = PreflightAction::Return;
        return verdict;
    } else if overflow && facts.compression_attempts >= facts.max_compression_attempts {
        // turn_preflight.py:200-203 — all passes spent: fail closed.
        verdict.has_result = true;
        verdict.result_reason = "exhausted".to_string();
        verdict.action = PreflightAction::Return;
        return verdict;
    } else if eligible && !facts.defer_preflight && facts.compression_cooldown {
        // turn_preflight.py:204-212 — deduped blocked-compression warning only.
        verdict.blocked_compress_reason = blocked_compress_reason_for_preflight(facts);
    } else if !facts.compression_enabled && facts.message_count > 1 {
        // turn_preflight.py:213-220 — uncompressed-session overflow warning.
        if facts
            .uncompressed_context_length
            .is_some_and(|context_length| {
                context_length > 0 && facts.request_pressure_tokens > context_length
            })
        {
            verdict.uncompressed_overflow_warn = true;
        }
    }

    // turn_preflight.py:222-226 — any other blocker on a forced preflight fails closed.
    if overflow {
        verdict.has_result = true;
        verdict.result_reason = "exhausted".to_string();
        verdict.action = PreflightAction::Return;
        return verdict;
    }
    verdict.action = PreflightAction::Fallthrough;
    verdict
}

/// The post-tool compression decision of `compress_after_tool_results`
/// (`turn_preflight.py:245-381`), as a pure decision.
pub fn compress_after_tool_results_decision(facts: &PreflightFacts) -> PostToolVerdict {
    let mut verdict = PostToolVerdict {
        end_turn: false,
        compression_attempts: facts.compression_attempts,
        final_response: facts.final_response.clone(),
        turn_exit_reason: String::new(),
        current_turn_user_idx: facts.current_turn_user_idx,
        messages_changed: false,
        blocked_compress_reason: None,
        real_tokens: 0,
    };

    // turn_preflight.py:274-275 — a fresh checkpoint must reach the provider first.
    if facts.awaiting_real_usage_after_compression {
        return verdict;
    }

    verdict.real_tokens = post_tool_real_tokens(facts);
    let gate = facts.compression_enabled
        && facts.compression_attempts < facts.max_compression_attempts
        && facts.post_tool_should_compress;
    if gate {
        verdict.compression_attempts = facts.compression_attempts + 1;
        if facts.messages_unchanged && facts.lock_skipped {
            // turn_preflight.py:319-346 — lock-skip is a temporary defer: refund the attempt.
            verdict.compression_attempts = facts.compression_attempts;
        } else {
            verdict.messages_changed = true;
            if facts.post_tool_handoff_not_actionable {
                if verdict.final_response.is_empty() {
                    verdict.final_response = facts.handoff_skip_final_response.clone();
                }
                verdict.turn_exit_reason = "compaction_handoff_not_actionable".to_string();
                verdict.end_turn = true;
                return verdict;
            }
            verdict.current_turn_user_idx = facts.reanchored_user_idx;
        }
    } else if facts.compression_enabled {
        // turn_preflight.py:362-380 — blocked warning plus the deterministic tool-result prune.
        verdict.blocked_compress_reason = blocked_compress_reason_for_post_tool(facts);
        verdict.messages_changed = proactive_prune_commits(facts);
    }
    verdict
}

// ---- injected JSON parsing helpers (no panics) -----------------------------

fn field_bool(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn field_i64(value: &Value, key: &str, default: i64) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn field_usize(value: &Value, key: &str, default: usize) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|number| usize::try_from(number).ok())
        .unwrap_or(default)
}

fn field_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn field_opt_str(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn field_opt_i64(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64)
}
