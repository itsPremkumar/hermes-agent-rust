//! Pure final-answer extraction, message-shape checks and finish verdicts (F4).
//!
//! The CPU-bound, no-I/O decision core of the no-tool-call (final text) branch of the turn loop:
//! `agent/turn_final_response.py::finish_text_response` (`:106-417`) and its real helper
//! `_bare_marker_after_reply` (`:59-71`). Every input is an injected fact — no clock, environment,
//! filesystem, config, stream, hook, lock, agent, plugin, session DB or LLM read. Nothing here
//! appends a message, emits interim content, increments a retry counter or flushes a transcript;
//! it only reports the decision the real function would make.
//!
//! # What is ported (with source citations)
//!
//! * [`FinalVerdict`] — the real `action` vocabulary of the `FinalResponseVerdict` dataclass
//!   (`turn_final_response.py:39-56`): `break` (turn ends with `final_response`), `continue` (a
//!   continuation / re-prompt / stop gate asked for another API call), `return` (`result` is the
//!   turn's result dict).
//! * [`extract_final_response`] — the final-answer extraction at `:149-174`:
//!   `final_response = _promoted or assistant_message.content or ""`. Reasoning promotion is an
//!   injected fact (`promoted_reasoning` is the result of `agent._extract_reasoning(...)`); the
//!   post-strip text used by the runaway guard is injected as `stripped_final_response` (`:303`).
//! * [`bare_marker_after_reply`] — the real `_bare_marker_after_reply` (`:59-71`), plus the marker
//!   reply's real exit reason [`MARKER_REPLY_EXIT_REASON`] (`:87`).
//! * [`continuation_kind`] — the real `_continuation_kind` precedence block (`:218-262`): stall
//!   guard, then degenerate final, then codex intent-ack, all under the same counter cap. The
//!   predicates are injected results of the real helpers in `agent/agent_runtime_helpers.py`.
//! * [`runaway_repetition_stop`] — the completed-text runaway guard (`:305-314`) with the real
//!   [`STOP_PATH_MIN_CHARS`] threshold from `agent/repetition_guard.py:46`.
//! * [`dropped_toolcall_reprompt_needed`] — the dropped-tool-call guard (`:329-358`) with the real
//!   three-consecutive-stall cap (`:334`).
//! * [`pop_ephemeral_scaffolding`] — the scaffolding tail pop (`:363-370`) driven by the real
//!   `_EPHEMERAL_SCAFFOLDING_FLAGS` tuple (`:32-36`), using Python's truthiness for flag values.
//! * [`finish_verdict`] — the guard order of `finish_text_response` itself (`:180-417`): the empty
//!   recovery exit, the marker-reply exit, the continuation exit, the runaway-repetition return,
//!   the dropped-tool-call re-prompt, the stop-gate exit and the final break.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `continuation_kind` is a real named *local*, not a Python function — the predicates
//!   (`trailing_continue_intent`, `looks_like_degenerate_final`,
//!   `_looks_like_codex_intermediate_ack`, `intent_ack_continuation_mode`) are injected results.
//!   The four-value vocabulary and the precedence are verbatim.
//! * `_absorb_continuation_fragments` (`:92-103`) joins length-continuation fragments through
//!   `agent/conversation_loop.py::_join_truncated_parts` (`:307-319`) and its KMP overlap helper
//!   (`:279-304`); that join belongs to the truncation/loop slice, not to this pure decision core,
//!   so its result is injected as `stripped_final_response` instead.
//! * `_recover_marker_reply` (`:74-89`) mutates the verdict it is given (reply text, exit reason)
//!   and logs; only its action (`break`) and exit reason are modelled.
//! * The reasoning-promotion predicate (`answer_in_reasoning_capability`,
//!   `agent._extract_reasoning`), the think-block stripper (`agent._strip_think_blocks`), the
//!   think-only check (`agent._has_content_after_think_block`), the repetition classifier
//!   (`is_runaway_repetition`), the stop gates (`apply_stop_gates`) and the LLM output transform
//!   are side-effectful / out of scope; their results are injected as facts.
//! * The final flush, interim publication, status emits, counters and the completion banner are
//!   side effects and are not modelled.

