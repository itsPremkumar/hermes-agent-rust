"""Python-side freshness guard for the native ``session_retention`` fixtures.

Re-computes every case from the pure mirrors in ``gen_session_retention_fixtures``
(the cited ``session_retention.py`` source lines over injected facts; ages come from
the REAL ``_seconds_since``) and asserts the committed fixture bytes still match.
The Rust replay lives in ``rust/hermes_backend/tests/session_retention_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_session_retention_fixtures import (
    _KINDS,
    _RECOMPUTE,
    _VACUUM_DECISIONS,
    _build,
    _cases,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "session_retention.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    return _RECOMPUTE[case["kind"]](case["input"])


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 25
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in _KINDS}
    assert counts == {
        "seconds_since": 5,
        "normalize_ids": 3,
        "primary": 2,
        "prune": 10,
        "archive_throttle": 3,
        "archive_criteria": 2,
    }
    assert doc["schema"]["kinds"] == list(_KINDS)
    assert doc["schema"]["vacuum_decisions"] == list(_VACUUM_DECISIONS)
    assert len({case["name"] for case in cases}) == len(cases)


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
