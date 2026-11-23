"""Python-side freshness guard for the native response-intake fixtures.

Re-runs the pinned, verbatim-ported pure helpers (inlined in
``gen_response_intake_fixtures``) over each recorded literal case and checks every verdict still
matches ``migration/fixtures/response_intake.json``. The Rust replay is
``rust/hermes_core/tests/response_intake_parity.rs``.

The helpers are inlined rather than imported from the live modules because the real call sites
bind agents, hooks, callbacks, locks, clocks and DB handles; they are copied with source line
citations. This module imports them so a change to those ports fails the guard until the fixture
is regenerated.

Freshness only — no crate build, no LLM, no real user home, config, network or clock.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_response_intake_fixtures import (  # noqa: E402
    CASES,
    FALLTHROUGH,
    THINK_TAG_NAMES,
    _expected,
    coerce_content_text,
    has_incomplete_scratchpad,
    reasoning_preview,
    reasoning_tags_stripped,
    response_intake_verdict,
    thinking_first_line,
)

FIXTURE = _HERE / "fixtures" / "response_intake.json"
_INPUT_KEYS = ("content", "raw_content", "extracted_reasoning", "facts")


def _recompute(case: dict) -> dict:
    facts = case["facts"]
    return {
        "coerce_content_text": coerce_content_text(case["raw_content"]),
        "reasoning_preview": reasoning_preview(case["extracted_reasoning"], case["content"]),
        "reasoning_tags_stripped": reasoning_tags_stripped(case["content"]),
        "thinking_first_line": thinking_first_line(case["content"]),
        "has_incomplete_scratchpad": has_incomplete_scratchpad(facts["content"]),
        "response_intake_verdict": response_intake_verdict(facts),
    }


def test_response_intake_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in _INPUT_KEYS:
            assert case[key] == source[key], f"{name}: {key}"
        assert case["expected"] == _expected(source), name
        assert case["expected"] == _recompute(case), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert set(case["facts"]) <= {
            "content", "finish_reason", "api_mode",
            "incomplete_scratchpad_retries", "codex_result",
        }, case["name"]
        assert case["facts"]["content"] == case["content"], case["name"]
        assert case["extracted_reasoning"] is None or isinstance(
            case["extracted_reasoning"], str
        ), case["name"]
        assert isinstance(case["facts"]["incomplete_scratchpad_retries"], int), case["name"]
        assert set(case["expected"]) == {
            "coerce_content_text", "reasoning_preview", "reasoning_tags_stripped",
            "thinking_first_line", "has_incomplete_scratchpad", "response_intake_verdict",
        }, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # _coerce_content_text (turn_response_intake.py:48-63).
    assert coerce_content_text({"text": "a", "content": "b"}) == "a"
    assert coerce_content_text({"text": "", "content": "b"}) == "b"
    assert coerce_content_text({"weird": "shape"}) == '{"weird": "shape"}'
    assert coerce_content_text(["x", {"type": "text", "text": "y"}]) == "x\ny"
    assert coerce_content_text(None) == "None"
    # _reasoning_preview (turn_response_intake.py:116-136): structured extractor wins; inline
    # think blocks are the fallback; plain reply text is never reasoning.
    assert reasoning_preview("  native  ", "<think>inline</think>") == "native"
    assert reasoning_preview("   ", "<think>inline</think>") == "inline"
    assert reasoning_preview(None, "plain answer") == ""
    assert reasoning_preview(None, "<think>a</think><reasoning>b</reasoning>") == "a\n\nb"
    # _REASONING_TAG_RE / first-line (turn_response_intake.py:27, 143-144).
    assert reasoning_tags_stripped("before <think>inner</think> after") == "before inner after"
    assert thinking_first_line("<think>" + ("x" * 100) + "</think>") == "x" * 80
    assert thinking_first_line("") == ""
    # has_incomplete_scratchpad (trajectory.py:75-77).
    assert has_incomplete_scratchpad("open <REASONING_SCRATCHPAD>mid")
    assert not has_incomplete_scratchpad("<REASONING_SCRATCHPAD>closed</REASONING_SCRATCHPAD>")
    assert not has_incomplete_scratchpad("")
    # normalize_model_response action vocabulary (turn_response_intake.py:36-39, 215-252).
    assert response_intake_verdict({
        "content": "answer", "finish_reason": "stop", "api_mode": "chat_completions",
    }) == FALLTHROUGH
    assert response_intake_verdict({
        "content": "<REASONING_SCRATCHPAD>mid", "incomplete_scratchpad_retries": 0,
    }) == "continue"
    assert response_intake_verdict({
        "content": "<REASONING_SCRATCHPAD>mid", "incomplete_scratchpad_retries": 2,
    }) == "return"
    assert response_intake_verdict({
        "content": "", "finish_reason": "incomplete", "api_mode": "codex_responses",
        "codex_result": None,
    }) == "continue"
    assert response_intake_verdict({
        "content": "", "finish_reason": "incomplete", "api_mode": "codex_responses",
        "codex_result": "codex_fallback_activated",
    }) == "continue"
    assert response_intake_verdict({
        "content": "", "finish_reason": "incomplete", "api_mode": "codex_responses",
        "codex_result": "partial_result",
    }) == "return"
    assert len(THINK_TAG_NAMES) == 10