use serde_json::Value;

/// `_MIN_CONTINUATION` cap of the intent-ack continuation: `codex_ack_continuations < 2`
/// (`turn_final_response.py:229,242,254`).
pub const MAX_ACK_CONTINUATIONS: i64 = 2;

/// Consecutive dropped-tool-call stalls allowed before the turn ends (`:334`).
pub const MAX_DROPPED_TOOLCALL_RETRIES: i64 = 3;

/// `STOP_PATH_MIN_CHARS` (`agent/repetition_guard.py:46`): a completed answer is only stopped as
/// runaway repetition at this length or above.
pub const STOP_PATH_MIN_CHARS: usize = 16_000;

/// The exit reason set by `_recover_marker_reply` (`turn_final_response.py:87`).
pub const MARKER_REPLY_EXIT_REASON: &str = "fallback_prior_turn_content";

/// The real `_EPHEMERAL_SCAFFOLDING_FLAGS` tuple (`turn_final_response.py:32-36`).
pub const EPHEMERAL_SCAFFOLDING_FLAGS: [&str; 4] = [
    "_thinking_prefill",
    "_empty_recovery_synthetic",
    "_empty_terminal_sentinel",
    "_dropped_toolcall_nudge",
];

/// The real `FinalResponseVerdict.action` vocabulary (`turn_final_response.py:39-56`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalVerdict {
    /// Turn ends with `final_response` (`:193,201,321,382,417`).
    Break,
    /// A continuation / re-prompt / stop gate asked for another API call (`:295,358,382`).
    Continue,
    /// `result` is the turn's result dict (`:321`).
    Return,
}

impl FinalVerdict {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "continue" => Self::Continue,
            "return" => Self::Return,
            _ => Self::Break,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Break => "break",
            Self::Continue => "continue",
            Self::Return => "return",
        }
    }
}

/// The four values of the real `_continuation_kind` local (`turn_final_response.py:247-262`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationKind {
    None,
    Stall,
    Degenerate,
    Ack,
}

impl ContinuationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Stall => "stall",
            Self::Degenerate => "degenerate",
            Self::Ack => "ack",
        }
    }
}

/// The real values of `intent_ack_continuation_mode`
/// (`agent/agent_runtime_helpers.py:2954-2967`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckMode {
    Off,
    CodexOnly,
    All,
}

impl AckMode {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "all" => Self::All,
            "codex_only" => Self::CodexOnly,
            _ => Self::Off,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::CodexOnly => "codex_only",
            Self::All => "all",
        }
    }
}

/// All injected facts for one final-response decision.
///
/// Each field is one read the real function makes on the agent, the assistant message, the
/// transport-normalized response or the live message list; here it is supplied by the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct FinalFacts {
    /// `finish_reason` of the response being finalized.
    pub finish_reason: Option<String>,
    /// `assistant_message.tool_calls` (the dropped-tool-call guard needs its absence).
    pub assistant_tool_calls_present: bool,
    /// `_promoted` (`agent._extract_reasoning(assistant_message) or None`, `:164`).
    pub promoted_reasoning: Option<String>,
    /// `assistant_message.content` (`:174`).
    pub content: Option<String>,
    /// `agent._strip_think_blocks(final_response).strip()` (`:303`), used by the length guard.
    pub stripped_final_response: String,
    /// `agent._has_content_after_think_block(final_response)` (`:180`).
    pub has_content_after_think_block: bool,
    /// `_ev.action` from `recover_empty_response` (`:180-193`).
    pub empty_recovery_action: FinalVerdict,
    /// `getattr(agent, "_silence_marker_needs_reply", False) is True` (`:66`).
    pub silence_marker_needs_reply: bool,
    /// `getattr(agent, "_interrupt_requested", False)` (`:67`).
    pub interrupt_requested: bool,
    /// Truthiness of `truncated_response_parts` (`:66`).
    pub truncated_parts_present: bool,
    /// `housekeeping_reply_line(agent)` (`:69`).
    pub housekeeping_reply_line: Option<String>,
    /// `is_intentional_silence_response(housekeeping_reply_line)` (`:70`).
    pub reply_is_intentional_silence: bool,
    /// `is_intentional_silence_response(<stripped final>)` (`:71`).
    pub final_is_intentional_silence: bool,
    /// `getattr(agent, "_stall_guards", True)` (`:227,240`).
    pub stall_guards: bool,
    /// `bool(agent.valid_tool_names)` (`:228,253`).
    pub valid_tool_names_present: bool,
    /// `intent_ack_continuation_mode(agent)` (`:218`).
    pub ack_mode: AckMode,
    /// `codex_ack_continuations` (`:229,242,254`).
    pub codex_ack_continuations: i64,
    /// `trailing_continue_intent(_stall_text)` (`:231`).
    pub trailing_continue_intent: bool,
    /// `promoted_reasoning_announces_action(_stall_text)` (`:232`).
    pub promoted_reasoning_announces_action: bool,
    /// `looks_like_degenerate_final(_stall_text, user_message=...)` (`:244`).
    pub looks_like_degenerate_final: bool,
    /// `tool_results_this_turn(messages)` (`:238`).
    pub tool_results_this_turn: i64,
    /// `agent._looks_like_codex_intermediate_ack(...)` (`:255-258`).
    pub codex_intermediate_ack: bool,
    /// `is_runaway_repetition(final_response)` (`:313`).
    pub runaway_repetition: bool,
    /// `getattr(agent, "_dropped_toolcall_retries", 0)` (`:334`).
    pub dropped_toolcall_retries: i64,
    /// `apply_stop_gates(...).continue_turn` (`:380`).
    pub stop_gates_continue: bool,
}

