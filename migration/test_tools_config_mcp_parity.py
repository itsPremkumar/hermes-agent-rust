"""Freshness guard for the F1 tools-config-mcp contract fixture.

Re-derives every case from the real helpers via ``gen_tools_config_mcp_fixtures``
and compares them with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/tools_config_mcp_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_tools_config_mcp_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "tools_config_mcp.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    assert _committed() == gen.build_fixture()


def test_twenty_two_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-tools-config-mcp-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("hermes_cli.tools_config_mcp::_mcp_preselected")
    assert len(cases) == 22
    assert 15 <= len(cases) <= 25
    assert len({case["id"] for case in cases}) == len(cases)


def test_real_helper_names_are_the_source() -> None:
    from hermes_cli import tools_config_mcp as mod

    for name in (
        "_mcp_preselected",
        "_apply_mcp_checklist",
        "_apply_mcp_change",
        "tools_disable_enable_command",
    ):
        assert callable(getattr(mod, name))


def test_filter_and_change_contracts_are_covered() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    # Unfiltered + all chosen clears both filters.
    assert by_id["unfiltered_all_chosen"]["expected"]["checklist"] == {
        "include": None,
        "exclude": None,
    }
    # include: [] is a block-all whitelist, not "unfiltered".
    assert by_id["include_empty_block_all"]["expected"]["preselected"] == []
    # Partial include choice freezes a sorted include list.
    assert by_id["include_partial_choice"]["expected"]["checklist"]["include"] == [
        "alpha",
        "gamma",
    ]
    # Glob excludes keep the glob and report re-checked shadowed tools.
    assert by_id["exclude_glob_star"]["expected"]["checklist"]["exclude"] == ["*team*"]
    assert by_id["exclude_glob_shadowed_recheck"]["expected"]["glob_shadowed"] == [
        "other_team_tool",
        "team_member",
    ]
    # Disable appends, enable removes all occurrences.
    assert by_id["change_disable_append"]["expected"]["changed_excludes"] == [
        ["srv", ["alpha", "beta"]]
    ]
    assert by_id["change_enable_remove"]["expected"]["changed_excludes"] == [
        ["srv", ["beta"]]
    ]
    # Unknown server fails and drops out of the successful list.
    assert by_id["change_unknown_server_fails"]["expected"]["failed_servers"] == ["missing"]
    assert by_id["change_unknown_server_fails"]["expected"]["successful"] == ["srv:alpha"]
    # Tool names with ':' split on the first colon only.
    assert by_id["change_tool_name_with_colon"]["expected"]["changed_excludes"] == [
        ["srv", ["ns:tool"]]
    ]


def test_no_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in ("sk-", "Bearer ", "password", "api_key_value"):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
