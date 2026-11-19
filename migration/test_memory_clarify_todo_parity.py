"""Python-side freshness guard for the native memory / clarify / todo_list fixtures.

Replays every recorded case against the pinned Python handlers with the same
side-effect-free fakes the generator uses, and re-reads all three schemas from
``get_tool_definitions(skip_tool_search_assembly=True)``. No real user home is
read and no prompt is shown to a human.
"""

from __future__ import annotations

import json
from pathlib import Path

import model_tools
from gen_memory_clarify_todo_fixtures import (
    _clarify,
    _clarify_unavailable,
    _memory,
    _todo,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "memory_clarify_todo.json"


def _load():
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_memory_clarify_todo_fixture_matches_python_source() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 14
    assert sum(case["tool"] == "memory" for case in cases) == 5
    assert sum(case["tool"] == "clarify" for case in cases) == 5
    assert sum(case["tool"] == "todo_list" for case in cases) == 4

    for case in cases:
        name = case["name"]
        if case["tool"] == "memory":
            fresh, final = _memory(case["args"], case["initial_files"])
            assert fresh == case["expected"], name
            assert final == case["final_files"], f"{name} final files"
        elif case["tool"] == "clarify":
            if case["reply"] is None:
                fresh = _clarify_unavailable(case["questions"])
                shown = None
            else:
                fresh, shown = _clarify(case["questions"], case["reply"])
            assert fresh == case["expected"], name
            assert shown == case["expected_shown"], f"{name} shown questions"
        else:
            fresh = _todo(case["steps"])
            assert fresh == case["steps"], name


def test_schemas_match_pinned_definitions() -> None:
    doc = _load()
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    live = {item["name"]: item for item in functions}
    assert set(doc["schemas"]) == {"memory", "clarify", "todo_list"}
    for name, pinned in doc["schemas"].items():
        assert live[name]["description"] == pinned["description"], name
        assert live[name]["parameters"] == pinned["parameters"], name
