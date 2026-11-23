//! Pure per-attempt retry-state bookkeeping for the conversation turn loop (F4-Loop / Loop-B).
//!
//! `agent/turn_retry_state.py` defines only the `TurnRetryState` dataclass — a bag of one-shot
//! guards and restart signals — and NO functions. The real helpers that consume those guards,
//! check their restart budget and reset them are ported here with source citations. Every fact is
//! injected: no filesystem, environment, clock, sleep, config, lock, agent, network or LLM read.
//!
//! # What is ported (with source citations)
//!
//! * [`apply_retry_restarts`] — the pure decision core of `apply_retry_restarts`
//!   (`agent/turn_iteration_prep.py:437-566`): the four `restart_with_*` flags in the real
//!   priority order, bounded `restart_count > max_retries` refunds of the iteration budget /
//!   call count, flag clearing, compression re-anchoring, the `preflight_compression_blocked`
//!   reset, the interrupt exit reason and the final "no response" / fall-through branches.
//! * [`boosted_output_cap`] — the real output-budget ladder (`agent/turn_truncation.py:390-405`)
//!   called by the length-continuation restart (`turn_iteration_prep.py:550-552`).
//! * [`restart_budget_exceeded`] — the real backstop check (`restart_count + 1 > max_retries`,
//!   `turn_iteration_prep.py:469, 527`), which stops runaway refunds from holding the turn lease.
//! * [`interrupted_during_api_call_reason`] — the real exit-reason copy
//!   (`agent/interrupt_control.py:29-34, 50-53`), reached from `apply_retry_restarts:493`.
//! * [`route_visit`] / [`rearmed_route_visit`] / [`one_shot_visit_spent`] — the route-scoped
//!   one-shot guard counter (`agent/route_verdicts.py:70-73`, reset at `:30`) and the
//!   `spent_visit == current_visit` test used for `invalid_encrypted_content_retry_visit`
//!   (`turn_recovery_codex.py:42`) and `reasoning_mandatory_retry_visit` (`turn_recovery.py:744`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * No agent mutation, logger emit, `iteration_budget.refund()`, `steer()`, diagnostic status,
//!   persistence, `_reanchor()` or reference-handoff classifier call: their outcomes are injected
//!   booleans / integers on [`RetryStateFacts`], so no side effect is reproduced or faked.
//! * `_reset_retry_state_after_compaction` (`agent/turn_context_compaction.py:58-65`) resets
//!   agent-level empty-response counters, not `TurnRetryState`, and is deliberately out of scope.
//! * The uniform jitter / clock-seeded terms elsewhere in the loop are not pure decisions.

use serde_json::Value;

/// The real `action` vocabulary of `RetryRestartVerdict.action`
/// (`agent/turn_iteration_prep.py:427-443`): `continue` re-issues the logical iteration,
/// `break` ends the turn, `fallthrough` proceeds to response normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryStateVerdict {
    Continue,
    Break,
    Fallthrough,
}

impl RetryStateVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Break => "break",
            Self::Fallthrough => "fallthrough",
        }
    }
}

