"""Python-side freshness guard for the empty-response-guard fixtures.

Re-computes every recorded case by driving the pinned Python source of truth
(``agent.empty_response_guard.py`` functions with injected facts, plus the
pure retry gate transcribed from ``turn_empty_response.py``) and asserts the
fixture still matches. The Rust side replays the same JSON in
``rust/hermes_providers/tests/empty_response_guard_parity.rs``, so the two
halves cannot silently drift apart.
"""

from __future__ import annotations

import json

from gen_empty_response_guard_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, (
        "empty_response_guard.json is stale — regenerate with "
        "gen_empty_response_guard_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    cases = data["cases"]
    assert len(cases) == 25
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names)
    assert {case["expected"]["verdict"] for case in cases} == {
        "not_candidate",
        "abort_deterministic",
        "abort_budget_exhausted",
        "retry_full",
        "retry_reduced",
    }
