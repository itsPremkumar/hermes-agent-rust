"""Python-side freshness guard for the native response-check fixtures.

Re-runs the pinned, verbatim-ported pure helpers (inlined in
``gen_response_check_fixtures``) over each recorded literal case and checks every verdict still
matches ``migration/fixtures/response_check.json``. The Rust replay is
``rust/hermes_core/tests/response_check_parity.rs``.

The helpers are inlined rather than imported from the live modules because the real call sites
bind agents, transports, locks, clocks and DB handles; they are copied with source line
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

from gen_response_check_fixtures import (  # noqa: E402
    CASES,
    EXIT_REASON_FAILURES,
    INVALID_RESPONSE_CODES,
    MACHINERY_DISPLAY_KINDS,
    _expected,
    codex_finish_reason,
    codex_soft_failure_error,
    derive_finish_reason,
    exit_reason_failure,
    failure_hint_for,
    handle_content_policy_refusal_action,
    invalid_response_failure_reason,
    is_machinery_turn,
    latest_user_display_kind,
    response_action,
    retry_invalid_response_action,
    validate_response_shape,
)

FIXTURE = _HERE / "fixtures" / "response_check.json"
_INPUT_KEYS = (
    "facts",
    "invalid",
    "refusal",
    "truncation_action",
    "messages",
    "error",
    "error_code",
    "turn_exit_reason",
    "api_duration",
)


def _effective_failure_code(case: dict):
    """Mirrors the generator: an explicit failure_code wins, else int(error_code)."""
    if case["failure_code"] is not None:
        return case["failure_code"]
    if case["error_code"] is None:
        return None
    try:
        return int(case["error_code"])
    except (TypeError, ValueError):
        return None


def _recompute(case: dict) -> dict:
    return {
        "codex_finish_reason": codex_finish_reason(
            case["facts"].get("status"), case["facts"].get("incomplete_reason")
        ),
        "derive_finish_reason": derive_finish_reason(case["facts"]),
        "validate_response_shape": validate_response_shape(case["facts"]),
        "latest_user_display_kind": latest_user_display_kind(case["messages"]),
        "is_machinery_turn": is_machinery_turn(case["messages"]),
        "codex_soft_failure_error": codex_soft_failure_error(case["error"]),
        "invalid_response_failure_reason": invalid_response_failure_reason(case["error_code"]),
        "exit_reason_failure": exit_reason_failure(case["turn_exit_reason"]),
        "failure_hint_for": failure_hint_for(case["failure_code"], case["api_duration"]),
        "retry_invalid_response_action": retry_invalid_response_action(case["invalid"]),
        "handle_content_policy_refusal_action": handle_content_policy_refusal_action(
            case["refusal"]
        ),
        "response_action": response_action(case),
    }


def test_response_check_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in _INPUT_KEYS:
            assert case[key] == source[key], f"{name}: {key}"
        assert case["failure_code"] == _effective_failure_code(source), f"{name}: failure_code"

        expected = case["expected"]
        assert expected == _expected(source), name
        assert expected == _recompute(case), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        facts = case["facts"]
        assert set(facts) <= {
            "api_mode", "transport_valid", "response_is_none", "status", "incomplete_reason",
            "output_text", "tool_calls_present", "choices", "error_message", "error_code",
            "normalized_finish_reason", "treat_stop_as_truncated",
        }, case["name"]
        assert set(case["invalid"]) <= {
            "soft_failure_recovered", "retry_count", "max_retries", "fallback_available",
            "activated_fallback", "interrupted", "redirect_pending",
        }, case["name"]
        assert set(case["refusal"]) <= {"activated_fallback"}, case["name"]
        assert isinstance(case["truncation_action"], str), case["name"]
        for row in case["messages"]:
            assert set(row) <= {"role", "display_kind", "call_id"}, case["name"]
        assert isinstance(case["api_duration"], (int, float)), case["name"]
        assert case["failure_code"] is None or isinstance(case["failure_code"], int), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # _codex_finish_reason (turn_response_check.py:47-64).
    assert codex_finish_reason("INCOMPLETE", "MAX_OUTPUT_TOKENS") == "incomplete"
    assert codex_finish_reason("incomplete", "length") == "incomplete"
    assert codex_finish_reason("incomplete", "content_filter") == "content_filter"
    assert codex_finish_reason("incomplete", None) == "stop"
    assert codex_finish_reason("completed", "content_filter") == "stop"
    # _derive_finish_reason (turn_response_check.py:67-89): tool call reroutes incomplete.
    assert derive_finish_reason({
        "api_mode": "codex_responses", "status": "incomplete",
        "incomplete_reason": "max_output_tokens", "tool_calls_present": True,
    }) == "length"
    # validate_response_shape (turn_recovery.py:1571-1620).
    assert validate_response_shape({"api_mode": "chat_completions", "transport_valid": True}) == {
        "invalid": False, "error_details": [],
    }
    assert validate_response_shape({
        "api_mode": "codex_responses", "transport_valid": False,
        "status": "incomplete", "output_text": "partial",
    }) == {"invalid": False, "error_details": []}
    # _notification_turn_without_tool_round (turn_empty_response.py:49-63).
    assert is_machinery_turn([{"role": "user", "display_kind": "internal_notification"}])
    assert not is_machinery_turn([
        {"role": "user", "display_kind": "internal_notification"},
        {"role": "tool", "call_id": "call_1"},
    ])
    assert latest_user_display_kind([{"role": "user", "display_kind": "steer"}]) == "steer"
    # _codex_soft_failure_error (turn_recovery_codex.py:81-93): only non-blank strings survive.
    assert codex_soft_failure_error({"code": 429, "message": " quota "}) == {"message": " quota "}
    assert codex_soft_failure_error({}) == {}
    # typed reason copy (turn_failure_copy.py:156-175, 134-184).
    assert invalid_response_failure_reason("429") == "rate_limit"
    assert invalid_response_failure_reason("524") == "timeout"
    assert invalid_response_failure_reason("599") == "invalid_response"
    assert invalid_response_failure_reason("not-an-int") == "invalid_response"
    assert invalid_response_failure_reason(None) == "invalid_response"
    assert len(INVALID_RESPONSE_CODES) == 7
    assert len(EXIT_REASON_FAILURES) == 12
    verdict = exit_reason_failure("local_processing_error(bad reply)")
    assert verdict == {"reason": "loop_error", "retryable": False, "fails_turn": False}
    assert exit_reason_failure("unrecognized") is None
    # _failure_hint_for (turn_recovery.py:1661-1679).
    assert failure_hint_for(429, 2.5) == "rate limited by upstream provider (429)"
    assert failure_hint_for(None, 75.0) == "slow response (75s) — likely upstream timeout"
    # action vocabularies (break/continue/return/fallthrough).
    assert retry_invalid_response_action({
        "soft_failure_recovered": True, "retry_count": 2, "max_retries": 2,
    }) == "continue"
    assert retry_invalid_response_action({
        "retry_count": 2, "max_retries": 3, "fallback_available": True,
        "activated_fallback": True,
    }) == "break"
    assert retry_invalid_response_action({"retry_count": 1, "max_retries": 3}) == "continue"
    assert retry_invalid_response_action({"retry_count": 2, "max_retries": 2}) == "return"
    assert handle_content_policy_refusal_action({"activated_fallback": True}) == "break"
    assert handle_content_policy_refusal_action({"activated_fallback": False}) == "return"
    assert len(MACHINERY_DISPLAY_KINDS) == 3
