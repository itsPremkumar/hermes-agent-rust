"""Python-side freshness guard for the provider-projection fixtures.

Re-computes every recorded case by driving the pinned Python
``splice_provider_projection`` (via the same pure sink used by the generator) and
asserts the fixture still matches. The Rust side replays the same JSON in
``rust/hermes_providers/tests/provider_projection_parity.rs``, so the two halves
cannot silently drift apart.
"""

from __future__ import annotations

import json

from gen_provider_projection_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, (
        "provider_projection.json is stale — regenerate with gen_provider_projection_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    cases = data["cases"]
    assert len(cases) == 25
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names)
    assert {case["expected"]["verdict"] for case in cases} == {
        "noop",
        "rows",
        "tick",
        "rows_and_tick",
    }