/// All reads the pure retry-state layer makes, injected as literal facts. The `*_flag` fields
/// are the four `TurnRetryState.restart_with_*` signals; the `spent_*_visit` fields are its two
/// route-scoped one-shot guard values.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryStateFacts {
    // turn_iteration_prep.py:437-443 — restart flags and loop locals.
    pub restart_redirected: bool,
    pub interrupted: bool,
    pub restart_compressed: bool,
    pub restart_rebuilt: bool,
    pub restart_length_continuation: bool,
    pub response_is_none: bool,
    pub retry_count: i64,
    pub max_retries: i64,
    pub api_call_count: i64,
    pub restart_count: i64,
    pub length_continue_retries: i64,
    pub preflight_compression_blocked: bool,
    pub final_response_is_empty: bool,
    pub current_turn_user_idx: i64,
    pub initial_turn_exit_reason: String,

    // Injected outcomes of the real function's agent reads / side-effect branches.
    /// Truthiness of `agent._drain_pending_redirect()` (`:481`) — the correction handed back.
    pub redirect_unapplied: bool,
    /// `agent._tool_interrupt_reason` read by `interrupt_issuer` (`:29-34`).
    pub tool_interrupt_reason: Option<String>,
    /// `agent._should_skip_model_call_for_reference_handoff(...)` (`:503`).
    pub handoff_skip_model_call: bool,
    /// `_reanchor(agent, messages, user_message)` (`:522`).
    pub reanchored_user_idx: i64,
    /// `agent._requested_output_cap_from_api_kwargs(api_kwargs)` (`:551`).
    pub requested_output_cap: Option<i64>,

    // turn_truncation.py:390-405 — boosted_output_cap inputs.
    /// `agent.max_tokens`; 0 is the Python-falsy "not configured" value.
    pub max_tokens: i64,
    /// `_model_output_limit(agent)`; `None`/0 means the model limit is unknown.
    pub model_output_limit: Option<i64>,

    // route_verdicts.py:70-73 / turn_retry_state.py:36,40 — route-scoped guards.
    /// `agent._route_visit` (a non-int is coerced to 0 at the injection site).
    pub raw_route_visit: i64,
    pub spent_route_visit: Option<i64>,
    pub spent_reasoning_visit: Option<i64>,
}

impl RetryStateFacts {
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
            restart_redirected: bool_field("restart_redirected"),
            interrupted: bool_field("interrupted"),
            restart_compressed: bool_field("restart_compressed"),
            restart_rebuilt: bool_field("restart_rebuilt"),
            restart_length_continuation: bool_field("restart_length_continuation"),
            response_is_none: bool_field("response_is_none"),
            retry_count: int_field("retry_count"),
            max_retries: int_field("max_retries"),
            api_call_count: int_field("api_call_count"),
            restart_count: int_field("restart_count"),
            length_continue_retries: int_field("length_continue_retries"),
            preflight_compression_blocked: bool_field("preflight_compression_blocked"),
            final_response_is_empty: bool_field("final_response_is_empty"),
            current_turn_user_idx: int_field("current_turn_user_idx"),
            initial_turn_exit_reason: str_field("initial_turn_exit_reason"),
            redirect_unapplied: match value.get("redirect_unapplied") {
                Some(Value::Bool(flag)) => *flag,
                Some(Value::String(text)) => !text.is_empty(),
                _ => false,
            },
            tool_interrupt_reason: value
                .get("tool_interrupt_reason")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(|text| text.to_string()),
            handoff_skip_model_call: bool_field("handoff_skip_model_call"),
            reanchored_user_idx: int_field("reanchored_user_idx"),
            requested_output_cap: value.get("requested_output_cap").and_then(Value::as_i64),
            max_tokens: int_field("max_tokens"),
            model_output_limit: value.get("model_output_limit").and_then(Value::as_i64),
            raw_route_visit: int_field("raw_route_visit"),
            spent_route_visit: value.get("spent_route_visit").and_then(Value::as_i64),
            spent_reasoning_visit: value.get("spent_reasoning_visit").and_then(Value::as_i64),
        })
    }
}

