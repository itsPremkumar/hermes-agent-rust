"""Fixture-freshness check for the lineage-adoption Rust parity replay.

The Rust integration test in
``rust/hermes_backend/tests/lineage_adoption_parity.rs`` replays
``migration/fixtures/lineage_adoption.json`` byte-for-byte. This test keeps that
file honest against the pinned Python: it re-runs every recorded case (with
fake stores that return injected counts) and checks the pinned constant and
default the port claims to preserve.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_lineage_adoption_fixtures as gen  # noqa: E402
import lineage_adoption as la  # noqa: E402

FIXTURE = gen.OUT
_GROUPS = ("result_dicts", "import_entries", "verdicts")


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert gen.collect() == _fixtures(), (
        "lineage_adoption.json is stale — regenerate with gen_lineage_adoption_fixtures.py"
    )


def test_fixture_case_count_is_bounded() -> None:
    recorded = _fixtures()
    total = sum(len(recorded[group]) for group in _GROUPS)
    assert 15 <= total <= 25, f"case count = {total}"
    for group in _GROUPS:
        ids = [case["id"] for case in recorded[group]]
        assert len(ids) == len(set(ids)), f"duplicate ids in {group}"


def test_pinned_python_contract_still_holds() -> None:
    import inspect

    assert la.END_REASON_ADOPTED == "adopted_by_profile"
    assert inspect.signature(la.adopt_session_lineage).parameters["retire_donor"].default is True


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
