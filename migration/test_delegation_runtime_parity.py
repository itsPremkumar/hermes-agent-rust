"""Python-side freshness guard for the native ``delegation_runtime`` fixtures.

Re-computes every case from the pinned pure helpers in
``gen_delegation_runtime_fixtures`` (no clock/env/process reads, no hermes imports, no user
state) and asserts the committed fixture bytes still match. The Rust replay lives in
``rust/hermes_backend/tests/delegation_runtime_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_delegation_runtime_fixtures import (
    HEARTBEAT_MIN_MS,
    _build,
    _cases,
    _run_heartbeat,
    _slot_allocator,
    _stop_fanout,
    _units_of,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "delegation_runtime.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    """Recompute a case's expected output from its injected inputs, keyed by kind."""
    kind = case["kind"]
    data = case["input"]
    if kind == "units_of":
        return _units_of(data["facts"], data["independent_completions"])
    if kind == "slot":
        return _slot_allocator(data["max_concurrent"], data["ops"])
    if kind == "heartbeat":
        return _run_heartbeat(data["initial"], data["interval_ms"], data["ticks"])
    if kind == "stop":
        return _stop_fanout(data["children"], data["explicit_stop"])
    raise AssertionError(f"unknown case kind {kind}")


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 18
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in
              ("units_of", "slot", "heartbeat", "stop")}
    assert counts == {"units_of": 7, "slot": 5, "heartbeat": 3, "stop": 3}
    assert doc["schema"]["heartbeat_min_ms"] == HEARTBEAT_MIN_MS
    assert len({case["name"] for case in cases}) == len(cases)


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
