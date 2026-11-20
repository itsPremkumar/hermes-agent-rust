"""Python-side freshness guard for the native cronjob / skill tool fixtures.

Replays every recorded case against the pinned Python handlers with the same
side-effect-free fakes the generator uses (throwaway HERMES_HOME, fake cron
store, staged-write gate stubbed, no scheduler and no real skill edits), and
re-reads all four schemas from ``get_tool_definitions(skip_tool_search_assembly=True)``.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
from unittest.mock import patch

import model_tools
import gen_cron_skills_fixtures as gen
import tools.cronjob_tools as cron_mod

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "cron_skills.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_cron_skills_fixture_matches_python_source() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 14
    counts = {tool: sum(case["tool"] == tool for case in cases)
              for tool in ("cronjob_manage", "skills_list", "skill_view", "skill_manage")}
    assert counts == {
        "cronjob_manage": 5, "skills_list": 3, "skill_view": 3, "skill_manage": 3,
    }, counts

    # Sibling generators also set HERMES_HOME at import time; re-pin this
    # generator's throwaway home before replaying so skills_list sees the
    # staged skill directories instead of another module's home.
    os.environ["HERMES_HOME"] = gen._HERMES_HOME
    fresh = gen._cron_cases() + gen._skills_cases()
    assert [case["name"] for case in fresh] == [case["name"] for case in cases]
    for recorded, replayed in zip(cases, fresh):
        name = recorded["name"]
        assert replayed["expected"] == recorded["expected"], name
        assert replayed["sink_result"] == recorded["sink_result"], f"{name} sink result"


def test_schemas_match_pinned_definitions() -> None:
    doc = _load()
    # Pin the display home exactly as the generator does: the cronjob script
    # hint is rebuilt at definition time from the active profile's home.
    with patch.object(cron_mod, "display_hermes_home", lambda: "~/.hermes"):
        defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    live = {item["name"]: item for item in functions}
    assert set(doc["schemas"]) == {"cronjob_manage", "skill_view", "skill_manage", "skills_list"}
    for name, pinned in doc["schemas"].items():
        assert name in live, name
        assert live[name]["description"] == pinned["description"], name
        assert live[name]["parameters"] == pinned["parameters"], name
