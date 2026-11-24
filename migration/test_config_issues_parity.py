"""Python-side freshness guard for the config-issues fixtures.

Re-computes every recorded output from the pinned Python source of truth via
`gen_config_issues_fixtures.collect()` and asserts it still matches
`fixtures/config_issues.json`. The Rust side replays the same JSON in
`rust/hermes_contracts/tests/config_issues_parity.rs`, so neither half can
silently drift from the other.
"""

from __future__ import annotations

import json

from gen_config_issues_fixtures import OUT, SECTIONS, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "config_issues.json is stale — regenerate with gen_config_issues_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    expected = {
        "require_cases": 4,
        "entry_list_cases": 4,
        "custom_providers_cases": 4,
        "fallback_model_cases": 4,
        "structure_cases": 5,
        "rendering_cases": 4,
    }
    for section, count in expected.items():
        assert len(data[section]) == count, section
    assert sum(len(data[section]) for section in SECTIONS) == 25


def test_case_names_are_unique_and_no_secrets_recorded() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    names = [case["name"] for section in SECTIONS for case in data[section]]
    assert len(names) == len(set(names))
    blob = OUT.read_text(encoding="utf-8")
    for secret_marker in ("sk-", "API_KEY=", "TELEGRAM_TOKEN", "BEARER "):
        assert secret_marker not in blob, secret_marker
