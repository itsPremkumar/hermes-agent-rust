"""Record deterministic final-response decisions from the pinned Python source.

F4 port of the CPU-bound, no-I/O decision core of ``agent/turn_final_response.py``. The REAL
Python source used here (source line citations):

* ``FinalResponseVerdict`` (``:39-56``) — imported directly from the live module and used to
  build every expected ``finish_verdict``; its real ``action`` vocabulary is ``break`` /
  ``continue`` / ``return`` (``:41-43``).
* ``_bare_marker_after_reply`` (``:59-71``) — the real named helper, ported over injected facts.
* ``_absorb_continuation_fragments`` (``:92-103``) / the scaffolding pop (``:363-370``) — the real
  ``_EPHEMERAL_SCAFFOLDING_FLAGS`` tuple (``:32-36``), imported from the live module, drives the
  message-shape check.
* ``finish_text_response`` (``:106-417``) — the guard order of the real function: reasoning
  promotion / final-answer extraction (``:149-174``), the empty-response recovery exit (``:180-193``),
  the marker-reply exit (``:199-201``), the stall / degenerate / ack continuation precedence block
  (``:218-295``), the runaway-repetition stop (``:305-321``), the dropped-tool-call re-prompt
  (``:329-358``), the scaffolding pop (``:363-370``), the stop-gate exit (``:372-382``) and the
  final flush / break (``:388-417``).

The real call sites bind agents, transports, streams, hooks, locks, clocks and DB handles. The
pure rules are therefore inlined with citations; every case is a closed injected-fact dict — no
real user home, config, network, clock, filesystem, lock, plugin, LLM call or session flush. The
Rust replay is ``rust/hermes_core/tests/final_response_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_final_response_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

# Real source objects — the verdict dataclass and the real scaffolding flag tuple (no invented API).
from agent.repetition_guard import STOP_PATH_MIN_CHARS as REAL_STOP_PATH_MIN_CHARS  # noqa: E402
from agent.turn_final_response import (  # noqa: E402
    FinalResponseVerdict as RealFinalResponseVerdict,
    _EPHEMERAL_SCAFFOLDING_FLAGS as REAL_EPHEMERAL_SCAFFOLDING_FLAGS,
)

OUT = _REPO / "migration" / "fixtures" / "final_response.json"

# Verbatim values from the cited Python.
EPHEMERAL_SCAFFOLDING_FLAGS = tuple(REAL_EPHEMERAL_SCAFFOLDING_FLAGS)  # turn_final_response.py:33-36
STOP_PATH_MIN_CHARS = REAL_STOP_PATH_MIN_CHARS  # repetition_guard.py:46
MAX_ACK_CONTINUATIONS = 2  # turn_final_response.py:229,242,254 (`codex_ack_continuations < 2`)
MAX_DROPPED_TOOLCALL_RETRIES = 3  # turn_final_response.py:334 (`< 3`)
MARKER_REPLY_EXIT_REASON = "fallback_prior_turn_content"  # turn_final_response.py:87

BREAK = "break"
CONTINUE = "continue"
RETURN = "return"
NONE = "none"


# ---- inlined pure ports ----------------------------------------------------


def extract_final_response(facts: dict) -> str:
    """`:164,174` — ``final_response = _promoted or assistant_message.content or ""``."""
    promoted = facts.get("promoted_reasoning")
    if promoted:
        return promoted
    content = facts.get("content")
    if content:
        return content
    return ""


def _promoted_active(facts: dict) -> bool:
    """`_promoted` is ``_extract_reasoning(...) or None`` — non-empty string or None."""
    return bool(facts.get("promoted_reasoning"))


def bare_marker_after_reply(facts: dict) -> bool:
    """Real ``_bare_marker_after_reply`` (``turn_final_response.py:59-71``) over injected facts."""
    if (
        facts["silence_marker_needs_reply"] is not True
        or facts["truncated_parts_present"]
        or _promoted_active(facts)
        or facts["interrupt_requested"]
    ):
        return False
    reply = facts.get("housekeeping_reply_line")
    return (
        bool(reply)
        and not facts["reply_is_intentional_silence"]
        and facts["final_is_intentional_silence"]
    )


def continuation_kind(facts: dict) -> str:
    """The real ``_continuation_kind`` precedence block (``turn_final_response.py:219-262``).

    There is no Python function with this name — it is a real named local whose four values drive
    the ``continue`` verdict at ``:263-295``. The predicates are injected results of the real
    helpers (``trailing_continue_intent``, ``looks_like_degenerate_final``,
    ``_looks_like_codex_intermediate_ack``); the precedence itself is verbatim.
    """
    cap_open = facts["codex_ack_continuations"] < MAX_ACK_CONTINUATIONS
    stall = (
        facts["stall_guards"]
        and facts["valid_tool_names_present"]
        and cap_open
        and (
            facts["trailing_continue_intent"]
            or (_promoted_active(facts) and facts["promoted_reasoning_announces_action"])
        )
    )
    degenerate = (
        facts["stall_guards"]
        and facts["ack_mode"] != "off"
        and cap_open
        and facts["tool_results_this_turn"] > 0
        and facts["looks_like_degenerate_final"]
    )
    if stall:
        return "stall"
    if degenerate:
        return "degenerate"
    if (
        facts["ack_mode"] != "off"
        and facts["valid_tool_names_present"]
        and cap_open
        and facts["codex_intermediate_ack"]
    ):
        return "ack"
    return NONE


def runaway_repetition_stop(facts: dict) -> bool:
    """The completed-text runaway guard (``turn_final_response.py:305-314``).

    ``is_runaway_repetition`` is injected; ``stripped_final_response`` is the already-stripped
    text (``agent._strip_think_blocks(final_response).strip()`` at ``:303``). ``len`` counts code
    points in Python and Rust alike.
    """
    text = facts["stripped_final_response"]
    return bool(text) and len(text) >= STOP_PATH_MIN_CHARS and facts["runaway_repetition"]


def dropped_toolcall_reprompt_needed(facts: dict) -> bool:
    """The dropped-tool-call guard (``turn_final_response.py:329-335``)."""
    return (
        facts["finish_reason"] == "tool_calls"
        and not facts["assistant_tool_calls_present"]
        and facts["dropped_toolcall_retries"] < MAX_DROPPED_TOOLCALL_RETRIES
    )


def pop_ephemeral_scaffolding(messages: list) -> list:
    """The scaffolding tail pop (``turn_final_response.py:363-370``) with the real flag tuple.

    Python ``any(msg.get(flag) for flag in flags)`` uses the truthiness of each flag value, so a
    plain ``bool(value)`` is applied here too. The input list is not mutated.
    """
    out = [dict(msg) if isinstance(msg, dict) else msg for msg in messages]
    while (
        out
        and isinstance(out[-1], dict)
        and any(out[-1].get(flag) for flag in EPHEMERAL_SCAFFOLDING_FLAGS)
    ):
        out.pop()
    return out


def finish_verdict(facts: dict) -> str:
    """Guard order of ``finish_text_response`` (``:180,199,247-262,310,331,380,417``).

    Each exit's side effects (interim rows, logs, flushes, counters) are stripped; only the action
    the real ``_verdict`` helper would carry is reported. The empty-response action is the real
    ``_ev.action`` injected by ``recover_empty_response``.
    """
    if not facts["has_content_after_think_block"]:
        return facts["empty_recovery_action"]
    if bare_marker_after_reply(facts):
        return BREAK  # `_recover_marker_reply` -> verdict("break")
    if continuation_kind(facts) != NONE:
        return CONTINUE
    if runaway_repetition_stop(facts):
        return RETURN
    if dropped_toolcall_reprompt_needed(facts):
        return CONTINUE
    if facts["stop_gates_continue"]:
        return CONTINUE
    return BREAK


def _real_verdict(action: str) -> RealFinalResponseVerdict:
    """Build the *real* dataclass so a change to its fields/action vocabulary breaks freshness."""
    return RealFinalResponseVerdict(
        action=action,
        active_system_prompt=None,
        final_response=None,
        _turn_exit_reason=None,
        _preflight_compression_blocked=None,
        codex_ack_continuations=0,
        truncated_response_parts=None,
        length_continue_retries=0,
        _pending_verification_response=None,
        _pending_verification_response_previewed=False,
        api_call_count=1,
    )


# ---- deterministic cases ---------------------------------------------------


def facts(**overrides) -> dict:
    row = {
        "finish_reason": "stop",
        "assistant_tool_calls_present": False,
        "promoted_reasoning": None,
        "content": "final answer",
        "stripped_final_response": "final answer",
        "has_content_after_think_block": True,
        "empty_recovery_action": BREAK,
        "silence_marker_needs_reply": False,
        "interrupt_requested": False,
        "truncated_parts_present": False,
        "housekeeping_reply_line": None,
        "reply_is_intentional_silence": False,
        "final_is_intentional_silence": False,
        "stall_guards": True,
        "valid_tool_names_present": True,
        "ack_mode": "codex_only",
        "codex_ack_continuations": 0,
        "trailing_continue_intent": False,
        "promoted_reasoning_announces_action": False,
        "looks_like_degenerate_final": False,
        "tool_results_this_turn": 0,
        "codex_intermediate_ack": False,
        "runaway_repetition": False,
        "dropped_toolcall_retries": 0,
        "stop_gates_continue": False,
    }
    row.update(overrides)
    return row


def msg(role: str = "user", content: str = "", **flags) -> dict:
    return {"role": role, "content": content, **flags}


def case(name: str, *, fact_row: dict | None = None, messages: list | None = None) -> dict:
    return {"name": name, "facts": fact_row if fact_row is not None else facts(),
            "messages": messages if messages is not None else []}


LONG_LOOP = "ab" * 8_000          # 16_000 chars — exactly STOP_PATH_MIN_CHARS
SHORT_LOOP = "ab" * 7_999         # 15_998 chars — just below the stop-path threshold

CASES = [
    case("text_stop_clean_break"),
    case("promoted_reasoning_is_the_answer", fact_row=facts(
        promoted_reasoning="  promoted answer  ",
        content="",
        stripped_final_response="promoted answer",
    )),
    case("empty_after_think_recovery_break", fact_row=facts(
        has_content_after_think_block=False, content="", stripped_final_response="",
    )),
    case("empty_after_think_recovery_continue", fact_row=facts(
        has_content_after_think_block=False, empty_recovery_action=CONTINUE,
        content="", stripped_final_response="",
    )),
    case("empty_after_think_recovery_return", fact_row=facts(
        has_content_after_think_block=False, empty_recovery_action=RETURN,
        content="", stripped_final_response="",
    )),
    case("bare_marker_with_written_reply", fact_row=facts(
        silence_marker_needs_reply=True,
        housekeeping_reply_line="  done — files written  ",
        final_is_intentional_silence=True,
    )),
    case("bare_marker_blocked_by_truncated_parts", fact_row=facts(
        silence_marker_needs_reply=True, truncated_parts_present=True,
        housekeeping_reply_line="reply", final_is_intentional_silence=True,
    )),
    case("bare_marker_blocked_by_promoted", fact_row=facts(
        silence_marker_needs_reply=True, promoted_reasoning="promoted",
        housekeeping_reply_line="reply", final_is_intentional_silence=True,
    )),
    case("bare_marker_blocked_by_interrupt", fact_row=facts(
        silence_marker_needs_reply=True, interrupt_requested=True,
        housekeeping_reply_line="reply", final_is_intentional_silence=True,
    )),
    case("bare_marker_reply_is_itself_silence", fact_row=facts(
        silence_marker_needs_reply=True, housekeeping_reply_line="[silence]",
        reply_is_intentional_silence=True, final_is_intentional_silence=True,
    )),
    case("stall_guard_continue", fact_row=facts(trailing_continue_intent=True)),
    case("degenerate_final_continue", fact_row=facts(
        ack_mode="all", tool_results_this_turn=3, looks_like_degenerate_final=True,
    )),
    case("codex_ack_continue", fact_row=facts(codex_intermediate_ack=True)),
    case("stall_outlanks_degenerate", fact_row=facts(
        ack_mode="all", trailing_continue_intent=True, tool_results_this_turn=2,
        looks_like_degenerate_final=True, codex_intermediate_ack=True,
    )),
    case("ack_cap_exhausted_breaks", fact_row=facts(
        codex_ack_continuations=2, trailing_continue_intent=True,
        looks_like_degenerate_final=True, tool_results_this_turn=1,
        codex_intermediate_ack=True, ack_mode="all",
    )),
    case("ack_mode_off_suppresses_guards", fact_row=facts(
        ack_mode="off", tool_results_this_turn=4, looks_like_degenerate_final=True,
        codex_intermediate_ack=True, trailing_continue_intent=False,
    )),
    case("promoted_plan_stall_continue", fact_row=facts(
        promoted_reasoning="Let me batch the terminal calls", content="",
        stripped_final_response="Let me batch the terminal calls",
        promoted_reasoning_announces_action=True,
    )),
    case("runaway_repetition_returns_failure", fact_row=facts(
        stripped_final_response=LONG_LOOP, runaway_repetition=True,
    )),
    case("asked_for_repetition_below_threshold_delivered", fact_row=facts(
        stripped_final_response=SHORT_LOOP, runaway_repetition=True,
    )),
    case("dropped_toolcall_reprompts", fact_row=facts(
        finish_reason="tool_calls",
    )),
    case("dropped_toolcall_cap_exhausted", fact_row=facts(
        finish_reason="tool_calls", dropped_toolcall_retries=3,
    )),
    case("tool_calls_present_is_not_dropped", fact_row=facts(
        finish_reason="tool_calls", assistant_tool_calls_present=True,
    )),
    case("stop_gates_continue", fact_row=facts(stop_gates_continue=True)),
    case("ephemeral_scaffolding_popped", messages=[
        msg("assistant", "working", _thinking_prefill=True),
        msg("user", "nudge", _empty_recovery_synthetic=True),
        msg("assistant", "draft", _dropped_toolcall_nudge=True),
        {"role": "assistant", "content": "real", "_empty_terminal_sentinel": True},
        msg("assistant", "final"),
    ]),
    case("scaffolding_kept_when_tail_is_human", messages=[
        msg("assistant", "draft", _thinking_prefill=True),
        msg("user", "a real steer"),
    ]),
]


def _expected(case: dict) -> dict:
    fact_row = case["facts"]
    action = finish_verdict(fact_row)
    return {
        "extract_final_response": extract_final_response(fact_row),
        "bare_marker_after_reply": bare_marker_after_reply(fact_row),
        "continuation_kind": continuation_kind(fact_row),
        "runaway_repetition_stop": runaway_repetition_stop(fact_row),
        "dropped_toolcall_reprompt_needed": dropped_toolcall_reprompt_needed(fact_row),
        "pop_ephemeral_scaffolding": pop_ephemeral_scaffolding(case["messages"]),
        "finish_verdict": _real_verdict(action).action,
    }


def main() -> None:
    cases = [{**case, "expected": _expected(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
