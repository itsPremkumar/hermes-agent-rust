"""Record the F1 tools-config-mcp contract from the real Python helpers.

This is a **read-only** generator: it imports the pure helpers from
``hermes_cli.tools_config_mcp`` (and the name-filter matcher from
``tools.mcp_tool_schema``) and calls them on injected facts only. No config file
is read or written, no MCP server is probed, no subprocess, environment, clock
or network access, and no credential value is ever constructed or emitted. Tool
names, include/exclude patterns and server names are opaque placeholders.

Honest source mapping (only the real pure helpers are ported):
* ``_mcp_preselected``        -> preselected indices.
* ``_apply_mcp_checklist``    -> resulting tools.include/exclude filter shape.
* ``_apply_mcp_change``       -> per-server exclude lists + failed servers.
* ``tools_disable_enable_command`` target classification / success filter ->
  toolset vs mcp targets and the final successful-name list.
* ``matches_name_filter`` (``tools.mcp_tool_schema``) is the matcher the
  checklist helpers use: exact names literally, ``*``/``?``/``[`` as
  case-sensitive fnmatch globs. The interactive curses UI, printing, config
  loading/saving and platform eligibility checks stay Python-owned.

The Rust port is ``rust/hermes_backend/src/tools_config_mcp.rs``; its replay is
``rust/hermes_backend/tests/tools_config_mcp_parity.rs``; the freshness guard is
``migration/test_tools_config_mcp_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_tools_config_mcp_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli.tools_config_mcp import (  # noqa: E402
    _apply_mcp_change,
    _apply_mcp_checklist,
    _mcp_preselected,
)
from tools.mcp_tool_schema import matches_name_filter  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "tools_config_mcp.json"

Cases = list[dict[str, Any]]


# ── exact re-derivations of the Python helper inputs ─────────────────────────

def _sets(facts: dict[str, Any]) -> tuple[set[str] | None, set[str] | None]:
    """Mirror the include_set/exclude_set construction in tools_config_mcp.py.

    ``include: null`` -> None; ``include: []`` -> empty set (block-all whitelist).
    ``exclude: null`` or ``[]`` -> None (because of ``... or None``).
    """
    include_raw = facts["include"]
    exclude_raw = facts["exclude"]
    include_set = {str(p) for p in include_raw} if isinstance(include_raw, list) else None
    exclude_set = {str(p) for p in exclude_raw or []} or None
    return include_set, exclude_set


def _match(tool_name: str, patterns: set[str]) -> bool:
    return matches_name_filter(tool_name, patterns)


def python_preselected(facts: dict[str, Any]) -> list[int]:
    include_set, exclude_set = _sets(facts)
    return sorted(_mcp_preselected(facts["tool_names"], include_set, exclude_set, _match))


def python_checklist(facts: dict[str, Any]) -> dict[str, Any]:
    """Call the real _apply_mcp_checklist on an in-memory tools dict."""
    include_set, exclude_set = _sets(facts)
    tools_cfg: dict[str, Any] = {}
    if facts["include"] is not None:
        tools_cfg["include"] = list(facts["include"])
    if facts["exclude"] is not None:
        tools_cfg["exclude"] = list(facts["exclude"])
    _apply_mcp_checklist(
        facts["server_name"],
        tools_cfg,
        facts["tool_names"],
        set(facts["chosen"]),
        include_set,
        exclude_set,
        _match,
    )
    return {
        "include": list(tools_cfg["include"]) if "include" in tools_cfg else None,
        "exclude": list(tools_cfg["exclude"]) if "exclude" in tools_cfg else None,
    }


def python_glob_shadowed(facts: dict[str, Any]) -> list[str]:
    """Re-derive the exact ``glob_shadowed`` expression inside _apply_mcp_checklist.

    _apply_mcp_checklist computes it only for a warning that is not returned; it
    is recorded here from the same input facts with the real matcher so the
    warning decision is still replayed byte-for-byte by Rust.
    """
    include_set, exclude_set = _sets(facts)
    exclude_mode = bool(exclude_set) and include_set is None
    if not exclude_mode:
        return []
    old_exclude = sorted(exclude_set or set())
    glob_entries = [p for p in old_exclude if "*" in p or "?" in p or "[" in p]
    if not glob_entries:
        return []
    checked = {facts["tool_names"][i] for i in facts["chosen"]}
    return sorted(tn for tn in checked if _match(tn, set(glob_entries)))


def python_classify(facts: dict[str, Any]) -> tuple[list[str], list[str]]:
    """Target split from tools_disable_enable_command (``:`` means MCP target)."""
    targets = facts["targets"]
    return (
        [t for t in targets if ":" not in t],
        [t for t in targets if ":" in t],
    )


def python_change(facts: dict[str, Any]) -> tuple[list[list[Any]], list[str]]:
    """Call the real _apply_mcp_change on an in-memory config, then read back."""
    mcp_targets = [t for t in facts["targets"] if ":" in t]
    servers: dict[str, dict[str, Any]] = {}
    for name, exclude in facts["server_excludes"]:
        servers[name] = {"tools": {"exclude": list(exclude)}}
    config: dict[str, Any] = {"mcp_servers": servers}
    failed = _apply_mcp_change(config, mcp_targets, facts["change_action"])
    changed: list[list[Any]] = []
    for name, _exclude in facts["server_excludes"]:
        tools_cfg = servers[name].get("tools") or {}
        changed.append([name, list(tools_cfg.get("exclude") or [])])
    return changed, sorted(failed)


def python_successful(facts: dict[str, Any], failed: list[str]) -> list[str]:
    """Final success filter from tools_disable_enable_command."""
    rejected = set(facts["rejected"])
    failed_set = set(failed)
    return [
        t for t in facts["targets"]
        if t not in rejected and (":" not in t or t.split(":")[0] not in failed_set)
    ]


# ── deterministic case table ─────────────────────────────────────────────────

def _case(case_id: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "server_name": "srv",
        "tool_names": ["alpha", "beta", "gamma"],
        "include": None,
        "exclude": None,
        "chosen": [0, 1, 2],
        "targets": [],
        "rejected": [],
        "change_action": "disable",
        "server_excludes": [],
    }
    facts.update(overrides)

    toolset_targets, mcp_targets = python_classify(facts)
    changed, failed = python_change(facts)
    return {
        "id": case_id,
        "facts": facts,
        "expected": {
            "preselected": python_preselected(facts),
            "checklist": python_checklist(facts),
            "glob_shadowed": python_glob_shadowed(facts),
            "toolset_targets": toolset_targets,
            "mcp_targets": mcp_targets,
            "changed_excludes": changed,
            "failed_servers": failed,
            "successful": python_successful(facts, failed),
        },
    }


def build_cases() -> Cases:
    """22 deterministic cases spanning the pure filter/change decisions."""
    return [
        # Unfiltered server, all chosen -> both filters cleared.
        _case("unfiltered_all_chosen"),
        # Include mode (exact names), all chosen -> filters cleared.
        _case(
            "include_all_chosen",
            include=["alpha", "beta", "gamma"],
            chosen=[0, 1, 2],
        ),
        # Include mode, partial choice -> frozen include list, sorted by index.
        _case(
            "include_partial_choice",
            include=["alpha", "beta", "gamma"],
            chosen=[2, 0],
        ),
        # include: [] is a block-all whitelist -> nothing preselected.
        _case(
            "include_empty_block_all",
            include=[],
            chosen=[],
        ),
        # include: [] but user selects all -> clears filters (not exclude mode).
        _case(
            "include_empty_then_all_chosen",
            include=[],
            chosen=[0, 1, 2],
        ),
        # Include and exclude both present -> not exclude mode; else branch wins.
        _case(
            "include_and_exclude_present",
            include=["alpha"],
            exclude=["beta"],
            chosen=[0, 2],
        ),
        # Exclude mode with a literal name: unchecked literal is excluded.
        _case(
            "exclude_literal",
            exclude=["beta"],
            chosen=[0, 2],
        ),
        # Exclude mode where all tools get re-checked -> exclude cleared.
        _case(
            "exclude_all_rechecked",
            exclude=["beta"],
            chosen=[0, 1, 2],
        ),
        # Exclude mode: re-checking a literal removes it from exclude.
        _case(
            "exclude_literal_rechecked",
            exclude=["beta"],
            chosen=[0, 1, 2],
        ),
        # Glob exclude '*team*': unchecked matching name stays excluded.
        _case(
            "exclude_glob_star",
            tool_names=["alpha", "team_member", "other_team_tool"],
            exclude=["*team*"],
            chosen=[0],
        ),
        # Glob '?' wildcard excludes a single-char-difference name.
        _case(
            "exclude_glob_question",
            tool_names=["tool1", "tool2", "alpha"],
            exclude=["tool?"],
            chosen=[2],
        ),
        # Glob character class '[ab]' matches one of a set.
        _case(
            "exclude_glob_class",
            tool_names=["a_tool", "b_tool", "c_tool"],
            exclude=["[ab]_tool"],
            chosen=[2],
        ),
        # Negated character class '[!ab]' excludes names NOT starting a/b.
        _case(
            "exclude_glob_negated_class",
            tool_names=["a_tool", "b_tool", "c_tool"],
            exclude=["[!ab]_tool"],
            chosen=[0, 1],
        ),
        # Glob exclude plus re-checked tool shadowed by the glob -> warning.
        _case(
            "exclude_glob_shadowed_recheck",
            tool_names=["alpha", "team_member", "other_team_tool"],
            exclude=["*team*"],
            chosen=[0, 1, 2],
        ),
        # Mixed literal + glob exclude: literals sorted, globs preserved.
        _case(
            "exclude_mixed_sorted",
            tool_names=["alpha", "beta", "team_one"],
            exclude=["team*", "beta", "alpha"],
            chosen=[],
        ),
        # Exact membership outranks a glob when the name is literally in patterns.
        _case(
            "matcher_exact_outranks_glob",
            tool_names=["star*name", "other"],
            exclude=["star*name"],
            chosen=[1],
        ),
        # Disable appends a tool to a server's exclude list.
        _case(
            "change_disable_append",
            targets=["srv:beta"],
            change_action="disable",
            server_excludes=[["srv", ["alpha"]]],
        ),
        # Enable removes all occurrences of a tool from exclude.
        _case(
            "change_enable_remove",
            targets=["srv:alpha"],
            change_action="enable",
            server_excludes=[["srv", ["alpha", "beta", "alpha"]]],
        ),
        # Unknown server is reported failed; successful list drops that target.
        _case(
            "change_unknown_server_fails",
            targets=["missing:tool", "srv:alpha"],
            change_action="disable",
            server_excludes=[["srv", []]],
        ),
        # Tool name contains ':' -> split on the FIRST colon only.
        _case(
            "change_tool_name_with_colon",
            targets=["srv:ns:tool"],
            change_action="disable",
            server_excludes=[["srv", []]],
        ),
        # Mixed toolset + MCP targets with a rejected toolset and a failed server.
        _case(
            "change_mixed_targets",
            targets=["file", "srv:alpha", "missing:x", "web"],
            rejected=["web"],
            change_action="disable",
            server_excludes=[["srv", []]],
        ),
        # Empty targets: no changes, no failures.
        _case("change_no_targets"),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    assert matches_name_filter("a_team_member", {"*team*"}) is True
    assert matches_name_filter("abc", {"a?c"}) is True
    assert matches_name_filter("b", {"[ab]"}) is True
    assert matches_name_filter("c", {"[!ab]"}) is True
    assert matches_name_filter("abc", set()) is False
    # include: [] is block-all, while exclude: [] behaves as unfiltered.
    assert _mcp_preselected(["a"], set(), None, _match) == set()
    assert _mcp_preselected(["a"], None, None, _match) == {0}


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-tools-config-mcp-v1",
        "partial": (
            "pure decisions only: no fs, env, clock, network, subprocess "
            "or secret values"
        ),
        "source": (
            "hermes_cli.tools_config_mcp::_mcp_preselected + "
            "_apply_mcp_checklist + _apply_mcp_change + "
            "tools_disable_enable_command target split; "
            "tools.mcp_tool_schema::matches_name_filter"
        ),
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
