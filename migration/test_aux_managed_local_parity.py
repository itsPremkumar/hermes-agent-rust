"""Fixture-freshness check for the managed-local auxiliary Rust parity replay.

The Rust integration test in
``rust/hermes_core/tests/aux_managed_local_parity.rs`` replays
``migration/fixtures/aux_managed_local.json``. This test keeps that file honest
against the pinned Python source of truth: every recorded verdict is recomputed
by calling the real helpers in ``agent/auxiliary_managed_local.py`` with all
impure seams (state-file read, monotonic clock, cache) injected by
``gen_aux_managed_local_fixtures.py``.
"""

from __future__ import annotations

import json
from pathlib import Path

import migration.gen_aux_managed_local_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_managed_local.json"

_SCALAR_KEYS = set(gen.FACT_SHAPE)
_SECRET_MARKERS = ("api_key", "secret", "password", "token", "authorization")


def _recorded() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert gen.collect() == _recorded(), (
        "aux_managed_local.json is stale -- regenerate with gen_aux_managed_local_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    assert len(cases) == len(gen.CASES)
    assert len({case["name"] for case in cases}) == len(cases)
    assert all(set(case["expected"]) == gen.VERDICT_KEYS for case in cases)
    assert all(set(case) == {"name", "facts", "expected"} for case in cases)


def test_fact_shape_allowlist_in_sync() -> None:
    """Every recorded fact must match the generator's allowlist exactly.

    Keeping this in lockstep with ``gen.FACT_SHAPE`` catches both a dropped fact
    and a typo'd new one the moment a fixture is regenerated.
    """
    cases = _recorded()
    assert _SCALAR_KEYS == set(gen.FACT_SHAPE)
    for case in cases:
        facts = case["facts"]
        assert set(facts) == _SCALAR_KEYS, case["name"]
        for key in _SCALAR_KEYS:
            assert not isinstance(facts[key], (dict, list)), (case["name"], key)


def test_no_real_secrets_in_fixture() -> None:
    cases = _recorded()
    for case in cases:
        blob = json.dumps(case).lower()
        assert not any(marker in blob for marker in _SECRET_MARKERS), case["name"]
