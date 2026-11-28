"""Python-side freshness guard for the native ``gateway_delegation`` fixtures.

``gen_gateway_delegation_fixtures`` parses the REAL Python sources with ``ast`` and asserts every
pinned constant/key set and decision-bearing source segment, then computes each verdict with a
pure mirror. This guard re-runs that generator, asserts the committed fixture bytes still match,
and recomputes every case from its injected facts (no clock/env/process/store reads, no hermes
imports, no user state). The Rust replay lives in
``rust/hermes_backend/tests/gateway_delegation_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_delegation_fixtures import (
    CONTROL_ACTIONS,
    DEFAULT_MAX_CONCURRENT_CHILDREN,
    HEARTBEAT_INTERVAL_S,
    MIRRORS,
    STALE_CYCLES_IDLE,
    STALE_CYCLES_IN_TOOL,
    STALL_GRACE_SECONDS,
    SUBAGENT_SNAPSHOT_FIELDS,
    TAIL_BYTES,
    _build,
    _cases,
    assert_source_shapes,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_delegation.json"

EXPECTED_COUNTS = {
    "spawn": 8,
    "run_mode": 8,
    "lineage": 9,
    "stall": 6,
    "adoption": 7,
    "credential": 7,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_source_shapes_still_hold() -> None:
    assert_source_shapes()


def test_counts_and_schema() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == sum(EXPECTED_COUNTS.values()) == 45
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in EXPECTED_COUNTS}
    assert counts == EXPECTED_COUNTS
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names)
    defaults = doc["schema"]["defaults"]
    assert defaults["max_concurrent_children"] == DEFAULT_MAX_CONCURRENT_CHILDREN
    assert defaults["heartbeat_interval_s"] == HEARTBEAT_INTERVAL_S
    assert defaults["stale_cycles_idle"] == STALE_CYCLES_IDLE
    assert defaults["stale_cycles_in_tool"] == STALE_CYCLES_IN_TOOL
    assert defaults["stall_grace_seconds"] == STALL_GRACE_SECONDS
    assert defaults["tail_bytes"] == TAIL_BYTES
    assert defaults["capabilities"] == list(CONTROL_ACTIONS)
    assert defaults["snapshot_fields"] == list(SUBAGENT_SNAPSHOT_FIELDS)
    # The two staleness sources agree (continuous seconds == cycles * heartbeat interval).
    assert STALE_CYCLES_IDLE * HEARTBEAT_INTERVAL_S == defaults["stale_idle_seconds"]
    assert STALE_CYCLES_IN_TOOL * HEARTBEAT_INTERVAL_S == defaults["stale_in_tool_seconds"]


def test_whole_fixture_matches_generator() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        mirror = MIRRORS[case["kind"]]
        assert mirror(case["facts"]) == case["expected"], case["name"]


def test_generator_cases_match_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