/// The real `boosted_output_cap` (`agent/turn_truncation.py:390-405`): `base * 2^n`, never below
/// the requested cap, at most `max(32768, 2 * anchor)`, and never above a known model limit.
/// `base` defaults to `max_tokens or requested_cap or 4096` (Python truthiness: 0 is falsy) and
/// `anchor` to `requested_cap or base`. Arithmetic is saturating at the `i64` boundary.
pub fn boosted_output_cap(facts: &RetryStateFacts, n: i64) -> i64 {
    let requested = facts.requested_output_cap.unwrap_or(0);
    let base = if facts.max_tokens != 0 {
        facts.max_tokens
    } else if requested != 0 {
        requested
    } else {
        4096
    };
    let anchor = if requested != 0 { requested } else { base };
    let limit = facts.model_output_limit.filter(|known| *known != 0);
    if let Some(limit) = limit {
        if anchor >= limit {
            return anchor; // already at the model ceiling: doubling cannot help (:402-403).
        }
    }
    let shift = n.clamp(0, 62) as u32;
    let doubled = (base as i128).saturating_mul(1i128 << shift);
    let ceiling = 32768i128.max((anchor as i128).saturating_mul(2));
    let boost = doubled.max(requested as i128).min(ceiling);
    let capped = match limit {
        Some(limit) => boost.min(limit as i128),
        None => boost,
    };
    capped.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// The refunding-restart backstop of `apply_retry_restarts` (`:469, :527`), evaluated after the
/// increment: `restart_count + 1 > max_retries`. Both the redirect and rebuilt paths stop
/// refunding the iteration budget once this holds, so a runaway turn cannot hold the lease.
pub fn restart_budget_exceeded(facts: &RetryStateFacts) -> bool {
    facts.restart_count.saturating_add(1) > facts.max_retries
}

/// `route_visit` (`agent/route_verdicts.py:70-73`): the injected `_route_visit` is already
/// int-coerced, so this is the identity over the fact bundle.
pub fn route_visit(facts: &RetryStateFacts) -> i64 {
    facts.raw_route_visit
}

/// `reset_route_verdicts` (`agent/route_verdicts.py:30`) bumps the visit, re-arming the
/// route-scoped `TurnRetryState` one-shot repairs.
pub fn rearmed_route_visit(visit: i64) -> i64 {
    visit.saturating_add(1)
}

/// The "already spent on this route visit" guard of `invalid_encrypted_content_retry_visit`
/// (`turn_recovery_codex.py:42`) and `reasoning_mandatory_retry_visit` (`turn_recovery.py:744`):
/// a `None` (never spent) or an older visit leaves the repair available.
pub fn one_shot_visit_spent(spent_visit: Option<i64>, current_visit: i64) -> bool {
    spent_visit == Some(current_visit)
}

/// `interrupt_issuer` + `interrupted_during_api_call_reason`
/// (`agent/interrupt_control.py:29-34, 50-53`). A human stop (or a falsy reason) has no issuer
/// slug; a system reason is trimmed and its spaces become underscores.
pub fn interrupted_during_api_call_reason(facts: &RetryStateFacts) -> String {
    const USER_INTERRUPT_REASONS: [&str; 3] = [
        "explicit stop requested",
        "user sent a new message",
        "user interrupt",
    ];
    let issuer = facts
        .tool_interrupt_reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty() && !USER_INTERRUPT_REASONS.contains(reason))
        .map(|reason| reason.replace(' ', "_"));
    match issuer {
        Some(issuer) => format!("interrupted_during_api_call({issuer})"),
        None => "interrupted_during_api_call".to_string(),
    }
}

/// The rebound retry-loop locals plus the action returned by [`apply_retry_restarts`].
#[derive(Debug, Clone, PartialEq)]
pub struct RetryRestartOutcome {
    pub verdict: RetryStateVerdict,
    pub retry_count: i64,
    pub restart_count: i64,
    pub api_call_count: i64,
    pub current_turn_user_idx: i64,
    /// Whether `final_response` was replaced by `_HANDOFF_SKIP_FINAL_RESPONSE` (`:515-516`).
    pub final_response_is_handoff_skip: bool,
    pub preflight_compression_blocked: bool,
    pub turn_exit_reason: String,
    pub ephemeral_max_output_tokens: Option<i64>,
    /// The remaining (unconsumed) restart flags after this call.
    pub restart_redirected_flag: bool,
    pub restart_compressed_flag: bool,
    pub restart_rebuilt_flag: bool,
    pub restart_length_continuation_flag: bool,
    /// Count of `agent.iteration_budget.refund()` calls this decision makes.
    pub budget_refunds: i64,
}

