"""Python-side freshness guard for the native activity-tracking fixtures.

Re-runs the pinned real helpers and the inlined pure decision slices over each recorded
literal case and checks description binding, provenance normalization, terminal-compression
detection, generation bump, heartbeat verdict, activity snapshot and post-turn labels still
match ``migration/fixtures/activity_tracking.json``. The Rust replay is
``rust/hermes_core/tests/activity_tracking_parity.rs``.

``bound_activity_description``, ``normalize_activity_provenance``,
``is_terminal_compression_provenance``, ``build_activity_snapshot`` and the constants are
imported from the REAL ``agent/session_activity.py``; the decision slices of
``agent/activity_tracking.py``'s methods are inlined in the generator with source line citations
because the real methods own clocks, locks, the environment, DB writes and callbacks. A change
to either source fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config file,
network, clock, monotonic clock, thread, event, lock, DB write or agent call.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.session_activity import (  # noqa: E402 — the real, pinned source
    ACTIVITY_DESCRIPTION_MAX,
    SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS,
    ActivityProvenance,
    bound_activity_description as real_bound_description,
    build_activity_snapshot as real_build_snapshot,
    is_terminal_compression_provenance as real_is_terminal,
    normalize_activity_provenance as real_normalize,
)
from gen_activity_tracking_fixtures import (  # noqa: E402
    CASES,
    VERDICTS,
    _expected,
    activity_verdict,
    labels_after_turn,
    persist_due,
    resets_window,
    touch_outcome,
    writes_durable,
)

FIXTURE = _HERE / "fixtures" / "activity_tracking.json"

FACT_KEYS = {
    "generation",
    "description",
    "provenance",
    "force_persist",
    "session_id_present",
    "session_db_present",
    "last_persist_mono",
    "now_mono",
    "now",
    "last_activity_at",
}
EXPECTED_KEYS = {
    "bound_description",
    "normalized_provenance",
    "terminal_compression",
    "next_generation",
    "touch",
    "verdict",
    "writes_durable",
    "resets_window",
    "snapshot",
    "labels_after_turn",
}
TOUCH_KEYS = {
    "generation",
    "activity_ts",
    "description",
    "provenance",
    "abort_claim_cleared",
    "verdict",
}
LABEL_KEYS = {
    "description",
    "provenance",
    "activity_ts_kept",
    "durable_clear_needed",
}
SNAPSHOT_KEYS = {
    "last_activity_at",
    "last_activity_description",
    "last_activity_provenance",
    "seconds_since_activity",
    "last_activity_ts",
    "last_activity_desc",
    "description",
    "provenance",
}


def test_activity_tracking_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

        # Recompute every expected field from the REAL imports + the inlined slices.
        f = case["facts"]
        verdict = activity_verdict(f)
        recomputed = {
            "bound_description": real_bound_description(f["description"]),
            "normalized_provenance": real_normalize(f["provenance"]).value,
            "terminal_compression": real_is_terminal(f["provenance"]),
            "next_generation": f["generation"] + 1,
            "touch": touch_outcome(f),
            "verdict": verdict,
            "writes_durable": writes_durable(verdict),
            "resets_window": resets_window(verdict),
            "snapshot": real_build_snapshot(
                last_activity_at=f["last_activity_at"],
                last_activity_description=f["description"],
                last_activity_provenance=f["provenance"],
                now=f["now"],
            ),
            "labels_after_turn": labels_after_turn(f),
        }
        assert case["expected"] == recomputed, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        assert isinstance(case["facts"]["generation"], int), case["name"]
        for key in ("description", "provenance"):
            value = case["facts"][key]
            assert value is None or isinstance(value, str), (case["name"], key)
        for key in ("force_persist", "session_id_present", "session_db_present"):
            assert isinstance(case["facts"][key], bool), case["name"]
        for key in ("last_persist_mono", "now_mono", "now"):
            assert isinstance(case["facts"][key], (int, float)), (case["name"], key)
        assert case["facts"]["last_activity_at"] is None or isinstance(
            case["facts"]["last_activity_at"], (int, float)
        ), case["name"]

        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["verdict"] in VERDICTS, case["name"]
        assert isinstance(case["expected"]["bound_description"], str), case["name"]
        assert isinstance(case["expected"]["terminal_compression"], bool), case["name"]
        assert isinstance(case["expected"]["writes_durable"], bool), case["name"]
        assert isinstance(case["expected"]["resets_window"], bool), case["name"]
        assert set(case["expected"]["touch"]) == TOUCH_KEYS, case["name"]
        assert set(case["expected"]["labels_after_turn"]) == LABEL_KEYS, case["name"]
        assert set(case["expected"]["snapshot"]) == SNAPSHOT_KEYS, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The real helpers and inlined slices keep the Python source behaviour (no invented API)."""
    # Real bound_activity_description (session_activity.py:60-63).
    assert ACTIVITY_DESCRIPTION_MAX == 120
    assert real_bound_description(None) == ""
    assert real_bound_description("   padded label   ") == "padded label"
    assert len(real_bound_description("x" * 121)) == 120
    assert real_bound_description("x" * 121) == "x" * 119 + "\u2026"
    assert len(real_bound_description("\u00e9" * 121)) == 120  # code points, not bytes
    assert real_bound_description("x" * ACTIVITY_DESCRIPTION_MAX) == "x" * 120

    # Real provenance normalization / terminal classification (:24-73).
    assert [p.value for p in ActivityProvenance] == [
        "unknown",
        "agent.compression",
        "agent.compression_timeout",
        "agent.compression_cooldown",
        "agent.compression_turnhold",
    ]
    assert real_normalize(None) is ActivityProvenance.UNKNOWN
    assert real_normalize("bogus") is ActivityProvenance.UNKNOWN
    assert real_normalize("  agent.compression  ") is ActivityProvenance.AGENT_COMPRESSION
    assert real_is_terminal("agent.compression") is False
    assert real_is_terminal("agent.compression_timeout") is True
    assert real_is_terminal("agent.compression_cooldown") is True
    assert real_is_terminal("agent.compression_turnhold") is True

    # Real build_activity_snapshot (:97-118), with an injected clock.
    snap = real_build_snapshot(
        last_activity_at=997.0,
        last_activity_description="work",
        last_activity_provenance="unknown",
        now=1000.0,
    )
    assert snap["seconds_since_activity"] == 3.0
    assert snap["last_activity_ts"] == 997.0
    assert snap["description"] == "work"
    assert snap["provenance"] == "unknown"
    assert set(snap) == SNAPSHOT_KEYS
    empty = real_build_snapshot(last_activity_at=None, last_activity_description=None, now=1000.0)
    assert empty["seconds_since_activity"] is None
    assert empty["description"] == ""

    # Inlined cadence slice of _persist_session_activity_if_due (activity_tracking.py:110-115).
    assert SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS == 60.0
    assert persist_due(0.0, 5.0) is True  # never-persisted sentinel
    assert persist_due(9940.0, 9990.0) is False  # 50 s < 60 s
    assert persist_due(9940.0, 10000.0) is True  # strict `<` at exactly 60 s
    assert persist_due(1200.0, 1000.0) is False  # monotonic regression

    # Composed verdict (:83-89, :97-130): eligibility, then bypass, then cadence.
    base = {
        "generation": 1,
        "description": "working",
        "provenance": None,
        "force_persist": False,
        "session_id_present": True,
        "session_db_present": True,
        "last_persist_mono": 9940.0,
        "now_mono": 9990.0,
        "now": 1000.0,
        "last_activity_at": 997.0,
    }
    assert activity_verdict({**base, "session_id_present": False}) == "no_session"
    assert activity_verdict(base) == "rate_limited"
    assert activity_verdict({**base, "last_persist_mono": 0.0}) == "persist"
    assert activity_verdict({**base, "force_persist": True}) == "force_persist"
    assert activity_verdict({**base, "provenance": "agent.compression_turnhold"}) == "force_persist"
    assert writes_durable("force_persist") is True
    assert writes_durable("rate_limited") is False
    assert resets_window("force_persist") is True
    assert resets_window("persist") is False
    assert touch_outcome(base)["generation"] == 2
    assert touch_outcome(base)["abort_claim_cleared"] is True
    assert labels_after_turn(base)["provenance"] == "unknown"
    assert labels_after_turn(base)["activity_ts_kept"] is True
