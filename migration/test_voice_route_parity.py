"""Python-side freshness guard for the native ``voice_route`` fixtures.

Re-computes every case from the pinned helpers in ``gen_voice_route_fixtures`` (the genuinely
pure ``agent/voice_turn_route.py`` helpers are imported there and called directly; the impure
``begin_voice_turn_route`` decision glue is an input-injected mirror) and asserts the committed
fixture bytes still match. The Rust replay lives in
``rust/hermes_backend/tests/voice_route_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_voice_route_fixtures import (
    REASON_CONTEXT_TOO_LARGE,
    REASON_PROVIDER_NOT_CONFIGURED,
    REASONING_FLOOR_EFFORT,
    TASK,
    _build,
    _cases,
    _decide,
    _fits_of,
    _lowest_effort_of,
    _route_target_of,
    _session_own_of,
    _voice_reasoning_of,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "voice_route.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    kind = case["kind"]
    facts = case["input"]
    if kind == "route_target":
        return _route_target_of(facts)
    if kind == "fits":
        return _fits_of(facts)
    if kind == "lowest_effort":
        return _lowest_effort_of(facts)
    if kind == "voice_reasoning":
        return _voice_reasoning_of(facts, facts["effort"])
    if kind == "session_view":
        return _session_own_of({"snapshot": facts["snapshot"], "reasoning_config": facts["reasoning_config"]})
    if kind == "decide":
        return _decide(facts)
    raise AssertionError(f"unknown case kind {kind}")


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 25
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in
              ("route_target", "fits", "lowest_effort", "voice_reasoning", "session_view", "decide")}
    assert counts == {"route_target": 6, "fits": 3, "lowest_effort": 5,
                      "voice_reasoning": 3, "session_view": 2, "decide": 6}
    assert doc["schema"]["task"] == TASK == "voice_chat"
    assert doc["schema"]["reasoning_floor_effort"] == REASONING_FLOOR_EFFORT == "low"
    assert doc["schema"]["reason_provider_not_configured"] == REASON_PROVIDER_NOT_CONFIGURED
    assert doc["schema"]["reason_context_too_large"] == REASON_CONTEXT_TOO_LARGE
    assert len({case["name"] for case in cases}) == len(cases)


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
