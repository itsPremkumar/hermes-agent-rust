"""Freshness guard for the generated boot-burst fixture.

Re-collects `migration/fixtures/gateway_boot.json` with the pinned stdlib-only generator
(`gen_gateway_boot_fixtures.py`) and asserts the committed bytes are unchanged. It also
mirrors the generator's fact/verdict shape allowlists independently (so a generator-side
drift cannot hide behind its own constant) and checks that the recorded shapes still match
the live Pydantic classes and CLI catalog mirror. The Rust replay lives in
`rust/hermes_backend/tests/gateway_boot_parity.rs`; no gateway service is contacted.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_gateway_boot_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_boot.json"

# Mirrored here (not imported) so drift in the generator's allowlists is caught.
# sorted() normalises any set-derived ordering before comparison.
FACT_KEYS = {
    "runtime.describe": (
        "authority_epoch", "capabilities", "instance_id", "model", "profile_id",
        "session_authority", "session_create_parameters", "session_create_sources", "skin",
        "toolsets",
    ),
    "commands.catalog": ("entries", "plugin_discovery_error", "warning"),
    "setup.status": (
        "error", "error_code", "free_tier_account", "free_tier_route", "inference_provider",
        "other_providers", "profile", "profile_exists", "provider_configured", "ready",
        "record_present", "retry_after", "retryable",
    ),
    "session.create": ("info", "messages", "session_id", "stored_session_id"),
    "config.get": ("config",),
    "wake.start": (
        "available", "capture", "enabled", "frame_length", "hint", "owner_present",
        "owner_surface", "phrase", "provider", "sample_rate", "surface_enabled",
    ),
}
EXPECTED_KEYS = {
    "runtime.describe": ("authority_epoch", "capabilities", "instance_id", "profile_id",
                         "session_create", "skin"),
    "commands.catalog": ("pairs", "sub", "canon", "commands", "categories", "skills",
                         "skill_count", "warning", "plugin_discovery_error", "plugin_commands"),
    "setup.status": tuple(gen.WIRE_FIELDS["SetupStatusResult"]),
    "session.create": tuple(gen.WIRE_FIELDS["SessionCreateResult"]),
    "config.get": ("config",),
    "wake.start": tuple(gen.WIRE_FIELDS["WakeStartResult"]),
}
ENTRY_KEYS = ("name", "description", "category", "aliases", "args_hint", "visible")
SEED_KEYS = ("role", "content", "text", "display_kind")


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["cases"]


def test_gateway_boot_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "gateway_boot.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_gateway_boot_allowlists_are_in_sync() -> None:
    assert set(gen.FACT_KEYS) == set(gen.METHODS) == set(FACT_KEYS)
    assert set(gen.EXPECTED_KEYS) == set(EXPECTED_KEYS)
    for method in gen.METHODS:
        assert sorted(gen.FACT_KEYS[method]) == sorted(FACT_KEYS[method]), method
        assert sorted(gen.EXPECTED_KEYS[method]) == sorted(EXPECTED_KEYS[method]), method


def test_gateway_boot_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert len(cases) >= 20
    assert len({case["name"] for case in cases}) == len(cases)
    covered: dict[str, set[str]] = {method: set() for method in gen.METHODS}
    for case in cases:
        method = case["method"]
        assert method in gen.METHODS, case["name"]
        assert sorted(case["facts"]) == sorted(FACT_KEYS[method]), case["name"]
        assert set(case["expected"]) <= set(EXPECTED_KEYS[method]), case["name"]
        covered[method].update(case["expected"])
        for entry in case["facts"].get("entries", []):
            assert sorted(entry) == sorted(ENTRY_KEYS), case["name"]
        for seed in case["facts"].get("messages", []):
            assert sorted(seed) == sorted(SEED_KEYS), case["name"]
    for method in gen.METHODS:
        assert covered[method] == set(EXPECTED_KEYS[method]), method


def test_gateway_boot_wire_shapes_and_counts() -> None:
    doc = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert doc["meta"]["methods"] == gen.METHODS
    assert doc["meta"]["wire_shapes"] == gen.WIRE_FIELDS
    assert doc["meta"]["counts"]["cases"] == len(doc["cases"])
    counts = doc["meta"]["counts"]["by_method"]
    assert sum(counts.values()) == len(doc["cases"])
    assert set(counts) == set(gen.METHODS)
    assert all(count > 0 for count in counts.values())
    # The only declined methods in the fixture are the typed method-not-found probes.
    assert len(gen.UNKNOWN_METHODS) >= 1
    assert all(name not in gen.METHODS for name in gen.UNKNOWN_METHODS)
    # No raw secret value from an injected config may survive into a verdict.
    for case in doc["cases"]:
        if case["method"] == "config.get":
            text = json.dumps(case["expected"])
            for forbidden in ("sk-should-not-appear", "raw-token-must-not-appear",
                              "sk-live-secret"):
                assert forbidden not in text, (case["name"], forbidden)


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
