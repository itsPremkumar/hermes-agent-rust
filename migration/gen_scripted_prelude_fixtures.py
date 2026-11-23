"""Record deterministic scripted-prelude decisions from the pinned Python source.

F4-Loop port of the pure, no-I/O slice of ``agent/turn_scripted_prelude.py``. The REAL Python
helpers are imported and *executed* on injected facts, with source citations:

* ``prelude_call_id`` (``agent/turn_scripted_prelude.py:27-30``) — the seeded call id.
* ``play_prelude`` (``:57-63``) — the ``("return" | "break" | "run", result)`` outcome decision.
* ``deterministic_call_id`` (``agent/message_sanitization.py:567-570``) — reached through
  ``prelude_call_id`` (``call_<sha256[:12]>``, cache-stable, never random).
* ``build_tool_call`` / ``ToolCall`` (``agent/transports/types.py:15-29, 90-93``) — the dict
  branch the prelude uses: dict args become a ``json.dumps`` string, no provider fields.
* ``NormalizedResponse`` (``agent/transports/types.py:60-73``) — the assistant-message shape
  constructed at ``turn_scripted_prelude.py:44-47`` (``finish_reason="tool_calls"``, one tool call).

``play_prelude``'s one side-effectful callee, ``run_scripted_prelude``, is *patched* to return a
literal verdict: the pure decision under test is only ``play_prelude``'s verdict -> outcome
mapping (lines 60-63), which the real function still executes. Everything else is injected
literal facts — no LLM, turn, tool round, real user home, config, network, clock or filesystem
write. The result-guard, loop-break and prompt-shape rules are reproduced inline with citations
to the exact source lines (the real code performs them inside the stateful ``run_scripted_prelude``).

Arg dicts in every case are already in sorted-key order: Python's insertion-order
``json.dumps`` (used by ``build_tool_call``) then equals the sort-keyed ``json.dumps`` used by
``prelude_call_id``, which is the subset the Rust port reproduces (serde_json uses a sorted map).
The Rust replay is ``rust/hermes_core/tests/scripted_prelude_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_scripted_prelude_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.turn_scripted_prelude as tsp  # noqa: E402 — real, pinned source module
from agent.message_sanitization import deterministic_call_id  # noqa: E402 — real callee
from agent.transports.types import (  # noqa: E402 — real wire types
    NormalizedResponse,
    ToolCall,
    build_tool_call,
)
from agent.turn_scripted_prelude import (  # noqa: E402 — real, pure helpers
    play_prelude,
    prelude_call_id,
)

OUT = _REPO / "migration" / "fixtures" / "scripted_prelude.json"

CALL_FINISH_REASON = "tool_calls"  # turn_scripted_prelude.py:45


# ---- pure slices of the stateful run loop (verbatim rules, cited) -------------------------


def _tool_result_from_tail(tail: dict):
    """``tail.get("content") if tail.get("role") == "tool" else None`` (:51-52)."""
    return tail.get("content") if tail.get("role") == "tool" else None


def _should_break_loop(action) -> bool:
    """``verdict.action != "continue"`` (:49-50)."""
    return action != "continue"


def _prompt_shape(steps: int) -> list[str]:
    """Role sequence from the module docstring (:9-12): user -> [assistant, tool]* -> assistant."""
    roles = ["user"]
    for _ in range(steps):
        roles.extend(("assistant", "tool"))
    roles.append("assistant")
    return roles


def _real_play(has_prelude: bool, action, result):
    """Execute the REAL ``play_prelude`` with only its side-effectful callee replaced by a literal
    verdict (lines 60-63 are what run). ``prelude=None`` exercises the no-prelude branch unchanged."""
    verdict = None if action is _NO_VERDICT else SimpleNamespace(action=action, result=result)
    with patch.object(tsp, "run_scripted_prelude", return_value=verdict):
        return tsp.play_prelude(SimpleNamespace(), SimpleNamespace(), None if not has_prelude else object())


_NO_VERDICT = object()


def _tool_call_dict(tc: ToolCall) -> dict:
    return {"id": tc.id, "name": tc.name, "arguments": tc.arguments, "provider_data": tc.provider_data}


# ---- deterministic cases ---------------------------------------------------


def case(
    name,
    *,
    session_id="chat-1",
    tool_name="setup_beat",
    args=None,
    index=1,
    content="Let's set up.",
    tail=None,
    verdict="continue",
    verdict_result=None,
    has_prelude=True,
    steps=1,
):
    return {
        "name": name,
        "input": {
            "session_id": session_id,
            "name": tool_name,
            "args": {"beat": "name"} if args is None else args,
            "index": index,
            "content": content,
            "tail": {"role": "tool", "content": "Ada"} if tail is None else tail,
            "verdict": None if verdict is _NO_VERDICT else {"action": verdict, "result": verdict_result},
            "has_prelude": has_prelude,
            "steps": steps,
        },
    }


CASES = [
    # 1-6. Call-id synthesis: seeded by session, name, args and message index.
    case("baseline_continue"),
    case("rerun_identical_inputs"),  # byte-stable replay of case 1
    case("different_session_id", session_id="chat-2"),
    case("later_message_index", index=4),
    case("different_tool_name", tool_name="set_theme"),
    case("different_args", args={"beat": "color"}),
    # 7-10. json.dumps(sort_keys=True) subset: ensure_ascii, surrogate pairs, nesting, empty.
    case("unicode_args_ensure_ascii", args={"name": "José", "note": "café"}),
    case("non_bmp_emoji_args", args={"emoji": "😀"}),
    case("nested_sorted_args", args={"beat": "x", "cfg": {"k": 2, "v": [1, 3]}}),
    case("empty_args", args={}),
    # 11-14. play_prelude's real outcome vocabulary.
    case("break_verdict", verdict="break"),
    case("return_verdict_with_result", verdict="return", verdict_result={"ok": True}),
    case("continue_verdict_ignores_result", verdict="continue", verdict_result="ignored"),
    case("no_prelude", has_prelude=False, verdict=_NO_VERDICT),
    # 15-16. Zero/multiple steps: loop verdict and prompt-shape ordering.
    case("zero_steps_no_verdict", verdict=_NO_VERDICT, steps=0),
    case("two_steps_prompt_shape", steps=2),
    # 17-20. Result guard: only a trailing tool row's content feeds the next step.
    case("tail_non_tool_row", tail={"role": "user", "content": "not a tool"}),
    case("tail_tool_null_content", tail={"role": "tool", "content": None}),
    case("tail_tool_object_content", tail={"role": "tool", "content": {"x": 1}}),
    case("tail_empty_object", tail={}),
    # 21-23. Assistant-message shape over odd-but-real injected facts.
    case("null_content_step", content=None),
    case("empty_tool_name", tool_name=""),
    case("index_zero", index=0),
]


def _expected(source: dict) -> dict:
    inp = source["input"]
    cid = prelude_call_id(inp["session_id"], inp["name"], inp["args"], inp["index"])
    tc = build_tool_call(cid, inp["name"], inp["args"])
    message = NormalizedResponse(
        content=inp["content"], finish_reason=CALL_FINISH_REASON, tool_calls=[tc]
    )
    tail = inp["tail"]
    verdict = inp["verdict"]
    action = None if verdict is None else verdict["action"]
    result = None if verdict is None else verdict["result"]
    outcome_action, outcome_result = _real_play(
        inp["has_prelude"], _NO_VERDICT if verdict is None else action, result
    )
    return {
        "call_id": cid,
        "tool_call": _tool_call_dict(tc),
        "message": {
            "role": "assistant",  # the role the loop assigns to s.assistant_message (:45-47)
            "content": message.content,
            "finish_reason": message.finish_reason,
            "tool_calls": [_tool_call_dict(call) for call in (message.tool_calls or [])],
        },
        "tool_result": _tool_result_from_tail(tail),
        "should_break": _should_break_loop(action),
        "verdict": outcome_action,
        "outcome_result": outcome_result,
        "prompt_shape": _prompt_shape(inp["steps"]),
    }


def main() -> None:
    cases = [{**source, "expected": _expected(source)} for source in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    sample = prelude_call_id("chat-1", "setup_beat", {"beat": "name"}, 1)
    print(f"wrote {OUT} ({len(cases)} cases)  sample_call_id={sample}  deterministic={deterministic_call_id('f', 'a', 0)}")


if __name__ == "__main__":
    main()
