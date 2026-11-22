//! Pure per-iteration budget decisions (F4).
//!
//! The CPU-bound, no-I/O decision layer around the agent's turn-loop budget: warning-ratio
//! normalization, consume/refund/remaining, the one-shot exhaustion verdict, the single
//! toolless grace call, loop continuation and typed exhaustion reasons. Every input is an
//! injected fact: no filesystem, environment, clock, config, network, lock, agent, DB or LLM
//! call. Nothing here runs an iteration.
//!
//! # What is ported (with source citations)
//!
//! * [`normalize_budget_warning_ratio`] — literal port of
//!   `agent/iteration_budget.py::normalize_budget_warning_ratio` (`:14-22`): a finite ratio
//!   strictly between zero and one, or `None` (feature off); booleans are always off.
//! * [`consume`] / [`refund`] / [`remaining`] — the state decisions of
//!   `IterationBudget.consume` (`:34-40`), `.refund` (`:42-46`), `.remaining` (`:53-56`).
//!   The Python class owns a `threading.Lock`; here the counter is an injected fact and the
//!   integer decision is pure, so a caller that serializes turns supplies the same state.
//! * [`budget_verdict`] — the one-iteration admission decision of
//!   `agent/turn_iteration_prep.py:406-417`: the grace flag admits one toolless call without
//!   touching the counter, otherwise `consume()` admits (allow) or refuses (break with
//!   `_turn_exit_reason = "budget_exhausted"` at `:413`).
//! * [`loop_continues`] — the exact `while` predicate of
//!   `agent/conversation_loop.py:1721`: `(api_call_count < max_iterations and
//!   iteration_budget.remaining > 0) or _budget_grace_call`.
//! * [`arm_grace_call`] — the arming condition of
//!   `agent/turn_truncation.py:641-649` (reasoning-only fallback): arm when
//!   `api_call_count >= max_iterations or iteration_budget.remaining <= 0`.
//! * [`exhaustion_reason`] / [`ExhaustionReason`] — typed rendering of the two real reasons:
//!   the loop break reason `"budget_exhausted"` (`turn_iteration_prep.py:413`) and the
//!   finalizer's `f"max_iterations_reached({api_call_count}/{max_iterations})"`
//!   (`agent/turn_finalizer.py:131-139`), over the same `budget_exhausted` predicate.
//! * [`budget_warning_needed`] / [`effective_warning_ratio`] / [`warning_notice`] — the pure
//!   decision slice of `agent/turn_iteration_prep.py::_maybe_inject_iteration_budget_warning`
//!   (`:41-99`): the `0.9` kanban-worker fallback (`turn_iteration_prep.py:63-64`), the guard
//!   `max_total <= 1 or max_total >= sys.maxsize` (`:69-70`), the one-shot flag (`:71`) and the
//!   threshold `used < min(ratio * max_total, max_total - 1)` (`:72`), plus the exact notice
//!   template (`:41-45`) and kanban suffix (`:79-84`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The message mutation performed by `_maybe_inject_iteration_budget_warning` (appending
//!   to the newest tool-result row) is an injected fact (`warning_injected`); only the
//!   decision and the notice text are produced here.
//! * `kanban_worker` depends on `HERMES_KANBAN_TASK`, a delegation-context check and the
//!   live tool list (`turn_iteration_prep.py:58-62`). The boolean is injected, not derived.
//! * Python ints are unbounded; counters here are `u64`, so `remaining <= 0` is `== 0` and
//!   `max_total >= sys.maxsize` uses the 64-bit [`PY_SYS_MAXSIZE`] constant.
//! * Python `float()` accepts some string forms Rust's `parse::<f64>` rejects (e.g. digit
//!   separators); fixtures stay in the strict subset where both agree. Non-finite values
//!   are rejected by both.

use serde_json::Value;

/// `sys.maxsize` on the 64-bit hosts the fixtures are recorded on (`turn_iteration_prep.py:70`).
pub const PY_SYS_MAXSIZE: u64 = i64::MAX as u64;

/// The kanban-worker ratio fallback (`turn_iteration_prep.py:63-64`).
pub const KANBAN_FALLBACK_RATIO: f64 = 0.9;

