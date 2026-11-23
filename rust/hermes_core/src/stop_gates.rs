//! Pure text-response stop-gate decisions (F4).
//!
//! The CPU-bound, no-I/O decision layer for the four gates in
//! `agent/turn_stop_gates.py::apply_stop_gates` (`:134-223`): late LSP verdicts,
//! verify-on-stop, the `pre_verify` hook and the kanban terminal-tool guard. Every input is an
//! injected fact — no clock, environment, filesystem, event, thread, agent, hook lookup, LSP
//! wait, session DB flush or LLM call. Nothing here appends a message, emits interim content or
//! continues a real turn; it only reports the verdict the real function would return.
//!
//! # What is ported (with source citations)
//!
//! * [`StopGateVerdict`] — literal port of the `StopGateVerdict` dataclass
//!   (`turn_stop_gates.py:25-33`): the same four fields, including the `None` final response on a
//!   continuation and the preserved pending fields on a plain stop (`:219-223`).
//! * [`stop_verdict`] / [`StopVerdict`] — the real outcome vocabulary of `apply_stop_gates`: the
//!   four gate branches (`:161-218`) in their real priority order, plus the fall-through stop
//!   (`:219-223`). [`StopVerdict::finish_reason`] carries the real `finish_reason` strings
//!   (`verification_required`, `verify_hook_continue`, `kanban_terminal_required`) and the
//!   absence of one on the fall-through.
//! * [`lsp_gate_open`] — the gate at `_late_lsp_verdicts` (`:102-104`): the issued counter must be
//!   an `int` (Python `bool` is an `int`) below `_MAX_LSP_TURN_END_NOTES = 3` (`:95`); otherwise
//!   the helper returns `None` and no gate fires.
//! * [`pre_verify_gate_open`] — the condition at `_pre_verify_nudge` (`:56,62`): edited paths
//!   are sorted/deduplicated, a `pre_verify` hook must be registered and
//!   `attempt < max_verify_nudges()`.
//! * [`apply_stop_gates`] — the verdict construction of the real function with the side
//!   effects removed: each continuation sets `final_response=None`, stores the candidate in
//!   `pending_verification_response` and marks it previewed with the injected result of
//!   `agent._interim_content_was_streamed(final_response or "")` (`:144-159,172-176`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The four nudge *producers* are side-effectful in Python: `_verify_on_stop_nudge` (`:36-50`)
//!   reads the environment/config and imports `verification_stop`, `_pre_verify_nudge` (`:53-77`)
//!   calls plugin hooks and may resolve the coding context, `_kanban_stop_nudge` (`:80-92`) reads
//!   `HERMES_KANBAN_TASK` and the transcript, `_late_lsp_verdicts` (`:98-118`) waits on the LSP
//!   deferred gate. Their boolean/nudge results are injected facts here; only the decision built
//!   on top of them is ported.
//! * `_append_interim_answer` (`:120-132`), `append_message`, the synthetic nudge rows, the
//!   counter increments, the diagnostics/status emit and the `_kanban_stop_synthetic` marker are
//!   side effects and are not modelled.
//! * `_interim_content_was_streamed` lives in `agent/stream_delivery.py:171-175` and depends on
//!   stream state plus think-block stripping; its result is injected as a fact.
//! * Budget/liveness/tool-round stop decisions belong to `iteration_budget`, `turn_liveness` and
//!   the loop phases, not to this text-answer gate slice.

use serde_json::Value;

/// `_MAX_LSP_TURN_END_NOTES` (`turn_stop_gates.py:95`).
pub const MAX_LSP_TURN_END_NOTES: i64 = 3;

/// The real outcome vocabulary of `apply_stop_gates` (`turn_stop_gates.py:161-223`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopVerdict {
    /// Late LSP note (`:161-176`); `finish_reason = "verification_required"`.
    LateLsp,
    /// Verify-on-stop nudge (`:178-188`); `finish_reason = "verification_required"`.
    VerifyOnStop,
    /// `pre_verify` hook nudge (`:190-200`); `finish_reason = "verify_hook_continue"`.
    PreVerify,
    /// Kanban terminal-tool guard (`:202-218`); `finish_reason = "kanban_terminal_required"`.
    Kanban,
    /// No gate fired (`:219-223`); the text answer is final.
    Stop,
}

