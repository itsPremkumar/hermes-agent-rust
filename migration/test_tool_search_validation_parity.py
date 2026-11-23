"""Python-side freshness guard for the native deferred-tool validation fixtures.

Re-runs the real pure helpers (imported directly from ``tools.tool_search_validation``) plus the
inlined pure prefix of ``validate_deferred_call_args`` (``tool_search_validation.py:85-107``) over
every recorded literal case and checks the verdicts still match
``migration/fixtures/tool_search_validation.json``. The Rust replay is
``rust/hermes_core/tests/tool_search_validation_parity.rs``.

Freshness only — no crate build, no LLM, no real user home, config, network, clock, registry or
filesystem beyond reading the fixture itself.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from tools.tool_search_catalog import BRIDGE_TOOL_NAMES  # noqa: E402
from tools.tool_search_validation import (  # noqa: E402
    _ECHO_ARGS_MAX_CHARS,
    _SCHEMA_LITERAL_KEYS,
    _schema_for_local_validation,
    _schema_has_external_ref,
    local_batch_error,
    normalize_tool_call_entries,
    unavailable_in_session_reason,
)
from gen_tool_search_validation_fixtures import (  # noqa: E402
    CASES,
    VERDICT_VOCABULARY,
    _sorted,
    deferred_verdict,
)

FIXTURE = _HERE / "fixtures" / "tool_search_validation.json"

_EXPECTED_KEYS = {
    "normalize_entries",
    "normalize_error",
    "schema_for_local_validation",
    "schema_has_external_ref",
    "deferred_verdict",
    "deferred_error",
    "local_batch_error",
    "unavailable_reason",
}


def _recompute(case: dict) -> dict:
    decision = deferred_verdict(case["tool_name"], case["deferred_args"], case["schema"])
    entries, normalize_error = normalize_tool_call_entries(_sorted(case["args"]))
    return {
        "normalize_entries": entries,
        "normalize_error": normalize_error,
        "schema_for_local_validation": _schema_for_local_validation(case["schema_node"]),
        "schema_has_external_ref": _schema_has_external_ref(case["schema_node"]),
        "deferred_verdict": decision["verdict"],
        "deferred_error": decision["error"],
        "local_batch_error": local_batch_error(case["batch_entries"]),
        "unavailable_reason": unavailable_in_session_reason(case["tool_name"]),
    }


def test_tool_search_validation_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in (
            "tool_name",
            "args",
            "deferred_args",
            "schema",
            "schema_node",
            "batch_entries",
        ):
            assert case[key] == source[key], f"{name}: {key}"
        assert case["expected"] == source["expected"], name
        assert case["expected"] == _recompute(case), name
        assert case["expected"]["deferred_verdict"] in VERDICT_VOCABULARY, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    inputs = {
        "name",
        "tool_name",
        "args",
        "deferred_args",
        "schema",
        "schema_node",
        "batch_entries",
        "expected",
    }
    for case in cases:
        assert set(case) == inputs, case["name"]
        assert isinstance(case["tool_name"], str), case["name"]
        assert isinstance(case["args"], dict), case["name"]
        assert isinstance(case["deferred_args"], dict), case["name"]
        assert isinstance(case["batch_entries"], list) and case["batch_entries"], case["name"]
        assert set(case["expected"]) == _EXPECTED_KEYS, case["name"]
        assert isinstance(case["expected"]["normalize_entries"], list), case["name"]
        assert case["expected"]["normalize_error"] is None or isinstance(
            case["expected"]["normalize_error"], str
        ), case["name"]
        assert isinstance(case["expected"]["schema_has_external_ref"], bool), case["name"]
        assert case["expected"]["deferred_error"] is None or isinstance(
            case["expected"]["deferred_error"], str
        ), case["name"]
        assert isinstance(case["expected"]["local_batch_error"], str), case["name"]
        assert isinstance(case["expected"]["unavailable_reason"], str), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The live Python source keeps the real behaviour the Rust port assumes (no invented API)."""
    assert set(BRIDGE_TOOL_NAMES) == {"tool_search", "tool_describe", "tool_call"}
    assert _ECHO_ARGS_MAX_CHARS == 1500
    assert _SCHEMA_LITERAL_KEYS == frozenset({"const", "default", "enum", "example", "examples"})

    # _schema_for_local_validation (19-41): nullable / literal keys / $ref wrap.
    assert _schema_for_local_validation({"type": "string", "nullable": True}) == {
        "type": ["string", "null"]
    }
    assert _schema_for_local_validation({"const": {"nullable": True}}) == {
        "const": {"nullable": True}
    }
    assert _schema_for_local_validation({"$ref": "#/x", "nullable": True}) == {
        "anyOf": [{"$ref": "#/x"}, {"type": "null"}]
    }

    # _schema_has_external_ref (44-54): local ref is safe, literal data is never followed.
    assert _schema_has_external_ref({"$ref": "#/x"}) is False
    assert _schema_has_external_ref({"$ref": "http://x"}) is True
    assert _schema_has_external_ref({"example": {"$ref": "http://x"}}) is False

    # normalize_tool_call_entries (141-192): envelope shapes and the two pinned JSON errors.
    assert normalize_tool_call_entries({"name": "read_file", "arguments": {}})[0] == [
        {"name": "read_file", "arguments": {}}
    ]
    assert normalize_tool_call_entries({"calls": []})[1] == (
        "tool_call 'calls' must be a non-empty array of {name, arguments}"
    )
    assert normalize_tool_call_entries({"calls": [{"name": "tool_search"}]})[1] == (
        "tool_call cannot invoke 'tool_search' (it is itself a bridge tool)"
    )
    assert normalize_tool_call_entries({"calls": "{bad"})[1].endswith(
        "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
    )
    assert normalize_tool_call_entries({"calls": [{"name": "x", "arguments": "not json"}]})[
        1
    ].endswith("Expecting value: line 1 column 1 (char 0)")

    # local_batch_error (198-212): single entry, multi remainder, echo cap.
    assert "{...}" in local_batch_error(
        [{"name": "read_file", "arguments": {"blob": "x" * 1600}}]
    )
    assert "remaining 1 call(s)" in local_batch_error(
        [{"name": "a", "arguments": {}}, {"name": "b", "arguments": {}}]
    )

    # unavailable_in_session_reason (215-222) and the composed verdict vocabulary.
    assert unavailable_in_session_reason("clarify").startswith(
        "'clarify' is not available in this execution context."
    )
    assert set(VERDICT_VOCABULARY) == {"fail_open", "missing_required", "validate"}
    assert deferred_verdict("x", {}, None)["verdict"] == "fail_open"