/// `ITERATION_BUDGET_WARNING_TEMPLATE` (`turn_iteration_prep.py:41-45`).
pub const ITERATION_BUDGET_WARNING_TEMPLATE: &str = concat!(
    "[SYSTEM NOTICE — iteration budget checkpoint] You have used {used} of {maximum} ",
    "iterations. Checkpoint durable progress now, then continue the task; do not stop ",
    "solely because of this warning."
);

/// The kanban-worker suffix appended at `turn_iteration_prep.py:79-84`.
pub const KANBAN_WARNING_SUFFIX: &str = concat!(
    " While tools are still available, call kanban_complete only if all task ",
    "requirements are verified, or kanban_request_review if it is ready for ",
    "review; otherwise persist a kanban_comment handoff and continue. A diff or ",
    "commit alone is not completion evidence."
);

/// Literal port of `normalize_budget_warning_ratio` (`iteration_budget.py:14-22`).
///
/// `None` and booleans are "feature off"; numeric and numeric-string inputs must be finite
/// and strictly inside `(0, 1)`.
pub fn normalize_budget_warning_ratio(value: &Value) -> Option<f64> {
    let ratio = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (ratio.is_finite() && ratio > 0.0 && ratio < 1.0).then_some(ratio)
}

/// `IterationBudget.remaining` (`:53-56`): `max(0, max_total - used)`.
pub fn remaining(max_total: u64, used: u64) -> u64 {
    max_total.saturating_sub(used)
}

/// `IterationBudget.consume` (`:34-40`): `None` is Python's `False` (refused); `Some` is the
/// counter after a successful consume (Python's `True`).
pub fn consume(used: u64, max_total: u64) -> Option<u64> {
    (used < max_total).then(|| used.saturating_add(1))
}

/// `IterationBudget.refund` (`:42-46`): give back one iteration, never below zero.
pub fn refund(used: u64) -> u64 {
    used.saturating_sub(1)
}

/// Typed reason the real turn loop can stop on (`turn_iteration_prep.py:413`,
/// `turn_finalizer.py:131-139`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExhaustionReason {
    /// `consume()` refused: `_turn_exit_reason = "budget_exhausted"`.
    BudgetExhausted,
    /// `api_call_count >= max_iterations`: the finalizer's `max_iterations_reached(N/M)`.
    MaxIterationsReached {
        api_call_count: u64,
        max_iterations: u64,
    },
}

impl ExhaustionReason {
    /// Stable machine code, without the finalizer's `(N/M)` detail.
    pub fn code(&self) -> &'static str {
        match self {
            Self::BudgetExhausted => "budget_exhausted",
            Self::MaxIterationsReached { .. } => "max_iterations_reached",
        }
    }

    /// The exact exit-reason string observed by the turn loop / finalizer.
    pub fn render(&self) -> String {
        match self {
            Self::BudgetExhausted => "budget_exhausted".to_string(),
            Self::MaxIterationsReached {
                api_call_count,
                max_iterations,
            } => format!("max_iterations_reached({api_call_count}/{max_iterations})"),
        }
    }
}

/// One-iteration admission verdict of `turn_iteration_prep.py:406-417`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetVerdict {
    /// `iteration_budget.consume()` returned True; one iteration is used.
    Allowed { used: u64 },
    /// `_budget_grace_call` was set: the call proceeds, the flag is cleared and the budget
    /// counter is unchanged (`turn_iteration_prep.py:406-411`).
    GraceAllowed { used: u64 },
    /// `consume()` returned False; the loop breaks with `budget_exhausted` (`:412-416`).
    Exhausted { used: u64 },
}

impl BudgetVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed { .. } => "allowed",
            Self::GraceAllowed { .. } => "grace_allowed",
            Self::Exhausted { .. } => "exhausted",
        }
    }

    pub fn used(self) -> u64 {
        match self {
            Self::Allowed { used } | Self::GraceAllowed { used } | Self::Exhausted { used } => used,
        }
    }

    pub fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed { .. } | Self::GraceAllowed { .. })
    }
}

/// All injected facts for the pure budget decisions. `warning_ratio` is the already
/// normalized value the real agent stores at `agent_init.py:1224`; the counters are the
/// turn-loop state the real code mutates under a lock.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetFacts {
    pub max_total: u64,
    pub used: u64,
    pub grace_call: bool,
    pub api_call_count: u64,
    pub max_iterations: u64,
    pub warning_ratio: Option<f64>,
    pub warning_injected: bool,
    pub kanban_worker: bool,
    pub interrupt_requested: bool,
}