impl StopVerdict {
    /// Rust-side name, used as the fixture's `verdict` string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LateLsp => "late_lsp",
            Self::VerifyOnStop => "verify_on_stop",
            Self::PreVerify => "pre_verify",
            Self::Kanban => "kanban",
            Self::Stop => "stop",
        }
    }

    /// The `finish_reason` the real function writes into `final_msg`, when it writes one.
    pub fn finish_reason(self) -> Option<&'static str> {
        match self {
            Self::LateLsp | Self::VerifyOnStop => Some("verification_required"),
            Self::PreVerify => Some("verify_hook_continue"),
            Self::Kanban => Some("kanban_terminal_required"),
            Self::Stop => None,
        }
    }

    /// `StopGateVerdict.continue_turn` (`:151,172,192,208` vs `:220`).
    pub fn continues(self) -> bool {
        !matches!(self, Self::Stop)
    }
}

/// Port of the `StopGateVerdict` dataclass (`turn_stop_gates.py:25-33`).
///
/// `final_response` and `pending_verification_response` are JSON values because the Python
/// fields are `Any`; the fixtures use strings and `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct StopGateVerdict {
    pub continue_turn: bool,
    pub final_response: Option<Value>,
    pub pending_verification_response: Option<Value>,
    pub pending_verification_response_previewed: bool,
}

/// All injected facts for one text-answer stop-gate decision.
///
/// The nudge fields are the *results* of the side-effectful real producers; a `None` or an empty
/// string means the producer returned `None`. The counters and flags drive the two pure gate
/// checks that live inside `_late_lsp_verdicts` and `_pre_verify_nudge` themselves.
#[derive(Debug, Clone, PartialEq)]
pub struct StopGateFacts {
    /// Candidate answer (`final_response` / `final_msg` content).
    pub final_response: Option<Value>,
    /// Prior fallback answer carried into the turn.
    pub pending_verification_response: Option<Value>,
    /// Prior preview flag, preserved on a plain stop.
    pub pending_verification_response_previewed: bool,
    /// Injected result of `agent._interim_content_was_streamed(final_response or "")`.
    pub interim_content_was_streamed: bool,
    /// Raw `getattr(agent, "_lsp_turn_end_notes", 0)` value.
    pub lsp_turn_end_notes: Value,
    /// Raw note text assembled by `_late_lsp_verdicts` (already formatted).
    pub late_lsp_note: Option<String>,
    /// Result of `_verify_on_stop_nudge` (already gated by enablement/attempts).
    pub verify_on_stop_nudge: Option<String>,
    /// `sorted(getattr(agent, "_turn_file_mutation_paths", set()) or [])`.
    pub pre_verify_edited_paths: Vec<String>,
    /// Injected result of `has_hook("pre_verify")`.
    pub pre_verify_hook_present: bool,
    /// `getattr(agent, "_pre_verify_nudges", 0)`.
    pub pre_verify_attempt: i64,
    /// Injected result of `max_verify_nudges()`.
    pub max_verify_nudges: i64,
    /// Result of `_pre_verify_nudge` before the hook/attempt check.
    pub pre_verify_nudge: Option<String>,
    /// Result of `_kanban_stop_nudge`.
    pub kanban_nudge: Option<String>,
}

