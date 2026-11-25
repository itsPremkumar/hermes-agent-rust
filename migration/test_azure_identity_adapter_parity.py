"""Fixture-freshness check for the azure-identity-adapter Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/azure_identity_adapter_parity.rs`` replays
``migration/fixtures/azure_identity_adapter.json``. This test keeps that file
honest against the pinned Python source of truth: every recorded verdict is
recomputed by calling the real helpers in ``agent/azure_identity_adapter.py``
with all impure seams injected by ``gen_azure_identity_adapter_fixtures.py``.
"""

from __future__ import annotations

import json
from pathlib import Path

import migration.gen_azure_identity_adapter_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "azure_identity_adapter.json"

# Open maps inside the fact shape: their keys come from the fixture author, not
# from a fixed schema, so only the container type is pinned here.
OPEN_MAPS = {
    ("config", "data"),
    ("env", "scoped"),
    ("env", "process"),
    ("headers", "headers"),
}


def _recorded() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert gen.collect() == _recorded(), (
        "azure_identity_adapter.json is stale -- regenerate with gen_azure_identity_adapter_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    assert len(cases) == len(gen.CASES)
    assert len({case["name"] for case in cases}) == len(cases)
    assert all(set(case["expected"]) == gen.VERDICT_KEYS for case in cases)


def test_fact_shape_allowlist_in_sync() -> None:
    """Every recorded fact must match the generator's allowlist exactly.

    Keeping this in lockstep with ``gen.FACT_SHAPE`` catches both a dropped fact
    and a typo'd new one the moment a fixture is regenerated.
    """
    cases = _recorded()
    for case in cases:
        facts = case["facts"]
        assert set(facts) == set(gen.FACT_SHAPE), case["name"]
        for section, allowed in gen.FACT_SHAPE.items():
            value = facts[section]
            if allowed is None:
                # Scalar fact (home_override): any JSON scalar is accepted.
                assert not isinstance(value, (dict, list)), case["name"]
                continue
            assert set(value) == allowed, (case["name"], section)
            for key, sub in value.items():
                if (section, key) in OPEN_MAPS:
                    # Python does `data or {}` / `(mapping.get(name) or "")`,
                    # so an open map is either an object or null.
                    assert sub is None or isinstance(sub, dict), (case["name"], section, key)


def test_no_usable_credentials_in_fixture() -> None:
    cases = _recorded()
    assert {case["expected"]["credential"].get("arg") for case in cases} <= {
        None,
        "",
        gen.PLACEHOLDER_SECRET,
        gen.PLACEHOLDER_FILE,
        gen.PLACEHOLDER_CLIENT,
    }
    assert all(
        "fake" in token or "placeholder" in token
        for case in cases
        for token in (
            case["expected"]["bearer"].get("ok", ""),
            case["expected"]["injected_headers"].get("Authorization", "Bearer ").removeprefix("Bearer "),
        )
        if token
    )
