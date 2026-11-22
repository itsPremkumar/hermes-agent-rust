"""Python-side freshness guard for the native auto-recovery-ladder fixtures.

Re-runs the pinned helpers over each recorded literal case and checks the cycle clamping,
transient classification, eligibility / exhaustion, wait (schedule base or Retry-After cap),
notice copy and final verdict still match ``migration/fixtures/autorecover_ladder.json``.
The Rust replay is ``rust/hermes_core/tests/autorecover_ladder_parity.rs``.

``auto_recovery_cycles``, ``ladder_wait_seconds``, ``ladder_eligible``, ``ladder_notice`` and
``TRANSIENT_REASONS`` are imported from the REAL pinned source; the orchestration slice is
inlined in the generator with source citations because the real one sleeps and emits. A
change to either fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config,
network, clock or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.error_classifier import TRANSIENT_REASONS  # noqa: E402 — real, pinned source
from agent.turn_recovery_autorecover import (  # noqa: E402 — real, pinned source
    auto_recovery_cycles as real_auto_recovery_cycles,
    ladder_eligible as real_ladder_eligible,
    ladder_notice as real_ladder_notice,
)
from gen_autorecover_ladder_fixtures import (  # noqa: E402
    CASES,
    LADDER_BASE_DELAY_S,
    LADDER_CAP_S,
    RETRY_AFTER_CAP_S,
    _agent,
    _classified,
    _expected,
    auto_recover_decision,
    real_wait,
)

FIXTURE = _HERE / "fixtures" / "autorecover_ladder.json"


def test_autorecover_ladder_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

        facts = case["facts"]
        agent = _agent(facts)
        classified = _classified(facts)
        total = real_auto_recovery_cycles(agent)
        decision = auto_recover_decision(facts)
        recomputed = {
            "auto_recovery_cycles": total,
            "is_transient_reason": classified.reason in TRANSIENT_REASONS,
            "ladder_eligible": real_ladder_eligible(agent, classified),
            "ladder_exhausted": facts["cycles_used"] >= total,
            **decision,
        }
        assert case["expected"] == recomputed, name

        if decision["cycle"] is not None:
            # The recorded wait / notice come from the REAL functions, not the inlined slice.
            assert decision["wait_seconds"] == real_wait(decision["cycle"], facts["retry_after"]), name
            expected_notice = real_ladder_notice(
                agent,
                wait_s=decision["wait_seconds"],
                cycle=decision["cycle"],
                total=total,
            )
            assert decision["notice"] == expected_notice, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == {
            "configured_cycles",
            "cycles_used",
            "classified_reason",
            "streamed_has_content",
            "retry_after",
            "platform",
            "interrupted",
            "redirect_pending",
        }, case["name"]
        for key in ("configured_cycles", "cycles_used"):
            assert isinstance(case["facts"][key], int), case["name"]
        for key in ("streamed_has_content", "interrupted", "redirect_pending"):
            assert isinstance(case["facts"][key], bool), case["name"]
        assert set(case["expected"]) == {
            "auto_recovery_cycles",
            "is_transient_reason",
            "ladder_eligible",
            "ladder_exhausted",
            "verdict",
            "cycle",
            "wait_seconds",
            "wait_source",
            "notice",
        }, case["name"]
        if case["expected"]["cycle"] is None:
            assert case["expected"]["wait_seconds"] is None, case["name"]
            assert case["expected"]["notice"] is None, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # Real constants / transient set (turn_recovery_autorecover.py:23-26, error_classifier.py:73).
    assert (LADDER_BASE_DELAY_S, LADDER_CAP_S, RETRY_AFTER_CAP_S) == (15.0, 60.0, 120.0)
    assert sorted(reason.value for reason in TRANSIENT_REASONS) == [
        "overloaded",
        "server_error",
        "timeout",
    ]

    # Real cycle clamp (turn_recovery_autorecover.py:39-41).
    assert real_auto_recovery_cycles(_agent({"configured_cycles": -3, "platform": "cli"})) == 0
    assert real_auto_recovery_cycles(_agent({"configured_cycles": 5, "platform": "cli"})) == 5

    # The jitter-free base of the real ladder_wait_seconds matches 15/30/60/60/60.
    assert [real_wait(cycle, None) for cycle in range(1, 6)] == [15.0, 30.0, 60.0, 60.0, 60.0]
    assert real_wait(1, None) == LADDER_BASE_DELAY_S
    assert real_wait(0, None) == LADDER_BASE_DELAY_S

    # A provider Retry-After wins up to the 120 s ladder cap (not the 600 s retry_utils cap).
    assert real_wait(2, 8.0) == 8.0
    assert real_wait(2, 120.0) == RETRY_AFTER_CAP_S
    assert real_wait(2, 200.0) == RETRY_AFTER_CAP_S

    # Real notice text + stop hints (turn_recovery_autorecover.py:29-67).
    assert real_ladder_notice(
        _agent({"platform": "CLI"}), wait_s=15.0, cycle=1, total=5
    ) == ("⏳ Provider temporarily unavailable — retrying automatically in 15s (cycle 1/5); "
          "press Esc to stop")
    assert real_ladder_notice(
        _agent({"platform": "api_server"}), wait_s=30.0, cycle=2, total=5
    ).endswith("cancel the request to stop")
    assert real_ladder_notice(
        _agent({"platform": "cron"}), wait_s=60.0, cycle=3, total=5
    ) == "⏳ Provider temporarily unavailable — retrying automatically in 60s (cycle 3/5)"
    assert real_ladder_notice(
        _agent({"platform": "telegram"}), wait_s=15.0, cycle=1, total=5
    ).endswith("send /stop to cancel")

    # Eligibility core (turn_recovery_autorecover.py:54-61).
    assert real_ladder_eligible(
        _agent({"configured_cycles": 5, "platform": "cli", "streamed_has_content": False}),
        _classified({"classified_reason": "timeout"}),
    ) is True
    assert real_ladder_eligible(
        _agent({"configured_cycles": 5, "platform": "cli", "streamed_has_content": True}),
        _classified({"classified_reason": "timeout"}),
    ) is False