impl StopGateFacts {
    /// Parse injected facts from a JSON object. Missing flags/counters default like the Python
    /// `getattr(..., default)` reads; text fields default to absent.
    pub fn from_value(value: &Value) -> Option<Self> {
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let counter = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let any = |key: &str| value.get(key).cloned().filter(|v| !v.is_null());
        let paths = value
            .get("pre_verify_edited_paths")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<String>>()
            })
            .unwrap_or_default();
        Some(Self {
            final_response: any("final_response"),
            pending_verification_response: any("pending_verification_response"),
            pending_verification_response_previewed: flag(
                "pending_verification_response_previewed",
            ),
            interim_content_was_streamed: flag("interim_content_was_streamed"),
            lsp_turn_end_notes: value
                .get("lsp_turn_end_notes")
                .cloned()
                .unwrap_or_else(|| Value::from(0)),
            late_lsp_note: text("late_lsp_note"),
            verify_on_stop_nudge: text("verify_on_stop_nudge"),
            pre_verify_edited_paths: paths,
            pre_verify_hook_present: flag("pre_verify_hook_present"),
            pre_verify_attempt: counter("pre_verify_attempt"),
            max_verify_nudges: counter("max_verify_nudges"),
            pre_verify_nudge: text("pre_verify_nudge"),
            kanban_nudge: text("kanban_nudge"),
        })
    }
}

/// Gate condition of `_late_lsp_verdicts` (`turn_stop_gates.py:102-104`).
///
/// Python `isinstance(issued, int)` accepts bools (`True == 1`, `False == 0`) but rejects floats,
/// strings and `None`; only an int below the cap keeps the gate open.
pub fn lsp_gate_open(issued: &Value) -> bool {
    let value = match issued {
        Value::Bool(flag) => i64::from(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(value) => value,
            None => return false,
        },
        _ => return false,
    };
    value < MAX_LSP_TURN_END_NOTES
}

/// Gate condition of `_pre_verify_nudge` (`turn_stop_gates.py:56,62`).
///
/// Mirrors `_edited and has_hook("pre_verify") and attempt < max_verify_nudges()` after
/// `sorted(getattr(agent, "_turn_file_mutation_paths", set()) or [])`; sorting/deduplicating
/// cannot change the emptiness check, so only the emptiness is reproduced.
pub fn pre_verify_gate_open(
    edited_paths: &[String],
    hook_present: bool,
    attempt: i64,
    max_nudges: i64,
) -> bool {
    if edited_paths.is_empty() || !hook_present {
        return false;
    }
    attempt < max_nudges
}

/// The four gates in their real priority order (`turn_stop_gates.py:161-218`) plus the fall-through
/// (`:219-223`). The pure gate checks are applied at the same point as in the real helpers.
pub fn stop_verdict(facts: &StopGateFacts) -> StopVerdict {
    if lsp_gate_open(&facts.lsp_turn_end_notes) && facts.late_lsp_note.is_some() {
        return StopVerdict::LateLsp;
    }
    if facts.verify_on_stop_nudge.is_some() {
        return StopVerdict::VerifyOnStop;
    }
    if pre_verify_gate_open(
        &facts.pre_verify_edited_paths,
        facts.pre_verify_hook_present,
        facts.pre_verify_attempt,
        facts.max_verify_nudges,
    ) && facts.pre_verify_nudge.is_some()
    {
        return StopVerdict::PreVerify;
    }
    if facts.kanban_nudge.is_some() {
        return StopVerdict::Kanban;
    }
    StopVerdict::Stop
}

/// Verdict construction of `apply_stop_gates` (`turn_stop_gates.py:134-223`) with side effects
/// removed. Continuations keep the candidate only as the pending fallback and report it as
/// previewed with the injected stream result (`:144-159,172-176`); a plain stop passes the
/// candidate and the prior pending fields through unchanged (`:219-223`).
pub fn apply_stop_gates(facts: &StopGateFacts) -> StopGateVerdict {
    let verdict = stop_verdict(facts);
    if verdict.continues() {
        StopGateVerdict {
            continue_turn: true,
            final_response: None,
            pending_verification_response: facts.final_response.clone(),
            pending_verification_response_previewed: facts.interim_content_was_streamed,
        }
    } else {
        StopGateVerdict {
            continue_turn: false,
            final_response: facts.final_response.clone(),
            pending_verification_response: facts.pending_verification_response.clone(),
            pending_verification_response_previewed: facts.pending_verification_response_previewed,
        }
    }
}
