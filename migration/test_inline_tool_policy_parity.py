"""Python-side freshness guard for the native inline-tool-policy fixtures.

Re-runs the pinned, verbatim-ported pure helpers (inlined in
``gen_inline_tool_policy_fixtures``) over each recorded literal case and checks the
inline-table membership / routing, deadline verdict and tool-call validation still
match ``migration/fixtures/inline_tool_policy.json``. The Rust replay is
``rust/hermes_core/tests/inline_tool_policy_parity.rs``.

The helpers are inlined in the generator (rather than imported from the live agent
modules) because the real ones are bound to agents, registries, locks or clocks. They
are copied with source line citations. This module imports them so a change to those
ports fails the guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config,
network or clock.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_inline_tool_policy_fixtures import (  # noqa: E402
    CASES,
    DECLARED_DEADLINE_GRACE_MS,
    EMPTY_TOOL_NAME_ERROR,
    FINISH_REASON_LENGTH,
    INLINE_TOOL_NAMES,
    _expected,
    batch_deadline,
    deadline_verdict,
    deadline_with_floor,
    declared_deadline_floor,
    inline_tool_for,
    invalid_tool_name_error_content,
    invoke_tool_route,
    preview_name,
    validate_tool_call,
)

FIXTURE = _HERE / "fixtures" / "inline_tool_policy.json"


def _recompute(case: dict) -> dict:
    d = case["deadline"]
    return {
        "inline_tool_for": [inline_tool_for(name) for name in case["inline_probes"]],
        "invoke_tool_route": [
            invoke_tool_route(name, case["memory_provider_has_tool"])
            for name in case["inline_probes"]
        ],
        "deadline_verdict": deadline_verdict(
            d["started_ms"], d["now_ms"], d["budget_ms"], d["grace_ms"]
        ),
        "validate_tool_call": validate_tool_call(
            case["tool_name"], case["facts"], case["schema"]
        ),
    }


def test_inline_tool_policy_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in ("tool_name", "inline_probes", "memory_provider_has_tool", "facts", "schema", "deadline"):
            assert case[key] == source[key], f"{name}: {key}"

        expected = case["expected"]
        assert expected == _expected(source), name
        assert expected == _recompute(case), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["tool_name"], str), case["name"]
        assert all(isinstance(name, str) for name in case["inline_probes"]), case["name"]
        assert isinstance(case["memory_provider_has_tool"], bool), case["name"]
        assert set(case["facts"]) == {
            "raw_args", "invalid_tool_retries", "invalid_json_retries", "finish_reason"
        }, case["name"]
        assert isinstance(case["schema"]["valid_tool_names"], list), case["name"]
        assert set(case["deadline"]) == {"started_ms", "now_ms", "budget_ms", "grace_ms"}, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # INLINE_TOOL_EXECUTORS exact keys (inline_tool_executors.py:301-368).
    assert len(INLINE_TOOL_NAMES) == 18
    assert inline_tool_for("todo_list") == "pre_memory_manager"
    assert inline_tool_for("message_agent") == "message_agent"
    assert inline_tool_for("clarify") == "generic_tool"
    assert inline_tool_for("gui_tour") == "callback_tool"
    assert inline_tool_for("delegate_task") == "custom"
    assert inline_tool_for("read_file") is None

    # resolve_invoke_tool_executor precedence (:376-391).
    assert invoke_tool_route("memory", True) == "inline"  # pre-memory wins
    assert invoke_tool_route("message_agent", False) == "message_agent_registry"
    assert invoke_tool_route("message_agent", True) == "memory_provider"
    assert invoke_tool_route("clarify", False) == "inline"
    assert invoke_tool_route("read_file", False) == "registry"

    # Deadline helpers (tool_executor_deadline.py + registry.get_deadline_floor).
    assert DECLARED_DEADLINE_GRACE_MS == 5_000
    assert declared_deadline_floor(None, 5_000) is None
    assert declared_deadline_floor(0, 5_000) is None
    assert declared_deadline_floor(20_000, 5_000) == 25_000
    assert deadline_with_floor(None, 25_000) is None  # a floor never introduces a deadline
    assert deadline_with_floor(30_000, None) == 30_000
    assert deadline_with_floor(30_000, 25_000) == 30_000
    assert batch_deadline(10_000, [20_000, 30_000, None]) == 35_000
    assert deadline_verdict(0, 25_000, 20_000, 5_000)["verdict"] == "expired"

    # Validation copy + 3-strike ladder (turn_tool_validation.py).
    assert preview_name("x" * 80) == "x" * 80
    assert preview_name("x" * 81) == "x" * 80 + "..."
    assert invalid_tool_name_error_content("   ", ["b", "a"]) == EMPTY_TOOL_NAME_ERROR
    assert invalid_tool_name_error_content("nope", ["b", "a"]) == (
        "Tool 'nope' does not exist. Available tools: a, b"
    )
    assert FINISH_REASON_LENGTH == "length"
    schema = {"valid_tool_names": ["memory"]}
    assert validate_tool_call("memory", {"raw_args": "{}", "invalid_tool_retries": 0,
                                          "invalid_json_retries": 0, "finish_reason": None}, schema)["reason"] == "ok"
    assert validate_tool_call("bogus", {"raw_args": "{}", "invalid_tool_retries": 2,
                                         "invalid_json_retries": 0, "finish_reason": None}, schema)["reason"] == "unknown_tool_terminal"
    assert validate_tool_call("memory", {"raw_args": '{"a": 1,}', "invalid_tool_retries": 0,
                                          "invalid_json_retries": 2, "finish_reason": None}, schema)["reason"] == "invalid_json_recovery"
    assert validate_tool_call("memory", {"raw_args": '{"a": ', "invalid_tool_retries": 0,
                                          "invalid_json_retries": 0, "finish_reason": "length"}, schema)["reason"] == "truncated_args"
