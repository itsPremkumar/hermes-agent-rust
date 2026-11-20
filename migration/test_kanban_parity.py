"""Python-side freshness guard for the native kanban tool fixtures.

Replays every recorded case against the pinned Python handlers with the same
in-memory board fake the generator uses (throwaway HERMES_HOME, no real board,
no network) and re-reads all 14 schemas from
``get_tool_definitions(enabled_toolsets=["kanban"], skip_tool_search_assembly=True)``.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

import model_tools  # noqa: F401  (triggers tool discovery)
import gen_kanban_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "kanban.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_kanban_fixture_matches_python_source() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 31
    assert set(doc["schemas"]) == set(gen.TOOLS)

    # Sibling generators also set HERMES_HOME at import time; re-pin this
    # generator's throwaway home before replaying.
    os.environ["HERMES_HOME"] = gen._HERMES_HOME
    fresh = gen._cases()
    assert [case["name"] for case in fresh] == [case["name"] for case in cases]
    for recorded, replayed in zip(cases, fresh):
        name = recorded["name"]
        assert replayed["expected"] == recorded["expected"], name
        assert replayed["store_result"] == recorded["store_result"], f"{name} store result"


def test_schemas_match_pinned_definitions() -> None:
    doc = _load()
    defs = model_tools.get_tool_definitions(
        enabled_toolsets=["kanban"], skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    live = {item["name"]: item for item in functions if item["name"] in gen.TOOLS}
    assert set(live) == set(gen.TOOLS)
    for name, pinned in doc["schemas"].items():
        assert name in live, name
        assert live[name]["description"] == pinned["description"], name
        assert live[name]["parameters"] == pinned["parameters"], name
