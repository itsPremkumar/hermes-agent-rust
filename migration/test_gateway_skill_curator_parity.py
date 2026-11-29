"""Freshness guard for the skill-curator / bundles / hub fixture.

Re-reads the pinned Python source via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with
the stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_skill_curator_parity.rs``. Freshness only
— no crate build, filesystem walk, environment read, clock or network.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_skill_curator_fixtures import (  # noqa: E402
    BUNDLE_KEYS,
    BUNDLE_VERDICT_KEYS,
    CACHE_KEYS,
    CACHE_VERDICT_KEYS,
    CATALOG_KEYS,
    CATALOG_VERDICT_KEYS,
    DISABLE_KEYS,
    DISABLE_VERDICT_KEYS,
    DIGEST_KEYS,
    DIGEST_VERDICT_KEYS,
    ESSENTIAL_SKILL,
    FACT_KEYS,
    HUB_DEDUPE_KEYS,
    HUB_KEYS,
    HUB_VERDICT_KEYS,
    INTERVAL_KEYS,
    INTERVAL_VERDICT_KEYS,
    MERGE_KEYS,
    MERGE_VERDICT_KEYS,
    SEED_SUMMARY,
    USAGE_KEYS,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_skill_curator.json"

_FAIL_CLOSED = frozenset({"hub_install_community_dangerous_blocked"})


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == "hermes-gateway-skill-curator-v1"
    assert data["seed_summary"] == SEED_SUMMARY
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("agent/curator.py")
    assert "hermes_core::skill_curator" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 32 <= len(recorded) <= 48
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        assert tuple(case["input"]["interval"]) == INTERVAL_KEYS, name
        assert tuple(case["input"]["digest"]) == DIGEST_KEYS, name
        assert tuple(case["input"]["disabled"]) == DISABLE_KEYS, name
        assert tuple(case["input"]["cache"]) == CACHE_KEYS, name
        assert tuple(case["expected"]["interval"]) == INTERVAL_VERDICT_KEYS, name
        assert tuple(case["expected"]["digest"]) == DIGEST_VERDICT_KEYS, name
        assert tuple(case["expected"]["hub_dedupe"]) == HUB_DEDUPE_KEYS, name
        assert tuple(case["expected"]["bundles"]) == BUNDLE_VERDICT_KEYS, name
        assert tuple(case["expected"]["catalog"]) == CATALOG_VERDICT_KEYS, name
        assert tuple(case["expected"]["disabled"]) == DISABLE_VERDICT_KEYS, name
        assert tuple(case["expected"]["hub"]) == HUB_VERDICT_KEYS, name
        assert tuple(case["expected"]["merge"]) == MERGE_VERDICT_KEYS, name
        assert tuple(case["expected"]["cache"]) == CACHE_VERDICT_KEYS, name
        for key in ("usages", "bundles", "catalog", "hub", "merge_candidates"):
            shape = {
                "usages": USAGE_KEYS,
                "bundles": BUNDLE_KEYS,
                "catalog": CATALOG_KEYS,
                "hub": HUB_KEYS,
                "merge_candidates": MERGE_KEYS,
            }[key]
            for item in case["input"][key]:
                assert tuple(item) == shape, (name, key)


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_python_defaults_and_pinned_markers() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["interval_enabled_due"]["config"] == {
        "stale_after_days": 14.0,
        "archive_after_days": 30.0,
        "min_idle_hours": 2.0,
        "interval_hours": 168.0,
    }
    assert by_name["interval_first_sight_seeded"]["interval"]["seeded"] is True
    assert by_name["interval_first_sight_seeded"]["interval"]["reason"] == "first_sight_seeded"
    assert by_name["interval_custom_threshold"]["interval"]["interval_hours"] == 6.0
    assert by_name["interval_bad_config_fallback"]["interval"]["interval_hours"] == 168.0
    assert ESSENTIAL_SKILL == "hermes-agent"
    assert by_name["disabled_global_platform_union"]["disabled"]["disabled"] == [
        "global-one",
        "platform-one",
    ]


def test_fail_closed_and_cache_boundary_vocabulary() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert _FAIL_CLOSED <= by_name.keys()
    for name in _FAIL_CLOSED:
        install = by_name[name]["hub"]["installs"][0]
        assert install["decision"] == "block", name
        assert "--force does not override" in install["reason"], name

    for expected in by_name.values():
        # Catalog churn refetches maps/catalogs only — never the cached prefix or toolsets.
        assert expected["prefix_stable"] is True
        assert expected["system_prompt_cache_invalidated"] is False
        assert expected["toolsets_changed"] is False
        assert expected["injection_role"] == "user"
        cache = expected["cache"]
        assert cache["prefix_stable"] is True
        assert cache["system_prompt_cache_invalidated"] is False
        assert cache["toolsets_changed"] is False
        assert cache["injection_role"] == "user"
        assert cache["catalog_refetched"] == cache["command_map_refreshed"]

    assert by_name["cache_bundle_churn_refetch_only"]["cache"]["reasons"] == ["digest:changed"]
    assert by_name["cache_hub_update_refetch_only"]["cache"]["reasons"] == [
        "hub:update_available"
    ]
    assert by_name["cache_stable_all"]["cache"]["catalog_refetched"] is False
    assert by_name["cache_explicit_reload"]["cache"]["reasons"] == ["reload:forced"]
    assert by_name["digest_reorder_is_stable"]["digest"]["changed"] is False
    assert by_name["hub_dedupe_trust_precedence"]["hub_dedupe"]["duplicates"] == ["x/skill"]
    assert by_name["bundle_wins_over_skill"]["bundles"]["resolutions"][0]["source"] == "bundle"


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in ("OPENAI_API_KEY", "api_key", "C:\\Users", "os.environ", "~/.hermes"):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
