"""Python-side freshness guard for the native turn-liveness fixtures.

Re-runs the pinned helpers over each recorded literal case and checks config resolution,
duration coercion, poll clamp, idle sampling, awake-idle clamp, the per-generation stall
surface gate and the poll verdict still match ``migration/fixtures/turn_liveness.json``.
The Rust replay is ``rust/hermes_core/tests/turn_liveness_parity.rs``.

``_resolve_finite_seconds``, ``resolve_turn_liveness_settings`` and ``ActivitySnapshot``
are imported from the REAL ``agent/turn_liveness.py``; the turn-loop decision slices are
inlined in the generator with source line citations because the real ones own clocks,
events and locks. A change to either the real source or the inlined rules fails this guard
until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config
file, network, clock, thread, event or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.turn_liveness import (  # noqa: E402 — the real, pinned source
    DEFAULT_TURN_LIVENESS_POLL_S,
    DEFAULT_TURN_LIVENESS_TIMEOUT_S,
    MIN_TURN_LIVENESS_POLL_S,
    _resolve_finite_seconds as real_resolve_finite_seconds,
    resolve_turn_liveness_settings as real_resolve_settings,
)
from gen_turn_liveness_fixtures import (  # noqa: E402
    CASES,
    CONFIG_POLL_KEY,
    CONFIG_TIMEOUT_KEY,
    _expected,
    awake_idle_seconds,
    finite_seconds,
    liveness_verdict,
    sample_activity,
    should_surface_stall,
    tick_continues,
)

FIXTURE = _HERE / "fixtures" / "turn_liveness.json"

FACT_KEYS = {
    "timeout_s",
    "poll_s",
    "stop_requested",
    "turn_active",
    "now",
    "activity_ts",
    "generation",
    "asleep_credit_s",
    "commit_abort_succeeds",
    "last_surfaced_generation",
}
EXPECTED_KEYS = {
    "finite_seconds",
    "resolved_settings",
    "effective_poll_s",
    "snapshot",
    "awake_idle_seconds",
    "should_surface_stall",
    "verdict",
    "tick_continues",
}
VERDICTS = {"disabled", "stopped", "inactive", "continuing", "vetoed", "aborted"}


def test_turn_liveness_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["config"] == source["config"], name
        assert case["finite_probes"] == source["finite_probes"], name
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source), name

        # Recompute every expected field from the REAL imports + the inlined slices.
        resolved_timeout, resolved_poll = real_resolve_settings(case["config"])
        f = case["facts"]
        assert f["timeout_s"] == resolved_timeout, name
        assert f["poll_s"] == resolved_poll, name
        snapshot = sample_activity(f["generation"], f["activity_ts"], f["now"])
        verdict = liveness_verdict(f)
        recomputed = {
            "finite_seconds": [
                real_resolve_finite_seconds(
                    probe["raw"], default=probe["default"], key=CONFIG_TIMEOUT_KEY
                )
                for probe in case["finite_probes"]
            ],
            "resolved_settings": [resolved_timeout, resolved_poll],
            "effective_poll_s": max(MIN_TURN_LIVENESS_POLL_S, f["poll_s"]),
            "snapshot": {
                "generation": snapshot.generation,
                "activity_ts": snapshot.activity_ts,
                "idle_seconds": snapshot.idle_seconds,
            },
            "awake_idle_seconds": awake_idle_seconds(
                snapshot.idle_seconds, f["asleep_credit_s"]
            ),
            "should_surface_stall": should_surface_stall(
                f["generation"], f["last_surfaced_generation"]
            ),
            "verdict": verdict,
            "tick_continues": tick_continues(verdict),
        }
        assert case["expected"] == recomputed, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert isinstance(case["finite_probes"], list), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in ("timeout_s", "poll_s", "now", "activity_ts", "asleep_credit_s"):
            value = case["facts"][key]
            assert value is None or isinstance(value, (int, float)), (case["name"], key)
        for key in ("stop_requested", "turn_active", "commit_abort_succeeds"):
            assert isinstance(case["facts"][key], bool), case["name"]
        assert isinstance(case["facts"]["generation"], int), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["verdict"] in VERDICTS, case["name"]
        assert isinstance(case["expected"]["tick_continues"], bool), case["name"]
        assert set(case["expected"]["snapshot"]) == {
            "generation",
            "activity_ts",
            "idle_seconds",
        }, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # Real _resolve_finite_seconds (agent/turn_liveness.py:44-57).
    assert finite_seconds(None) == DEFAULT_TURN_LIVENESS_TIMEOUT_S
    assert finite_seconds("oops") == DEFAULT_TURN_LIVENESS_TIMEOUT_S
    assert finite_seconds("nan") == DEFAULT_TURN_LIVENESS_TIMEOUT_S
    assert finite_seconds("inf") == DEFAULT_TURN_LIVENESS_TIMEOUT_S
    assert finite_seconds("inf", DEFAULT_TURN_LIVENESS_POLL_S) == DEFAULT_TURN_LIVENESS_POLL_S
    assert finite_seconds(True) == 1.0  # float(True)
    assert finite_seconds(False) == 0.0  # float(False)
    assert finite_seconds(45) == 45.0
    assert finite_seconds("45") == 45.0
    assert finite_seconds(" 2.5 ") == 2.5
    assert finite_seconds("1e3") == 1000.0
    assert CONFIG_TIMEOUT_KEY == "agent.turn_liveness.timeout_s"
    assert CONFIG_POLL_KEY == "agent.turn_liveness.poll_s"

    # Real resolve_turn_liveness_settings (turn_liveness.py:60-87).
    assert real_resolve_settings(None) == (
        DEFAULT_TURN_LIVENESS_TIMEOUT_S,
        DEFAULT_TURN_LIVENESS_POLL_S,
    )
    assert real_resolve_settings({"agent": "nonsense"}) == (
        DEFAULT_TURN_LIVENESS_TIMEOUT_S,
        DEFAULT_TURN_LIVENESS_POLL_S,
    )
    assert real_resolve_settings(
        {"agent": {"turn_liveness": {"timeout_s": 30, "poll_s": 5}}}
    ) == (30.0, 5.0)
    assert real_resolve_settings(
        {"agent": {"turn_liveness": {"timeout_s": "45", "poll_s": "2.5"}}}
    ) == (45.0, 2.5)
    assert real_resolve_settings(
        {"agent": {"turn_liveness": {"timeout_s": 0, "poll_s": 15}}}
    ) == (None, 15.0)
    assert real_resolve_settings(
        {"agent": {"turn_liveness": {"timeout_s": "oops", "poll_s": "typo"}}}
    ) == (DEFAULT_TURN_LIVENESS_TIMEOUT_S, DEFAULT_TURN_LIVENESS_POLL_S)
    assert real_resolve_settings(
        {"agent": {"turn_liveness": {"poll_s": 0}}}
    ) == (DEFAULT_TURN_LIVENESS_TIMEOUT_S, DEFAULT_TURN_LIVENESS_POLL_S)

    # _sample idle formula (turn_liveness.py:150-157) + AwakeIdleMeter clamp (:149).
    assert sample_activity(1, None, 1000.0).idle_seconds == 0.0
    assert sample_activity(1, 997.0, 1000.0).idle_seconds == 3.0
    assert sample_activity(1, 500.0, 100.0).idle_seconds == 0.0
    assert awake_idle_seconds(300.0, 290.0) == 10.0
    assert awake_idle_seconds(3.0, 10.0) == 0.0

    # _surface_stall rate limit (:208-211).
    assert should_surface_stall(1, 1) is False
    assert should_surface_stall(2, 1) is True
    assert should_surface_stall(1, None) is True

    # _tick classification (:123-148) + the opt-out (turn_facade_lease.py:77).
    base = {
        "timeout_s": 60.0,
        "poll_s": 5.0,
        "stop_requested": False,
        "turn_active": True,
        "now": 1000.0,
        "activity_ts": 997.0,
        "generation": 1,
        "asleep_credit_s": 0.0,
        "commit_abort_succeeds": True,
        "last_surfaced_generation": None,
    }
    assert liveness_verdict({**base, "timeout_s": None}) == "disabled"
    assert liveness_verdict({**base, "stop_requested": True}) == "stopped"
    assert liveness_verdict({**base, "turn_active": False}) == "inactive"
    assert liveness_verdict(base) == "continuing"
    assert liveness_verdict({**base, "activity_ts": 940.0}) == "aborted"
    assert liveness_verdict(
        {**base, "activity_ts": 940.0, "commit_abort_succeeds": False}
    ) == "vetoed"
    assert tick_continues("continuing") is True
    assert tick_continues("vetoed") is True
    assert tick_continues("aborted") is False
    assert tick_continues("stopped") is False
    assert tick_continues("inactive") is False
    assert tick_continues("disabled") is False
