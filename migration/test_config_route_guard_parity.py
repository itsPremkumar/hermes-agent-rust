"""Python-side freshness guard for the config-route-guard fixtures.

Re-computes every recorded output from the pinned Python source of truth via
`gen_config_route_guard_fixtures.collect()` and asserts it still matches
`fixtures/config_route_guard.json`. The Rust side replays the same JSON in
`rust/hermes_config/tests/config_route_guard_parity.rs`, so neither half can
silently drift from the other.
"""

from __future__ import annotations

import json

from gen_config_route_guard_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "config_route_guard.json is stale — regenerate with gen_config_route_guard_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    cases = data["cases"]
    assert 15 <= len(cases) <= 25
    assert len(cases) == 24
    assert data["source_function"] == "hermes_cli.config_route_guard"
    assert len(data["helpers"]) == 6


def test_case_names_are_unique_and_no_secrets_recorded() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    names = [case["name"] for case in data["cases"]]
    assert len(names) == len(set(names))
    blob = OUT.read_text(encoding="utf-8")
    for secret_marker in ("sk-", "API_KEY=", "TELEGRAM_TOKEN", "BEARER ", "${"):
        assert secret_marker not in blob, secret_marker


def test_every_case_has_a_complete_verdict() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    fields = {
        "old_route", "new_route", "route_changed", "bare_custom_same_origin",
        "clear_credentials", "cleared_fields", "url", "carried_url",
        "drop_base_url", "drop_credential_fields", "same_endpoint",
    }
    for case in data["cases"]:
        expected = case["expected"]
        assert set(expected) == fields, case["name"]
        assert len(expected["old_route"]) == 2 and len(expected["new_route"]) == 2
        if expected["clear_credentials"]:
            assert expected["route_changed"], case["name"]
        assert not (expected["carried_url"] and expected["drop_base_url"]), case["name"]
        assert not (expected["carried_url"] and expected["same_endpoint"]), case["name"]