impl FinalFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let string_field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let int_field = |key: &str| value.get(key).and_then(Value::as_i64).unwrap_or(0);
        Some(Self {
            finish_reason: string_field("finish_reason"),
            assistant_tool_calls_present: bool_field("assistant_tool_calls_present"),
            promoted_reasoning: string_field("promoted_reasoning"),
            content: string_field("content"),
            stripped_final_response: string_field("stripped_final_response").unwrap_or_default(),
            has_content_after_think_block: bool_field("has_content_after_think_block"),
            empty_recovery_action: FinalVerdict::parse(
                value
                    .get("empty_recovery_action")
                    .and_then(Value::as_str)
                    .unwrap_or("break"),
            ),
            silence_marker_needs_reply: bool_field("silence_marker_needs_reply"),
            interrupt_requested: bool_field("interrupt_requested"),
            truncated_parts_present: bool_field("truncated_parts_present"),
            housekeeping_reply_line: string_field("housekeeping_reply_line"),
            reply_is_intentional_silence: bool_field("reply_is_intentional_silence"),
            final_is_intentional_silence: bool_field("final_is_intentional_silence"),
            stall_guards: bool_field("stall_guards"),
            valid_tool_names_present: bool_field("valid_tool_names_present"),
            ack_mode: AckMode::parse(
                value
                    .get("ack_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("off"),
            ),
            codex_ack_continuations: int_field("codex_ack_continuations"),
            trailing_continue_intent: bool_field("trailing_continue_intent"),
            promoted_reasoning_announces_action: bool_field("promoted_reasoning_announces_action"),
            looks_like_degenerate_final: bool_field("looks_like_degenerate_final"),
            tool_results_this_turn: int_field("tool_results_this_turn"),
            codex_intermediate_ack: bool_field("codex_intermediate_ack"),
            runaway_repetition: bool_field("runaway_repetition"),
            dropped_toolcall_retries: int_field("dropped_toolcall_retries"),
            stop_gates_continue: bool_field("stop_gates_continue"),
        })
    }
}

/// `_promoted` is `_extract_reasoning(...) or None`: only a non-empty string is truthy.
fn promoted_active(facts: &FinalFacts) -> bool {
    facts
        .promoted_reasoning
        .as_deref()
        .is_some_and(|text| !text.is_empty())
}

