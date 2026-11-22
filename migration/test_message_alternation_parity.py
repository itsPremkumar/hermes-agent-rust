"""Python-side freshness guard for the native message-alternation fixtures.

Re-runs the pinned, verbatim-ported pure helpers (inlined in
``gen_message_alternation_fixtures``) over each recorded literal case and checks the
alternation violations, tool pairing, steer legality and metadata sanitation still match
``migration/fixtures/message_alternation.json``. The Rust replay is
``rust/hermes_core/tests/message_alternation_parity.rs``.

The helpers are inlined in the generator (rather than imported from the live agent modules)
because the real helpers are bound to agents, locks, DB handles, clocks or config. They are
copied with source line citations. This module imports them so a change to those ports fails
the guard until the fixture is regenerated.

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

from gen_message_alternation_fixtures import (  # noqa: E402
    CASES,
    PERSISTENCE_ONLY_FIELDS,
    _expected,
    coerce_tool_name,
    is_legal_steer_injection,
    normalize_finish_reason,
    pair_tool_results,
    pairing_key,
    sanitize_metadata,
    validate_alternation,
)

FIXTURE = _HERE / "fixtures" / "message_alternation.json"


def _recompute(case: dict) -> dict:
    return {
        "validate_alternation": validate_alternation(case["messages"]),
        "pair_tool_results": pair_tool_results(case["messages"]),
        "is_legal_steer_injection": is_legal_steer_injection(case["steer_context"]),
        "sanitize_metadata": sanitize_metadata(case["metadata"]),
    }


def test_message_alternation_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in ("messages", "steer_context", "metadata"):
            assert case[key] == source[key], f"{name}: {key}"

        expected = case["expected"]
        assert expected == _expected(source), name
        assert expected == _recompute(case), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        for message in case["messages"]:
            assert set(message) <= {"role", "call_id", "tool_calls", "is_steer"}, case["name"]
            # Unknown roles are deliberately exercised (case `unknown_role_skipped`),
            # so the only contract here is a non-empty literal string.
            assert isinstance(message["role"], str) and message["role"], case["name"]
        assert all(isinstance(role, str) for role in case["steer_context"]), case["name"]
        assert isinstance(case["metadata"], dict), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # pairing_key == coalesce_tool_call_id (turns.py:895-903), composite split.
    assert pairing_key("call_abc|fc_1") == "call_abc"
    assert pairing_key("  call_x  ") == "call_x"
    assert pairing_key("  ") is None
    # is_legal_steer_injection == assistant(tool_calls) -> tool -> user only.
    assert is_legal_steer_injection(["assistant", "tool", "tool"])
    assert not is_legal_steer_injection(["assistant"])
    assert not is_legal_steer_injection(["user", "tool"])
    assert not is_legal_steer_injection(["tool", "tool"])
    # coerce_tool_name (message_sanitization.py:49-59).
    assert coerce_tool_name("read_file") == "read_file"
    assert coerce_tool_name("multi tool..call") == "multi_tool_call"
    assert coerce_tool_name("!!!") == "invalid_tool_call"
    assert coerce_tool_name(None) == "invalid_tool_call"
    assert len(coerce_tool_name("x" * 70)) == 64
    # normalize_finish_reason (message_sanitization.py:338-348).
    assert normalize_finish_reason("MAX_TOKENS") == "length"
    assert normalize_finish_reason("end") == "stop"
    assert normalize_finish_reason("function_call") == "tool_calls"
    assert normalize_finish_reason("STOP") == "stop"
    assert normalize_finish_reason("") == ""
    # without_persistence_fields key set (message_metadata.py:48-56).
    assert len(PERSISTENCE_ONLY_FIELDS) == 16
    assert "display_metadata" in PERSISTENCE_ONLY_FIELDS
    assert "data_use" not in PERSISTENCE_ONLY_FIELDS
