"""Python-side freshness guard for the config-diagnostics fixtures.

Re-computes every recorded output from the pinned Python source of truth via
`gen_config_diagnostics_fixtures.collect()` and asserts it still matches
`fixtures/config_diagnostics.json`. The Rust side replays the same JSON in
`rust/hermes_contracts/tests/config_diagnostics_parity.rs`, so neither half can
silently drift from the other.
"""

from __future__ import annotations

import json

from gen_config_diagnostics_fixtures import OUT, collect

_SECTIONS = ("voice_cases", "toolset_cases", "platform_cases", "full_cases")


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "config_diagnostics.json is stale — regenerate with gen_config_diagnostics_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    assert len(data["voice_cases"]) == 8
    assert len(data["toolset_cases"]) == 9
    assert len(data["platform_cases"]) == 4
    assert len(data["full_cases"]) == 4
    assert sum(len(data[section]) for section in _SECTIONS) == 25


def test_case_names_are_unique_and_facts_are_complete() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    names = [case["name"] for section in _SECTIONS for case in data[section]]
    assert len(names) == len(set(names))
    required = {
        "config",
        "valid_toolsets",
        "allowed_toolsets",
        "platform_defaults",
        "known_platforms",
        "registered_platforms",
        "bundled_platforms",
        "disabled_plugins",
        "env_values",
    }
    for section in _SECTIONS:
        for case in data[section]:
            assert set(case["facts"]) == required, case["name"]
