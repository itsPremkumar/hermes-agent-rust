"""Freshness guard for the generated Desktop boot-wave fixture.

Re-collects `migration/fixtures/gateway_desktop.json` with the pinned stdlib-only generator
(`gen_gateway_desktop_fixtures.py`) and asserts the committed bytes are unchanged. It also
mirrors the generator's fact/verdict shape allowlists independently (so a generator-side
drift cannot hide behind its own constant) and checks that the recorded shapes still match
the live Pydantic classes, constants and truthy set. The Rust replay lives in
`rust/hermes_backend/tests/gateway_desktop_parity.rs`; no gateway service is contacted.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_gateway_desktop_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_desktop.json"

# Mirrored here (not imported) so drift in the generator's allowlists is caught.
# sorted() normalises any set-derived ordering before comparison.
FACT_KEYS = {
    "setup.runtime_check": (
        "cfg_model_provider", "credentials_present", "exception_error", "exception_error_code",
        "missing_credentials_suffix", "model", "profile", "profile_exists", "provider",
        "provider_configured", "source", "startup_provider", "welcome_host",
    ),
    "free_tier.status": (
        "available", "challenge", "connector_nudge_due_in", "has_guest", "label",
        "mint_error", "mint_error_code", "mint_retry_after", "mint_retryable", "model",
        "notice_pending", "nudge_due_in", "trial_claimable",
    ),
    "config.show": ("api_key", "base_url", "config_path", "cwd", "max_turns_label", "model",
                    "toolsets", "verbose"),
    "model.options": ("canonical_providers", "current_model", "current_provider",
                      "excluded_providers", "providers", "routing_aggregators"),
    "profiles.list": ("bot_mode_protocol", "install_id", "profiles"),
    "plugins.list": ("plugins", "portable_mcp_servers", "toolsets"),
}
EXPECTED_KEYS = {
    "setup.runtime_check": tuple(gen.WIRE_FIELDS["SetupRuntimeCheckResult"]),
    "free_tier.status": tuple(gen.WIRE_FIELDS["FreeTierStatusResult"]),
    "config.show": ("sections",),
    "model.options": tuple(gen.WIRE_FIELDS["ModelOptionsResult"]),
    "profiles.list": tuple(gen.WIRE_FIELDS["ProfilesListResult"]),
    "plugins.list": tuple(gen.WIRE_FIELDS["PluginsListResult"]),
}
PROVIDER_FACT_KEYS = ("explicit", "is_current", "is_user_defined", "models", "name", "row",
                      "slug", "source")
CANONICAL_FACT_KEYS = ("name", "slug")
PROFILE_FACT_KEYS = tuple(gen.WIRE_FIELDS["ProfileRow"])
PLUGIN_FACT_KEYS = tuple(gen.WIRE_FIELDS["LegacyPluginRow"])
TOOLSET_FACT_KEYS = tuple(gen.WIRE_FIELDS["PluginToolsetRow"])


def _doc() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_gateway_desktop_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "gateway_desktop.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_gateway_desktop_allowlists_are_in_sync() -> None:
    assert set(gen.FACT_KEYS) == set(gen.METHODS) == set(FACT_KEYS)
    assert set(gen.EXPECTED_KEYS) == set(EXPECTED_KEYS)
    for method in gen.METHODS:
        assert sorted(gen.FACT_KEYS[method]) == sorted(FACT_KEYS[method]), method
        assert sorted(gen.EXPECTED_KEYS[method]) == sorted(EXPECTED_KEYS[method]), method


def test_gateway_desktop_fact_shapes_match_allowlist() -> None:
    doc = _doc()
    cases = doc["cases"]
    assert len(cases) >= 28
    assert len({case["name"] for case in cases}) == len(cases)
    covered: dict[str, set[str]] = {method: set() for method in gen.METHODS}
    for case in cases:
        method = case["method"]
        assert method in gen.METHODS, case["name"]
        assert sorted(case["facts"]) == sorted(FACT_KEYS[method]), case["name"]
        assert set(case["expected"]) <= set(EXPECTED_KEYS[method]), case["name"]
        covered[method].update(case["expected"])
        if method == "model.options":
            for row in case["facts"]["providers"]:
                assert sorted(row) == sorted(PROVIDER_FACT_KEYS), case["name"]
                assert set(row["row"]) <= set(gen.WIRE_FIELDS["ModelOptionProvider"]), case["name"]
            for row in case["facts"]["canonical_providers"]:
                assert sorted(row) == sorted(CANONICAL_FACT_KEYS), case["name"]
        if method == "profiles.list":
            for row in case["facts"]["profiles"]:
                assert sorted(row) == sorted(PROFILE_FACT_KEYS), case["name"]
        if method == "plugins.list":
            for row in case["facts"]["plugins"]:
                assert sorted(row) == sorted(PLUGIN_FACT_KEYS), case["name"]
            for row in case["facts"]["toolsets"]:
                assert sorted(row) == sorted(TOOLSET_FACT_KEYS), case["name"]
    for method in gen.METHODS:
        assert covered[method] == set(EXPECTED_KEYS[method]), method


def test_gateway_desktop_wire_shapes_counts_and_declines() -> None:
    doc = _doc()
    assert doc["meta"]["methods"] == gen.METHODS
    assert doc["meta"]["wire_shapes"] == gen.WIRE_FIELDS
    assert doc["meta"]["counts"]["cases"] == len(doc["cases"])
    counts = doc["meta"]["counts"]["by_method"]
    assert sum(counts.values()) == len(doc["cases"])
    assert set(counts) == set(gen.METHODS)
    assert all(count > 0 for count in counts.values())
    # The only declined methods are the typed method-not-found / invalid-params probes.
    assert len(gen.UNKNOWN_METHODS) >= 1
    assert all(name not in gen.METHODS for name in gen.UNKNOWN_METHODS)
    assert len(gen.DECLINES) >= 1
    assert all(name["method"] in gen.METHODS and name["params"] for name in gen.DECLINES)
    assert doc["meta"]["declines"] == gen.DECLINES


def test_gateway_desktop_secrets_never_reach_a_verdict() -> None:
    # config.show's whole job is to mask the injected credential; no raw tail may survive.
    for case in _doc()["cases"]:
        if case["method"] != "config.show":
            continue
        text = json.dumps(case["expected"])
        raw = case["facts"]["api_key"]
        if len(raw) > 4:
            assert raw not in text, case["name"]
            assert "****" in text, case["name"]
        else:
            assert "(not set)" in text, case["name"]


def test_gateway_desktop_set_derived_order_is_normalized() -> None:
    for case in _doc()["cases"]:
        if case["method"] != "plugins.list":
            continue
        servers = case["expected"]["portable_mcp_servers"]
        assert servers == sorted(set(servers)), case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
