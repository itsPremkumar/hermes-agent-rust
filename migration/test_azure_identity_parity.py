"""Fixture-freshness check for the azure-identity Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/azure_identity_parity.rs`` replays
``migration/fixtures/azure_identity.json``. This test keeps that file honest
against the pinned Python source of truth: every recorded verdict is recomputed
by calling the real helpers in ``agent/azure_identity_adapter.py`` with all
impure seams injected by ``gen_azure_identity_fixtures.py``.
"""

from __future__ import annotations

import json
from pathlib import Path

import migration.gen_azure_identity_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "azure_identity.json"


def _recorded() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert gen.collect() == _recorded(), (
        "azure_identity.json is stale -- regenerate with gen_azure_identity_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    assert len(cases) == 25
    assert len({case["name"] for case in cases}) == len(cases)
    verdict_keys = {
        "config_from_dict",
        "resolved_config",
        "credential",
        "credential_route",
        "env_sources",
        "install_failure",
        "has_credentials",
        "describe",
        "is_token_provider",
        "bearer",
        "stripped_headers",
        "injected_headers",
    }
    assert all(set(case["expected"]) == verdict_keys for case in cases)
    # The verdicts must stay free of usable credentials: only obvious placeholders.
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
