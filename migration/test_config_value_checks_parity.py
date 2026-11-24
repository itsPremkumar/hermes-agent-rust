"""Python-side freshness guard for the config-value-checks fixtures.

Re-computes every recorded output from the pinned Python source of truth via
`gen_config_value_checks_fixtures.collect()` and asserts it still matches
`fixtures/config_value_checks.json`. The Rust side replays the same JSON in
`rust/hermes_contracts/tests/config_value_checks_parity.rs`, so neither half can
silently drift from the other.
"""

from __future__ import annotations

import json

from gen_config_value_checks_fixtures import OUT, SECTIONS, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "config_value_checks.json is stale — regenerate with gen_config_value_checks_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    expected = {
        "timezone_cases": 8,
        "container_slots_cases": 3,
        "quoted_containers_cases": 6,
        "verdict_cases": 3,
    }
    for section, count in expected.items():
        assert len(data[section]) == count, section
    assert sum(len(data[section]) for section in SECTIONS) == 20


def test_case_names_are_unique_and_no_secrets_recorded() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    names = [case["name"] for section in SECTIONS for case in data[section]]
    assert len(names) == len(set(names))
    blob = OUT.read_text(encoding="utf-8")
    for secret_marker in ("sk-", "API_KEY=", "TELEGRAM_TOKEN", "BEARER "):
        assert secret_marker not in blob, secret_marker
