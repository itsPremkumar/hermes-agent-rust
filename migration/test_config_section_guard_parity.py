"""Python-side freshness guard for the config-section-guard fixtures.

Re-computes every recorded output from the pinned Python source of truth via
`gen_config_section_guard_fixtures.collect()` and asserts it still matches
`fixtures/config_section_guard.json`. The Rust side replays the same JSON in
`rust/hermes_config/tests/config_section_guard_parity.rs`, so neither half can
silently drift from the other.
"""

from __future__ import annotations

import json

from gen_config_section_guard_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "config_section_guard.json is stale — regenerate with gen_config_section_guard_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    cases = data["cases"]
    assert len(cases) == 25
    assert data["source_function"] == "hermes_cli.config_section_guard._guard_section_overwrite"


def test_case_names_are_unique_and_no_secrets_recorded() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    names = [case["name"] for case in data["cases"]]
    assert len(names) == len(set(names))
    blob = OUT.read_text(encoding="utf-8")
    for secret_marker in ("sk-", "API_KEY=", "TELEGRAM_TOKEN", "BEARER "):
        assert secret_marker not in blob, secret_marker


def test_every_case_has_a_complete_verdict() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    for case in data["cases"]:
        expected = case["expected"]
        assert set(expected) == {"returned_key", "stdout", "stderr", "exit_code"}
        fatal = expected["exit_code"] == 1
        assert (expected["returned_key"] is None) is fatal, case["name"]
        assert bool(expected["stderr"]) is fatal, case["name"]
        assert not (fatal and expected["stdout"]), case["name"]
