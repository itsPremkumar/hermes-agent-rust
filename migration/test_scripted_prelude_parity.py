"""Python-side freshness guard for the native scripted-prelude fixtures.

Re-runs the pinned helpers over every recorded case and checks the synthesised call id, tool
call, assistant-message shape, result guard, loop-break decision, ``play_prelude`` outcome and
prompt-shape ordering still match ``migration/fixtures/scripted_prelude.json``. The Rust replay is
``rust/hermes_core/tests/scripted_prelude_parity.rs``.

The real helpers are imported directly from ``agent/turn_scripted_prelude.py``,
``agent/message_sanitization.py`` and ``agent/transports/types.py`` and *executed*. The only
side-effectful callee (``run_scripted_prelude``) is patched to a literal verdict so the real
``play_prelude`` mapping still runs; the result-guard / loop-break / prompt-shape slices live in
the generator with exact source citations and are cross-checked here against those rules.

Freshness only — no crate build, no turn, no tool, no LLM, no real user home, config, network,
clock or filesystem write.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.message_sanitization import deterministic_call_id as real_deterministic_call_id  # noqa: E402
from agent.transports.types import (  # noqa: E402
    NormalizedResponse as RealNormalizedResponse,
    build_tool_call as real_build_tool_call,
)
from agent.turn_scripted_prelude import (  # noqa: E402 — the real, pinned source
    play_prelude as real_play_prelude,
    prelude_call_id as real_prelude_call_id,
)
from gen_scripted_prelude_fixtures import (  # noqa: E402
    CASES,
    CALL_FINISH_REASON,
    _expected,
    _prompt_shape,
    _real_play,
    _should_break_loop,
    _tool_call_dict,
    _tool_result_from_tail,
)

FIXTURE = _HERE / "fixtures" / "scripted_prelude.json"


def test_scripted_prelude_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        inp = case["input"]

        assert case["input"] == source["input"], name
        assert case["expected"] == _expected(source), name

        # The real helpers, executed again over the same injected facts.
        cid = real_prelude_call_id(inp["session_id"], inp["name"], inp["args"], inp["index"])
        assert cid == case["expected"]["call_id"], name

        tc = real_build_tool_call(cid, inp["name"], inp["args"])
        assert _tool_call_dict(tc) == case["expected"]["tool_call"], name

        message = RealNormalizedResponse(
            content=inp["content"], finish_reason=CALL_FINISH_REASON, tool_calls=[tc]
        )
        assert message.finish_reason == CALL_FINISH_REASON == "tool_calls", name
        assert [call.id for call in (message.tool_calls or [])] == [cid], name

        assert _tool_result_from_tail(inp["tail"]) == case["expected"]["tool_result"], name

        verdict = inp["verdict"]
        action = None if verdict is None else verdict["action"]
        assert _should_break_loop(action) == case["expected"]["should_break"], name
        assert _real_play(
            inp["has_prelude"],
            object() if verdict is None else action,
            None if verdict is None else verdict["result"],
        ) == (case["expected"]["verdict"], case["expected"]["outcome_result"]), name
        assert _prompt_shape(inp["steps"]) == case["expected"]["prompt_shape"], name

        # The message shape recorded in the fixture is exactly the loop's assistant row.
        want_message = case["expected"]["message"]
        assert want_message["role"] == "assistant", name
        assert want_message["content"] == inp["content"], name
        assert want_message["finish_reason"] == CALL_FINISH_REASON, name
        assert want_message["tool_calls"] == [case["expected"]["tool_call"]], name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        assert isinstance(name, str), name
        assert set(case["input"]) == {
            "session_id",
            "name",
            "args",
            "index",
            "content",
            "tail",
            "verdict",
            "has_prelude",
            "steps",
        }, name
        assert isinstance(case["input"]["session_id"], str), name
        assert isinstance(case["input"]["name"], str), name
        assert isinstance(case["input"]["args"], dict), name
        assert isinstance(case["input"]["index"], int), name
        assert case["input"]["content"] is None or isinstance(case["input"]["content"], str), name
        assert isinstance(case["input"]["tail"], dict), name
        assert case["input"]["verdict"] is None or set(case["input"]["verdict"]) == {
            "action",
            "result",
        }, name
        assert isinstance(case["input"]["has_prelude"], bool), name
        assert isinstance(case["input"]["steps"], int), name
        assert set(case["expected"]) == {
            "call_id",
            "tool_call",
            "message",
            "tool_result",
            "should_break",
            "verdict",
            "outcome_result",
            "prompt_shape",
        }, name


def test_arg_keys_are_sorted_for_rust_byte_parity() -> None:
    """The Rust port uses serde_json's sorted map; fixture args keep sorted insertion order so
    Python's insertion-order `json.dumps` (build_tool_call) equals its sort-keyed form (call id)."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        args = case["input"]["args"]
        assert list(args) == sorted(args), case["name"]
        assert json.dumps(args, sort_keys=True) == json.dumps(args), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The ported helpers keep the real Python behaviour (no invented API)."""
    # deterministic_call_id (:567-570): call_ + first 12 hex digits of sha256(fn:args:index).
    assert real_deterministic_call_id("f", "a", 0).startswith("call_")
    assert len(real_deterministic_call_id("f", "a", 0)) == len("call_") + 12
    assert real_deterministic_call_id("f", "a", 0) != real_deterministic_call_id("f", "b", 0)

    # prelude_call_id (:27-30): same card + same place is byte-stable, another chat differs.
    first = real_prelude_call_id("chat-1", "setup_beat", {"beat": "name"}, 1)
    assert first == real_prelude_call_id("chat-1", "setup_beat", {"beat": "name"}, 1)
    assert first != real_prelude_call_id("chat-2", "setup_beat", {"beat": "name"}, 1)

    # build_tool_call (:90-93): dict args become a json.dumps string, no provider fields.
    tc = real_build_tool_call(first, "setup_beat", {"beat": "name"})
    assert tc.id == first
    assert tc.arguments == json.dumps({"beat": "name"})
    assert tc.provider_data is None

    # Result guard (:51-52), loop break (:49-50) and prompt shape (:9-12).
    assert _tool_result_from_tail({"role": "tool", "content": "ok"}) == "ok"
    assert _tool_result_from_tail({"role": "user", "content": "ok"}) is None
    assert _tool_result_from_tail({}) is None
    assert _should_break_loop("continue") is False
    assert _should_break_loop("return") is True
    assert _should_break_loop(None) is True
    assert _prompt_shape(0) == ["user", "assistant"]
    assert _prompt_shape(2) == ["user", "assistant", "tool", "assistant", "tool", "assistant"]

    # play_prelude (:57-63) — the real outcome vocabulary.
    assert real_play_prelude(None, None, None) == ("run", None)
    for action in ("return", "break", "run", "continue"):
        verdict = SimpleNamespace(action=action, result={"ok": True})
        with patch("agent.turn_scripted_prelude.run_scripted_prelude", return_value=verdict):
            out = real_play_prelude(object(), object(), object())
        if action in ("return", "break"):
            assert out == (action, {"ok": True})
        else:
            assert out == ("run", None)
