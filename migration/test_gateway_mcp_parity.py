"""Freshness guard for the F9 gateway-MCP decision contract fixture.

Re-derives every case from the real Python sources via
``gen_gateway_mcp_fixtures`` and compares them with the committed fixture. The
Rust replay is ``rust/hermes_backend/tests/gateway_mcp_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_mcp_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_mcp.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_sources() -> None:
    """Byte-for-byte fresh against the re-derived case tables and AST probes."""
    assert _committed() == gen.build_fixture()


def test_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-mcp-v1"
    assert "no fs/env/clock/socket" in data["partial"]
    assert data["source"].startswith("hermes_cli.mcp_catalog::_parse_manifest")
    assert len(cases) == 43
    assert len({case["id"] for case in cases}) == len(cases)
    assert all(set(case) == {"id", "facts", "expected"} for case in cases)


def test_constants_are_the_pinned_python_defaults() -> None:
    constants = _committed()["constants"]
    assert constants == gen.python_defaults()
    assert constants["manifest_version"] == 1
    assert constants["auth_type_default"] == "none"
    assert constants["server_enabled_default"] is True
    assert constants["oauth_interactive_enabled_default"] is True
    assert constants["oauth_interactive_forced_default"] is False
    assert constants["tool_name_prefix"] == "mcp__"
    assert constants["tool_name_max_length"] == 64
    assert constants["tool_name_hash_length"] == 8
    assert constants["mcp_rev_keys"] == ["mcp", "mcp_servers", "tools"]
    assert constants["mcp_rev_hex_len"] == 12
    assert constants["max_applications"] == 16
    assert sorted(constants["manifest_oauth_keys"]) == [
        "client_id",
        "client_secret",
        "redirect_host",
        "redirect_port",
        "scope",
    ]


def test_manifest_failure_codes_are_stable_and_sorted() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    for case_id in (
        "invalid_manifest_version",
        "invalid_name",
        "missing_description",
        "root_not_mapping",
        "invalid_transport_type",
        "stdio_missing_command",
        "http_missing_url",
        "transport_env_bad_shape",
        "invalid_auth_type",
        "tools_mutually_exclusive",
        "connector_slug_bad",
        "install_bad_type",
    ):
        verdict = by_id[case_id]["expected"]
        assert verdict["allowed"] is False, case_id
        assert verdict["refusal"] == "malformed_manifest", case_id
        assert verdict["manifest"]["failures"], case_id
        assert verdict["manifest"]["failures"] == sorted(
            verdict["manifest"]["failures"]
        ), case_id

    # The http + api_key naming contract and the OAuth declaration rules are
    # decided here, not deferred to the (unavailable) SDK.
    assert "http_api_key_env" in by_id["http_api_key_missing_declared"]["expected"]["manifest"]["failures"]
    assert by_id["http_api_key_declared"]["expected"]["allowed"] is True
    assert "auth.oauth.keys" in by_id["oauth_unknown_key"]["expected"]["manifest"]["failures"]
    assert "auth.oauth.values" in by_id["oauth_bool_value"]["expected"]["manifest"]["failures"]
    assert "auth.oauth.env_refs" in by_id["oauth_undeclared_env_ref"]["expected"]["manifest"]["failures"]
    assert by_id["oauth_valid_declared"]["expected"]["allowed"] is True


def test_transport_command_url_and_oauth_boundaries() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    assert by_id["valid_stdio_none"]["expected"]["transport"] == "stdio"
    assert by_id["valid_http_none"]["expected"]["transport"] == "http"
    assert by_id["valid_stdio_none"]["expected"]["transport_selection"] == "stdio"
    assert by_id["valid_http_none"]["expected"]["transport_selection"] == "http"

    assert by_id["unsafe_command"]["expected"]["refusal"] == "unsafe_command"
    assert by_id["clean_shell_script"]["expected"]["allowed"] is True
    for case_id in ("untrusted_url_ftp", "untrusted_url_userinfo", "untrusted_url_no_host"):
        assert by_id[case_id]["expected"]["refusal"] == "untrusted_url", case_id

    assert by_id["oauth_non_interactive"]["expected"]["refusal"] == "oauth_non_interactive"
    assert by_id["oauth_interactive_forced"]["expected"]["allowed"] is True
    assert by_id["oauth_interactive_forced"]["expected"]["credential"]["needs_interactive_login"] is True
    assert by_id["oauth_cached_tokens"]["expected"]["credential"]["needs_interactive_login"] is False


def test_discovery_projection_and_cache_pinning() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    assert by_id["discovery_sorted_and_filtered"]["expected"]["projected_tools"] == [
        "mcp__demo__beta",
        "mcp__demo__gamma",
        "mcp__demo__team_alpha",
    ]
    assert by_id["discovery_include_empty_block_all"]["expected"]["projected_tools"] == []
    assert by_id["discovery_collision_fail_closed"]["expected"]["projected_tools"] == []
    assert by_id["discovery_server_disabled"]["expected"]["projected_tools"] == []
    assert by_id["discovery_utility_shadowed_by_native"]["expected"]["projected_tools"] == [
        "mcp__demo__list_resources",
        "mcp__demo__read_file",
    ]
    clamped = by_id["discovery_name_clamp"]["expected"]["projected_tools"]
    assert len(clamped) == 1 and clamped[0].startswith("mcp__demo__") and len(clamped[0]) <= 64

    assert by_id["cache_stable"]["expected"]["cache"]["action"] == "keep_cached"
    assert by_id["cache_cosmetic_edit_frozen"]["expected"]["cache"]["request_reload"] is False
    assert by_id["cache_cosmetic_edit_frozen"]["expected"]["cache"]["breaks_prompt_prefix"] is False
    assert by_id["cache_live_config_rev_change"]["expected"]["cache"]["request_reload"] is True
    assert by_id["cache_surface_change_deferred"]["expected"]["cache"]["action"] == "defer_to_next_session"
    assert by_id["cache_surface_change_deferred"]["expected"]["cache"]["breaks_prompt_prefix"] is True
    assert all(
        case["expected"]["cache"]["may_refresh_metadata"] is True
        for case in _committed()["cases"]
    )


def test_no_secret_values_or_raw_warning_text_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in ("Bearer ", "sk-", "api_key_value", "indicator-of-compromise ("):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