/// Pure decision core of `apply_retry_restarts` (`agent/turn_iteration_prep.py:467-566`).
///
/// The branch order is the real one: a consumed redirect flag comes BEFORE the interrupt check
/// (`:467` then `:492`), compressed before rebuilt before length continuation, and a response of
/// `None` only breaks when no restart flag fired. All agent calls are injected on the facts.
pub fn apply_retry_restarts(facts: &RetryStateFacts) -> RetryRestartOutcome {
    let mut outcome = RetryRestartOutcome {
        verdict: RetryStateVerdict::Fallthrough,
        retry_count: facts.retry_count,
        restart_count: facts.restart_count,
        api_call_count: facts.api_call_count,
        current_turn_user_idx: facts.current_turn_user_idx,
        final_response_is_handoff_skip: false,
        preflight_compression_blocked: facts.preflight_compression_blocked,
        turn_exit_reason: facts.initial_turn_exit_reason.clone(),
        ephemeral_max_output_tokens: None,
        restart_redirected_flag: facts.restart_redirected,
        restart_compressed_flag: facts.restart_compressed,
        restart_rebuilt_flag: facts.restart_rebuilt,
        restart_length_continuation_flag: facts.restart_length_continuation,
        budget_refunds: 0,
    };

    // :467-490 — a cancelled request reuses the same logical iteration, but the refund is bounded.
    if facts.restart_redirected {
        outcome.restart_count = facts.restart_count.saturating_add(1);
        if outcome.restart_count > facts.max_retries {
            outcome.turn_exit_reason = "redirect_restart_limit_exceeded".to_string();
            outcome.verdict = RetryStateVerdict::Break;
            return outcome;
        }
        outcome.api_call_count = facts.api_call_count.saturating_sub(1);
        outcome.budget_refunds = 1;
        outcome.restart_redirected_flag = false;
        outcome.verdict = RetryStateVerdict::Continue;
        return outcome;
    }

    // :492-494 — interrupt (the real reason helper is ported above).
    if facts.interrupted {
        outcome.turn_exit_reason = interrupted_during_api_call_reason(facts);
        outcome.verdict = RetryStateVerdict::Break;
        return outcome;
    }

    // :496-523 — in-loop compression: refund, bump retry_count, clear flag, re-anchor after the
    // reference-handoff guard. The guard alone ends the turn; only its non-handoff path re-anchors.
    if facts.restart_compressed {
        outcome.api_call_count = facts.api_call_count.saturating_sub(1);
        outcome.budget_refunds = 1;
        outcome.retry_count = facts.retry_count.saturating_add(1);
        outcome.restart_compressed_flag = false;
        if facts.handoff_skip_model_call {
            if facts.final_response_is_empty {
                outcome.final_response_is_handoff_skip = true;
            }
            outcome.turn_exit_reason = "compaction_handoff_not_actionable".to_string();
            outcome.verdict = RetryStateVerdict::Break;
            return outcome;
        }
        outcome.current_turn_user_idx = facts.reanchored_user_idx;
        outcome.verdict = RetryStateVerdict::Continue;
        return outcome;
    }

    // :525-546 — fallback rebuild: refund, clear flag, and clear the single preflight block.
    if facts.restart_rebuilt {
        outcome.restart_count = facts.restart_count.saturating_add(1);
        if outcome.restart_count > facts.max_retries {
            outcome.turn_exit_reason = "rebuilt_restart_limit_exceeded".to_string();
            outcome.verdict = RetryStateVerdict::Break;
            return outcome;
        }
        outcome.api_call_count = facts.api_call_count.saturating_sub(1);
        outcome.budget_refunds = 1;
        outcome.restart_rebuilt_flag = false;
        outcome.preflight_compression_blocked = false;
        outcome.verdict = RetryStateVerdict::Continue;
        return outcome;
    }

    // :548-553 — length continuation boosts the output budget per retry.
    if facts.restart_length_continuation {
        outcome.ephemeral_max_output_tokens =
            Some(boosted_output_cap(facts, facts.length_continue_retries));
        outcome.verdict = RetryStateVerdict::Continue;
        return outcome;
    }

    // :555-560 — every retry exhausted with no response.
    if facts.response_is_none {
        outcome.turn_exit_reason = "all_retries_exhausted_no_response".to_string();
        outcome.verdict = RetryStateVerdict::Break;
        return outcome;
    }

    // :561-566 — a response arrived, so restart_count (restarts since the last response) resets.
    outcome.restart_count = 0;
    outcome.verdict = RetryStateVerdict::Fallthrough;
    outcome
}
