"""Python-side freshness guard for the native final-response fixtures.

Re-runs the pinned, verbatim-ported pure rules (inlined in
``gen_final_response_fixtures`` with source citations) over each recorded literal case and checks
every verdict still matches ``migration/fixtures/final_response.json``. The Rust replay is
``rust/hermes_core/tests/final_response_parity.rs``.

The rules are inlined rather than imported from the live functions because the real call sites
bind agents, streams, hooks, clocks and DB handles; the real ``FinalResponseVerdict`` dataclass and
the real scaffolding flag tuple *are* imported so a change to their shape breaks this guard. This
module imports the generators so a change to those ports fails until the fixture is regenerated.

Freshness only — no crate build, no LLM, no real user home, config, network, clock or filesystem
write beyond reading the fixture.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.repetition_guard import STOP_PATH_MIN_CHARS as REAL_STOP_PATH_MIN_CHARS  # noqa: E402
from agent.turn_final_response import (  # noqa: E402
    FinalResponseVerdict as RealFinalResponseVerdict,
    _EPHEMERAL_SCAFFOLDING_FLAGS as REAL_EPHEMERAL_SCAFFOLDING_FLAGS,
)

from gen_final_response_fixtures import (  # noqa: E402
    CASES,
    EPHEMERAL_SCAFFOLDING_FLAGS,
    MARKER_REPLY_EXIT_REASON,
    MAX_ACK_CONTINUATIONS,
    MAX_DROPPED_TOOLCALL_RETRIES,
    STOP_PATH_MIN_CHARS,
    _expected,
    bare_marker_after_reply,
    continuation_kind,
    dropped_toolcall_reprompt_needed,
    extract_final_response,
    finish_verdict,
    pop_ephemeral_scaffolding,
    runaway_repetition_stop,
)

FIXTURE = _HERE / "fixtures" / "final_response.json"
_INPUT_KEYS = ("facts", "messages")
_FACT_KEYS = {
    "finish_reason", "assistant_tool_calls_present", "promoted_reasoning", "content",
    "stripped_final_response", "has_content_after_think_block", "empty_recovery_action",
    "silence_marker_needs_reply", "interrupt_requested", "truncated_parts_present",
    "housekeeping_reply_line", "reply_is_intentional_silence", "final_is_intentional_silence",
    "stall_guards", "valid_tool_names_present", "ack_mode", "codex_ack_continuations",
    "trailing_continue_intent", "promoted_reasoning_announces_action",
    "looks_like_degenerate_final", "tool_results_this_turn", "codex_intermediate_ack",
    "runaway_repetition", "dropped_toolcall_retries", "stop_gates_continue",
}
_MESSAGE_KEYS = {
    "role", "content", "_thinking_prefill", "_empty_recovery_synthetic",
    "_empty_terminal_sentinel", "_dropped_toolcall_nudge",
}


def _recompute(case: dict) -> dict:
    facts = case["facts"]
    action = finish_verdict(facts)
    return {
        "extract_final_response": extract_final_response(facts),
        "bare_marker_after_reply": bare_marker_after_reply(facts),
        "continuation_kind": continuation_kind(facts),
        "runaway_repetition_stop": runaway_repetition_stop(facts),
        "dropped_toolcall_reprompt_needed": dropped_toolcall_reprompt_needed(facts),
        "pop_ephemeral_scaffolding": pop_ephemeral_scaffolding(case["messages"]),
        "finish_verdict": action,
    }


def test_final_response_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in _INPUT_KEYS:
            assert case[key] == source[key], f"{name}: {key}"
        expected = case["expected"]
        assert expected == _expected(source), name
        assert expected == _recompute(case), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert set(case) == {"name", *_INPUT_KEYS, "expected"}, case["name"]
        assert set(case["facts"]) == _FACT_KEYS, case["name"]
        for row in case["messages"]:
            assert set(row) <= _MESSAGE_KEYS, case["name"]
        assert case["facts"]["finish_reason"] is None or isinstance(
            case["facts"]["finish_reason"], str
        ), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined rules keep the real Python source behaviour (no invented API)."""
    # Real source objects imported from the live module.
    assert EPHEMERAL_SCAFFOLDING_FLAGS == tuple(REAL_EPHEMERAL_SCAFFOLDING_FLAGS)
    assert len(EPHEMERAL_SCAFFOLDING_FLAGS) == 4
    assert STOP_PATH_MIN_CHARS == REAL_STOP_PATH_MIN_CHARS == 16_000
    assert {v.action for v in (
        RealFinalResponseVerdict(action=a, active_system_prompt=None, final_response=None,
                                 _turn_exit_reason=None, _preflight_compression_blocked=None,
                                 codex_ack_continuations=0, truncated_response_parts=None,
                                 length_continue_retries=0, _pending_verification_response=None,
                                 _pending_verification_response_previewed=False, api_call_count=0)
        for a in ("break", "continue", "return")
    )} == {"break", "continue", "return"}
    assert MAX_ACK_CONTINUATIONS == 2  # turn_final_response.py:229,242,254
    assert MAX_DROPPED_TOOLCALL_RETRIES == 3  # turn_final_response.py:334
    assert MARKER_REPLY_EXIT_REASON == "fallback_prior_turn_content"  # :87

    # Real `_bare_marker_after_reply` (:59-71).
    marker = {
        "silence_marker_needs_reply": True, "truncated_parts_present": False,
        "promoted_reasoning": None, "interrupt_requested": False,
        "housekeeping_reply_line": "reply", "reply_is_intentional_silence": False,
        "final_is_intentional_silence": True,
    }
    assert bare_marker_after_reply(marker)
    assert not bare_marker_after_reply({**marker, "silence_marker_needs_reply": False})
    assert not bare_marker_after_reply({**marker, "truncated_parts_present": True})
    assert not bare_marker_after_reply({**marker, "promoted_reasoning": "p"})
    assert not bare_marker_after_reply({**marker, "interrupt_requested": True})
    assert not bare_marker_after_reply({**marker, "reply_is_intentional_silence": True})
    assert not bare_marker_after_reply({**marker, "final_is_intentional_silence": False})

    # Real precedence block (:219-262).
    assert continuation_kind({
        "stall_guards": True, "valid_tool_names_present": True, "codex_ack_continuations": 0,
        "trailing_continue_intent": True, "promoted_reasoning": None,
        "promoted_reasoning_announces_action": False, "ack_mode": "all",
        "tool_results_this_turn": 2, "looks_like_degenerate_final": True,
        "codex_intermediate_ack": True,
    }) == "stall"
    assert continuation_kind({
        "stall_guards": True, "valid_tool_names_present": True, "codex_ack_continuations": 0,
        "trailing_continue_intent": False, "promoted_reasoning": None,
        "promoted_reasoning_announces_action": False, "ack_mode": "all",
        "tool_results_this_turn": 2, "looks_like_degenerate_final": True,
        "codex_intermediate_ack": True,
    }) == "degenerate"
    assert continuation_kind({
        "stall_guards": True, "valid_tool_names_present": True, "codex_ack_continuations": 0,
        "trailing_continue_intent": False, "promoted_reasoning": None,
        "promoted_reasoning_announces_action": False, "ack_mode": "codex_only",
        "tool_results_this_turn": 0, "looks_like_degenerate_final": False,
        "codex_intermediate_ack": True,
    }) == "ack"
    assert continuation_kind({
        "stall_guards": True, "valid_tool_names_present": True, "codex_ack_continuations": 2,
        "trailing_continue_intent": True, "promoted_reasoning": None,
        "promoted_reasoning_announces_action": False, "ack_mode": "all",
        "tool_results_this_turn": 2, "looks_like_degenerate_final": True,
        "codex_intermediate_ack": True,
    }) == "none"

    # Final-answer extraction (:164,174) and scaffolding shape (:33-36,363-370).
    assert extract_final_response({"promoted_reasoning": "promoted", "content": "raw"}) == "promoted"
    assert extract_final_response({"promoted_reasoning": None, "content": ""}) == ""
    assert pop_ephemeral_scaffolding([
        {"role": "user", "content": "keep"},
        {"role": "assistant", "content": "draft", "_thinking_prefill": True},
    ]) == [{"role": "user", "content": "keep"}]
    # A flagged row that is not the tail is a real reply and is kept (:365-370).
    assert len(pop_ephemeral_scaffolding([
        {"role": "assistant", "content": "draft", "_thinking_prefill": True},
        {"role": "user", "content": "keep"},
    ])) == 2

    # Stop-path repetition threshold (:305-314) and dropped-tool-call cap (:329-335).
    assert not runaway_repetition_stop({
        "stripped_final_response": "x" * 15_999, "runaway_repetition": True,
    })
    assert runaway_repetition_stop({
        "stripped_final_response": "x" * 16_000, "runaway_repetition": True,
    })
    assert dropped_toolcall_reprompt_needed({
        "finish_reason": "tool_calls", "assistant_tool_calls_present": False,
        "dropped_toolcall_retries": 2,
    })
    assert not dropped_toolcall_reprompt_needed({
        "finish_reason": "tool_calls", "assistant_tool_calls_present": False,
        "dropped_toolcall_retries": 3,
    })