impl BudgetFacts {
    /// Parse injected facts from a JSON object; missing flags/counters default to off/zero,
    /// but `max_total`, `used` and `max_iterations` must be present non-negative integers.
    pub fn from_value(value: &Value) -> Option<Self> {
        let number = |key: &str| value.get(key).and_then(Value::as_u64);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            max_total: number("max_total")?,
            used: number("used")?,
            grace_call: flag("grace_call"),
            api_call_count: number("api_call_count").unwrap_or(0),
            max_iterations: number("max_iterations")?,
            warning_ratio: value.get("warning_ratio").and_then(Value::as_f64),
            warning_injected: flag("warning_injected"),
            kanban_worker: flag("kanban_worker"),
            interrupt_requested: flag("interrupt_requested"),
        })
    }
}

/// The one-iteration decision of `turn_iteration_prep.py:406-417` over injected facts.
pub fn budget_verdict(facts: &BudgetFacts) -> BudgetVerdict {
    if facts.grace_call {
        return BudgetVerdict::GraceAllowed { used: facts.used };
    }
    match consume(facts.used, facts.max_total) {
        Some(used) => BudgetVerdict::Allowed { used },
        None => BudgetVerdict::Exhausted { used: facts.used },
    }
}

/// Literal port of the `while` predicate at `conversation_loop.py:1721`.
pub fn loop_continues(
    api_call_count: u64,
    max_iterations: u64,
    remaining: u64,
    grace_call: bool,
) -> bool {
    (api_call_count < max_iterations && remaining > 0) || grace_call
}

/// Arming condition of `turn_truncation.py:646` (`api_call_count >= max_iterations or
/// remaining <= 0`). With `u64` counters `remaining <= 0` is `remaining == 0`.
pub fn arm_grace_call(api_call_count: u64, max_iterations: u64, remaining: u64) -> bool {
    api_call_count >= max_iterations || remaining == 0
}

/// Typed exhaustion reason over the same predicate as `turn_finalizer.py:131-133`.
///
/// `max_iterations_reached` wins when both limits are hit, matching the finalizer's exit
/// reason string; otherwise an exhausted budget yields `budget_exhausted`.
pub fn exhaustion_reason(
    api_call_count: u64,
    max_iterations: u64,
    remaining: u64,
) -> Option<ExhaustionReason> {
    if api_call_count >= max_iterations {
        Some(ExhaustionReason::MaxIterationsReached {
            api_call_count,
            max_iterations,
        })
    } else if remaining == 0 {
        Some(ExhaustionReason::BudgetExhausted)
    } else {
        None
    }
}

/// `agent.budget_warning_ratio` with the kanban-worker fallback of
/// `turn_iteration_prep.py:58-64`.
pub fn effective_warning_ratio(facts: &BudgetFacts) -> Option<f64> {
    facts
        .warning_ratio
        .or_else(|| facts.kanban_worker.then_some(KANBAN_FALLBACK_RATIO))
}

/// Pure decision slice of `_maybe_inject_iteration_budget_warning`
/// (`turn_iteration_prep.py:48-74`): the one-shot, opt-in checkpoint threshold.
pub fn budget_warning_needed(facts: &BudgetFacts) -> bool {
    if facts.interrupt_requested || facts.warning_injected {
        return false;
    }
    let Some(ratio) = effective_warning_ratio(facts) else {
        return false;
    };
    if facts.max_total <= 1 || facts.max_total >= PY_SYS_MAXSIZE {
        return false;
    }
    let threshold = (ratio * facts.max_total as f64).min((facts.max_total - 1) as f64);
    facts.used as f64 >= threshold
}

/// The notice text built at `turn_iteration_prep.py:75-84`, including the kanban suffix.
pub fn warning_notice(facts: &BudgetFacts) -> String {
    let mut notice = ITERATION_BUDGET_WARNING_TEMPLATE
        .replace("{used}", &facts.used.to_string())
        .replace("{maximum}", &facts.max_total.to_string());
    if facts.kanban_worker {
        notice.push_str(KANBAN_WARNING_SUFFIX);
    }
    notice
}
