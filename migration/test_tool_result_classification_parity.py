"""Python-side freshness guard for the native tool-result classification fixtures.

Re-runs the real pure helpers (imported directly from ``agent.tool_result_classification``) plus
the inlined ``classify_tool_result_category`` port (from ``classify_tool_failure``,
``agent/tool_guardrails.py:210-236``) over every recorded literal case and checks the verdicts
still match ``migration/fixtures/tool_result_classification.json``. The Rust replay is
``rust/hermes_core/tests/tool_result_classification_parity.rs``.

Freshness only — no crate build, no LLM, no real user home, config, network, clock or filesystem
beyond reading the fixture itself.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.tool_result_classification import (  # noqa: E402
    FILE_MUTATING_TOOL_NAMES,
    GUARDRAIL_REFUSAL_KEY,
    NO_EFFECT_TOOL_NAMES,
    file_mutation_result_landed,
    has_failure_marker,
    is_guardrail_refusal,
    is_rate_limited,
    shape_failure_error,
    tool_may_have_side_effect,
)
from gen_tool_result_classification_fixtures import (  # noqa: E402
    CASES,
    CATEGORY_VOCABULARY,
    _shape_input,
    _loads,
    classify_tool_result_category,
)

FIXTURE = _HERE / "fixtures" / "tool_result_classification.json"


def _recompute(tool_name: str, result) -> dict:
    shape = _shape_input(result)
    return {
        "tool_may_have_side_effect": tool_may_have_side_effect(tool_name),
        "is_guardrail_refusal": is_guardrail_refusal(result),
        "has_failure_marker": has_failure_marker(result if isinstance(result, str) else ""),
        "is_rate_limited": is_rate_limited(result),
        "shape_failure_error": shape_failure_error(shape) if shape is not None else None,
        "file_mutation_result_landed": file_mutation_result_landed(tool_name, result),
        "classify_tool_result": classify_tool_result_category(tool_name, result),
    }


def test_tool_result_classification_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["tool_name"] == source["tool_name"], name
        assert case["result"] == source["result"], name
        assert case["expected"] == source["expected"], name
        assert case["expected"] == _recompute(case["tool_name"], case["result"]), name
        assert case["expected"]["classify_tool_result"] in CATEGORY_VOCABULARY, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    keys = {
        "tool_may_have_side_effect", "is_guardrail_refusal", "has_failure_marker",
        "is_rate_limited", "shape_failure_error", "file_mutation_result_landed",
        "classify_tool_result",
    }
    for case in cases:
        assert set(case) == {"name", "tool_name", "result", "expected"}, case["name"]
        assert isinstance(case["tool_name"], str), case["name"]
        assert isinstance(case["result"], (str, dict, type(None))), case["name"]
        assert set(case["expected"]) == keys, case["name"]
        assert isinstance(case["expected"]["tool_may_have_side_effect"], bool), case["name"]
        assert isinstance(case["expected"]["is_guardrail_refusal"], bool), case["name"]
        assert isinstance(case["expected"]["has_failure_marker"], bool), case["name"]
        assert isinstance(case["expected"]["is_rate_limited"], bool), case["name"]
        assert isinstance(case["expected"]["file_mutation_result_landed"], bool), case["name"]
        assert case["expected"]["shape_failure_error"] is None or isinstance(
            case["expected"]["shape_failure_error"], str
        ), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The live Python source keeps the real behaviour the Rust port assumes (no invented API)."""
    # NO_EFFECT_TOOL_NAMES (tool_result_classification.py:16-21) and the side-effect default.
    assert len(NO_EFFECT_TOOL_NAMES) == 12
    assert GUARDRAIL_REFUSAL_KEY == "guardrail_refusal"
    assert set(FILE_MUTATING_TOOL_NAMES) == {"write_file", "patch"}
    assert tool_may_have_side_effect("read_file") is False
    assert tool_may_have_side_effect("mcp_unknown") is True
    # is_guardrail_refusal (34-42): strict `is True`, a JSON string or a dict.
    assert is_guardrail_refusal('{"error": "x", "guardrail_refusal": true}') is True
    assert is_guardrail_refusal({"guardrail_refusal": True}) is True
    assert is_guardrail_refusal('{"guardrail_refusal": 1}') is False
    # has_failure_marker (52-56): empty values exempt, head-500 rule, Error prefix.
    assert has_failure_marker('{"error": null}') is False
    assert has_failure_marker('{"error": ""}') is False
    assert has_failure_marker('{"failed": 0}') is False
    assert has_failure_marker('{"error": "boom"}') is True
    assert has_failure_marker("Error: bad") is True
    assert has_failure_marker("x" * 510 + '{"error": "boom"}') is False
    # is_rate_limited (67-84): retry_after, integer 429, wording; a "429" string is not enough.
    assert is_rate_limited('{"error": "x", "retry_after": 5}') is True
    assert is_rate_limited('{"error": "x", "status": 429}') is True
    assert is_rate_limited('{"error": "HTTP 429 Too Many Requests"}') is True
    assert is_rate_limited('{"error": "x", "status": "429"}') is False
    # shape_failure_error (86-101) statuses and all-error batches.
    assert shape_failure_error({"status": "FAILED"}) == "FAILED"
    assert shape_failure_error({"status": "ok"}) is None
    assert shape_failure_error({"results": [{"error": {"message": "boom"}}, {"error": "x"}]}) == "boom"
    assert shape_failure_error({"results": [{"error": "x"}, {"ok": 1}]}) is None
    # file_mutation_result_landed (104-118): nested lint error is ignored.
    assert file_mutation_result_landed(
        "write_file", '{"bytes_written": 12, "lint": {"status": "error"}}'
    ) is True
    assert file_mutation_result_landed("patch", '{"success": false}') is False
    # category vocabulary (Rust-side grouping of the real classifier outcomes).
    assert set(CATEGORY_VOCABULARY) == {
        "success", "guardrail_refusal", "mutation_landed", "failure", "rate_limited"
    }
    assert _loads("not json") is None
