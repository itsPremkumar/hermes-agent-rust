"""Python-side freshness guard for the native API-error-recovery fixtures.

Re-runs the pinned helpers over each recorded literal case and checks the local-validation /
client-error classification, retryable-client membership, attempt-state transitions, fallback
gate and final recover/retry/abort verdict still match
``migration/fixtures/api_error_recovery.json``. The Rust replay is
``rust/hermes_core/tests/api_error_recovery_parity.rs``.

``_is_local_validation_error``, ``is_provider_stream_parse_error``, ``RETRYABLE_CLIENT_REASONS``,
``FailoverReason`` and ``route_visit`` are imported from the REAL pinned source; the orchestration
slices are inlined in the generator with source citations because the real functions sleep, emit
and activate fallbacks. A change to either fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config, network,
clock or lock held across calls.
"""

from __future__ import annotations

import json
import ssl
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.api_error_summary import is_provider_stream_parse_error as real_stream_parse
from agent.error_classifier import RETRYABLE_CLIENT_REASONS, FailoverReason
from agent.route_verdicts import route_visit as real_route_visit
from agent.turn_api_error import _is_local_validation_error as real_local
from gen_api_error_recovery_fixtures import (
    CASES,
    _derived,
    _expected,
    _real_exception,
)

FIXTURE = _HERE / "fixtures" / "api_error_recovery.json"

FACT_KEYS = {
    "error_kind",
    "error_message",
    "error_text_lower",
    "provider_stream_parse_error",
    "classified_reason",
    "classified_retryable",
    "classified_should_compress",
    "classified_should_fallback",
    "image_shrink_retry_attempted",
    "reasoning_mandatory_retry_visit",
    "route_visit",
    "is_context_length_error",
    "retry_count",
    "max_retries",
    "compression_attempts",
    "is_rate_limited",
    "free_tier_cooldown_ends_turn",
    "stale_refresh_succeeded",
    "has_pending_fallback",
    "fallback_activation_succeeded",
    "primary_recovery_succeeded",
    "ladder_action",
    "interrupted",
    "redirect_pending",
}

EXPECTED_KEYS = {
    "is_local_validation_error",
    "is_client_error",
    "retryable_client_reason",
    "attempts_made",
    "settle_retry_count",
    "fallback_eligible",
    "verdict",
    "retry_count",
    "compression_attempts",
}


def test_api_error_recovery_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

        facts = case["facts"]
        exc = _real_exception(facts["error_kind"], facts["error_message"])
        assert _derived(facts) == {
            "error_text_lower": str(exc).lower(),
            "provider_stream_parse_error": real_stream_parse(exc),
        }, name
        # The classification the Rust side replays comes from the REAL named helper.
        assert case["expected"]["is_local_validation_error"] == real_local(exc), name
        assert case["expected"]["retryable_client_reason"] == (
            FailoverReason(facts["classified_reason"]) in RETRYABLE_CLIENT_REASONS
        ), name
        assert case["expected"]["fallback_eligible"] == _expected(facts)["fallback_eligible"], name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in (
            "classified_retryable",
            "classified_should_compress",
            "classified_should_fallback",
            "image_shrink_retry_attempted",
            "is_context_length_error",
            "is_rate_limited",
            "free_tier_cooldown_ends_turn",
            "stale_refresh_succeeded",
            "has_pending_fallback",
            "fallback_activation_succeeded",
            "primary_recovery_succeeded",
            "interrupted",
            "redirect_pending",
            "provider_stream_parse_error",
        ):
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        for key in (
            "route_visit",
            "retry_count",
            "max_retries",
            "compression_attempts",
        ):
            assert isinstance(case["facts"][key], int), (case["name"], key)
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["verdict"] in {
            "continue",
            "break",
            "return",
            "fallthrough",
        }, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined slices keep the real Python source behaviour (no invented API)."""
    # Real `_is_local_validation_error` (turn_api_error.py:242-255).
    assert real_local(ValueError("x")) is True
    assert real_local(TypeError("bad argument")) is True
    assert real_local(TypeError("'NoneType' object is not iterable")) is False
    assert real_local(ValueError("'NoneType' object is not iterable")) is True
    assert real_local(ValueError("Expected value at line 1 column 2")) is False
    assert real_stream_parse(ValueError("Expected value at line 1 column 2")) is True
    assert real_local(json.JSONDecodeError("Expecting value", "doc", 0)) is False
    assert real_local(UnicodeEncodeError("ascii", "x", 0, 1, "bad")) is False
    assert real_local(ssl.SSLError("bad")) is False
    assert real_local(RuntimeError("boom")) is False

    # Real RETRYABLE_CLIENT_REASONS (error_classifier.py:897-901).
    assert sorted(reason.value for reason in RETRYABLE_CLIENT_REASONS) == [
        "context_overflow",
        "long_context_tier",
        "overloaded",
        "payload_too_large",
        "rate_limit",
        "thinking_signature",
        "upstream_rate_limit",
    ]

    # Real route_visit (route_verdicts.py:70-73): a test double's non-int visit reads as 0.
    assert real_route_visit(type("A", (), {"_route_visit": 2})()) == 2
    assert real_route_visit(type("A", (), {})()) == 0
