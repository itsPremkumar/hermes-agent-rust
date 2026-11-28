"""Freshness guard for the tool-schema / registry-gating decision core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_tool_catalog_fixtures.py`` and compares it with the committed
``migration/fixtures/gateway_tool_catalog.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_tool_catalog_parity.rs`` (module
``rust/hermes_backend/src/gateway_tool_catalog.rs``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_tool_catalog_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_tool_catalog.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_47_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-tool-catalog-v1"
    assert "no env/fs/clock" in data["partial"]
    assert any("reused, not duplicated" in src for src in data["source"])
    assert len(cases) == 47
    assert len({case["id"] for case in cases}) == 47  # unique ids

    # Every case carries the full typed fact set and the full composed verdict.
    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == {
            "schema", "check_fn", "toolset", "capability", "collision",
            "ordering", "resolution", "admission",
        }
        assert set(case["expected"]["schema"]) == {"verdict", "function_name"}
        assert set(case["expected"]["check_fn"]) == {
            "verdict", "available", "expires_in_s", "warn_core_drop"}
        assert set(case["expected"]["toolset"]) == {"verdict", "tools"}
        assert set(case["expected"]["capability"]) == {
            "verdict", "reason", "granted_toolsets", "refused_toolsets"}
        assert set(case["expected"]["collision"]) == {"verdict"}
        assert set(case["expected"]["ordering"]) == {"model_visible", "duplicates_dropped"}


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["check_fn_ttl_seconds"] == 30.0
    assert constants["check_fn_failure_grace_seconds"] == 60.0
    assert constants["check_fn_grace_reuse_seconds"] == 5.0
    assert constants["check_fn_cache_max"] == 512
    assert constants["check_fn_probe_timeout_seconds"] == 10.0
    assert constants["bridge_tool_names"] == ["tool_call", "tool_describe", "tool_search"]
    assert constants["catalog_summary_max_chars"] == 80
    assert constants["client_surface_toolsets"] == ["catalog", "desktop_ui", "project"]
    assert "web_search" in constants["core_tools"]
    assert "terminal" in constants["core_tools"]
    assert "manage_connections" in constants["core_tools"]
    assert constants["surfaces"] == {
        "cli": "cli", "tui": "tui", "gui": "desktop", "acp": "acp",
        "tool": "cli", "oneshot": "cli",
    }
    assert constants["platform_gated_toolsets"] == ["catalog", "onboarding"]
    assert constants["mirrored_tools"] == sorted(constants["mirrored_tools"])
    assert len(constants["mirrored_tools"]) == 18
    assert "tool_search" in constants["mirrored_tools"]


def test_no_verdict_carries_a_schema_body_or_handler() -> None:
    forbidden = {"schema_json", "schema_bytes", "schema_body", "description", "parameters", "handler"}
    for case in _committed()["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]
        # Model-visible names are always sorted and unique.
        names = case["expected"]["ordering"]["model_visible"]
        assert names == sorted(set(names)), case["id"]


def test_fail_closed_gating_rules() -> None:
    by_id = _by_id(_committed())

    empty = by_id["empty_fail_closed"]["expected"]
    assert empty["admission"] == "refused_no_capability"
    assert empty["capability"]["reason"] == "unknown_source"
    assert empty["toolset"]["verdict"] == "refused_unknown"
    assert empty["schema"]["verdict"] == "refused_malformed"
    assert empty["collision"]["verdict"] == "rejected_reserved_name"
    assert empty["check_fn"]["verdict"] == "unavailable"

    dead = by_id["check_grace_expired_core_warns"]["expected"]
    assert dead["check_fn"]["verdict"] == "unavailable"
    assert dead["check_fn"]["warn_core_drop"] is True
    assert dead["admission"] == "refused_unavailable"
    grace = by_id["check_grace_served"]["expected"]
    assert grace["check_fn"]["verdict"] == "grace_served"
    assert grace["check_fn"]["expires_in_s"] == 5.0
    assert grace["admission"] == "allowed"
    unscoped = by_id["check_unscoped_bypass_fail_closed"]["expected"]
    assert unscoped["check_fn"]["verdict"] == "uncached_unavailable"
    timeout = by_id["check_timeout_fail_closed"]["expected"]
    assert timeout["check_fn"]["verdict"] == "unavailable"

    shadow = by_id["collision_cross_toolset_rejected"]["expected"]
    assert shadow["admission"] == "refused_name_collision"
    reserved = by_id["collision_reserved_bridge_name"]["expected"]
    assert reserved["collision"]["verdict"] == "rejected_reserved_name"


def test_session_source_capability_ignores_the_process_env() -> None:
    by_id = _by_id(_committed())

    desktop = by_id["capability_desktop_without_env"]["expected"]["capability"]
    assert desktop["granted_toolsets"] == ["catalog", "desktop_ui", "project"]
    assert by_id["capability_gui_alias"]["expected"]["capability"]["granted_toolsets"] == desktop["granted_toolsets"]

    # The env var changes nothing: a TUI session still gets only project; gateway/web get none.
    assert by_id["capability_tui_env_true_ignored"]["expected"]["capability"]["granted_toolsets"] == ["project"]
    assert by_id["capability_gateway_has_no_client_surface"]["expected"]["capability"]["granted_toolsets"] == []
    assert by_id["capability_web_has_no_client_surface"]["expected"]["capability"]["granted_toolsets"] == []

    denied = by_id["capability_explicit_desktop_ui_on_tui_refused"]["expected"]
    assert denied["capability"]["verdict"] == "refused"
    assert denied["capability"]["reason"] == "not_available_on_this_surface"
    assert denied["capability"]["refused_toolsets"] == ["desktop_ui"]
    assert denied["admission"] == "refused_no_capability"

    # disabled_toolsets never removes desktop_ui, the client's own control surface.
    assert by_id["capability_desktop_disabled_project"]["expected"]["capability"]["granted_toolsets"] == [
        "catalog", "desktop_ui"]
    assert by_id["capability_desktop_keeps_disabled_desktop_ui"]["expected"]["capability"]["granted_toolsets"] == [
        "catalog", "desktop_ui", "project"]


def test_schema_toolset_and_ordering_rules() -> None:
    by_id = _by_id(_committed())

    assert by_id["schema_normalized"]["expected"]["schema"] == {
        "verdict": "normalized", "function_name": "web_search"}
    assert by_id["schema_refused_non_object"]["expected"]["schema"]["verdict"] == "refused_malformed"
    assert by_id["schema_refused_parameters"]["expected"]["admission"] == "refused_malformed_schema"
    assert by_id["schema_sanitized_missing_properties"]["expected"]["schema"]["verdict"] == "sanitized"
    assert by_id["schema_sanitized_string_nodes"]["expected"]["schema"]["verdict"] == "sanitized"
    assert by_id["schema_normalized_with_override"]["expected"]["schema"]["verdict"] == "normalized_with_override"

    assert by_id["toolset_enabled"]["expected"]["toolset"]["verdict"] == "enabled"
    assert by_id["toolset_disabled"]["expected"]["toolset"]["tools"] == []
    assert by_id["toolset_disabled_bundle_keeps_core"]["expected"]["toolset"] == {
        "verdict": "disabled_non_core_only", "tools": ["discord"]}
    assert by_id["toolset_unknown_refused"]["expected"]["admission"] == "refused_unknown_toolset"
    assert by_id["toolset_disabled_by_session"]["expected"]["toolset"]["verdict"] == "disabled"

    assert by_id["resolve_cycle"]["expected"]["resolution"] == ["read_file", "web_search"]
    all_names = by_id["resolve_all_skips_platform_gated"]["expected"]["resolution"]
    assert "web_search" in all_names
    assert "drive_preview" not in all_names
    assert "read_terminal" not in all_names

    assert by_id["ordering_sorted_unique"]["expected"]["ordering"] == {
        "model_visible": ["web_extract", "web_search"], "duplicates_dropped": 1}
    assert by_id["ordering_empty"]["expected"]["ordering"] == {
        "model_visible": [], "duplicates_dropped": 0}


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