/// Python truthiness of a JSON value, used by the scaffolding flag check (`:368`).
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|f| f != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `final_response = _promoted or assistant_message.content or ""`
/// (`turn_final_response.py:164,174`).
pub fn extract_final_response(facts: &FinalFacts) -> String {
    if let Some(promoted) = facts
        .promoted_reasoning
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        return promoted.to_string();
    }
    facts
        .content
        .as_deref()
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// Real `_bare_marker_after_reply` (`turn_final_response.py:59-71`) over injected facts.
pub fn bare_marker_after_reply(facts: &FinalFacts) -> bool {
    if !facts.silence_marker_needs_reply
        || facts.truncated_parts_present
        || promoted_active(facts)
        || facts.interrupt_requested
    {
        return false;
    }
    let reply = facts.housekeeping_reply_line.as_deref().unwrap_or("");
    !reply.is_empty() && !facts.reply_is_intentional_silence && facts.final_is_intentional_silence
}

/// The `_continuation_kind` precedence block of `finish_text_response`
/// (`turn_final_response.py:218-262`): stall outranks degenerate, degenerate outranks ack.
pub fn continuation_kind(facts: &FinalFacts) -> ContinuationKind {
    let cap_open = facts.codex_ack_continuations < MAX_ACK_CONTINUATIONS;
    let stall = facts.stall_guards
        && facts.valid_tool_names_present
        && cap_open
        && (facts.trailing_continue_intent
            || (promoted_active(facts) && facts.promoted_reasoning_announces_action));
    let degenerate = facts.stall_guards
        && facts.ack_mode != AckMode::Off
        && cap_open
        && facts.tool_results_this_turn > 0
        && facts.looks_like_degenerate_final;
    if stall {
        return ContinuationKind::Stall;
    }
    if degenerate {
        return ContinuationKind::Degenerate;
    }
    if facts.ack_mode != AckMode::Off
        && facts.valid_tool_names_present
        && cap_open
        && facts.codex_intermediate_ack
    {
        return ContinuationKind::Ack;
    }
    ContinuationKind::None
}

/// The completed-text runaway-repetition guard (`turn_final_response.py:305-314`).
pub fn runaway_repetition_stop(facts: &FinalFacts) -> bool {
    let text = &facts.stripped_final_response;
    !text.is_empty() && text.chars().count() >= STOP_PATH_MIN_CHARS && facts.runaway_repetition
}

/// The dropped-tool-call re-prompt guard (`turn_final_response.py:329-335`).
pub fn dropped_toolcall_reprompt_needed(facts: &FinalFacts) -> bool {
    facts.finish_reason.as_deref() == Some("tool_calls")
        && !facts.assistant_tool_calls_present
        && facts.dropped_toolcall_retries < MAX_DROPPED_TOOLCALL_RETRIES
}

/// The ephemeral-scaffolding tail pop (`turn_final_response.py:363-370`) with the real flag tuple.
///
/// Python guards each row with `isinstance(row, dict)` and tests each flag with truthiness; both
/// are preserved. The input slice is not mutated; the remaining rows are returned.
pub fn pop_ephemeral_scaffolding(messages: &[Value]) -> Vec<Value> {
    let mut remaining = messages.to_vec();
    while let Some(last) = remaining.last() {
        let flagged = last.as_object().is_some_and(|row| {
            EPHEMERAL_SCAFFOLDING_FLAGS
                .iter()
                .any(|flag| row.get(*flag).is_some_and(json_truthy))
        });
        if !flagged {
            break;
        }
        remaining.pop();
    }
    remaining
}

/// Guard order of `finish_text_response` (`turn_final_response.py:180-417`).
///
/// Each exit's side effects (interim rows, logs, counters, flushes, transforms) are stripped;
/// only the action the real `_verdict` helper would carry is reported.
pub fn finish_verdict(facts: &FinalFacts) -> FinalVerdict {
    if !facts.has_content_after_think_block {
        return facts.empty_recovery_action;
    }
    if bare_marker_after_reply(facts) {
        return FinalVerdict::Break;
    }
    if continuation_kind(facts) != ContinuationKind::None {
        return FinalVerdict::Continue;
    }
    if runaway_repetition_stop(facts) {
        return FinalVerdict::Return;
    }
    if dropped_toolcall_reprompt_needed(facts) {
        return FinalVerdict::Continue;
    }
    if facts.stop_gates_continue {
        return FinalVerdict::Continue;
    }
    FinalVerdict::Break
}
