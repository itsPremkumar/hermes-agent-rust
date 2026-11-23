"""Fixture-freshness check for the F3 billing-links Rust parity replay.

The Rust integration test in
``rust/hermes_contracts/tests/billing_links_parity.rs`` replays
``migration/fixtures/billing_links.json`` byte-for-byte. This test keeps the
file honest against the pinned `agent/billing_links.py` + `utils/urls.py`:
every expected value is recomputed from the real pure helpers (with the one
impure Nous-URL collaborator injected), with no network, clock or env reads.
"""

from __future__ import annotations

import json

from gen_billing_links_fixtures import OUT, _SECTIONS, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    assert collect() == recorded, "billing_links.json is stale — regenerate with gen_billing_links_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    assert len(data["host_cases"]) == 5
    assert len(data["nous_route_cases"]) == 4
    assert len(data["link_cases"]) == 5
    assert len(data["block_cases"]) == 8
    assert sum(len(data[section]) for section in _SECTIONS) == 22


def test_case_names_unique_and_no_real_secrets() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    names = [case["name"] for section in _SECTIONS for case in data[section]]
    assert len(names) == len(set(names))
    # Only the deterministic fake portal URL is ever injected; no real tokens
    # or credentials appear anywhere in the fixture.
    text = OUT.read_text(encoding="utf-8")
    for marker in ("sk-", "Bearer ", "api_key", "apikey", "secret"):
        assert marker not in text
