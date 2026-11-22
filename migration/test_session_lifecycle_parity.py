"""Python-side freshness guard for the native ``session_lifecycle`` fixtures.

Re-computes every case from the pure mirrors in ``gen_session_lifecycle_fixtures``
(the cited ``runtime_session_lifecycle.py`` / ``run_agent_cache.py`` /
``agent_cache_pressure.py`` source lines over injected facts) and asserts the
committed fixture bytes still match. The Rust replay lives in
``rust/hermes_backend/tests/session_lifecycle_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_session_lifecycle_fixtures import (
    _KINDS,
    _RECOMPUTE,
    _SCOPE_BINDINGS,
    _VERDICTS,
    _build,
    _cases,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "session_lifecycle.json"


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
        "verdict": 8,
        "flush": 5,
        "scope": 5,
        "persistence": 3,
        "title_source": 2,
        "title_result": 2,
    }
    assert doc["schema"]["verdicts"] == list(_VERDICTS)
    assert doc["schema"]["scope_bindings"] == list(_SCOPE_BINDINGS)
    assert doc["schema"]["kinds"] == list(_KINDS)
    assert len({case["name"] for case in cases}) == len(cases)


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
