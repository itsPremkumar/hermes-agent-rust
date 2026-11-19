"""Python-side freshness guard for the native terminal / process_manage fixtures.

Replays every recorded case against the pinned Python handlers with the same
side-effect-free fakes the generator uses, and re-reads both schemas from
``get_tool_definitions()``. No subprocess is spawned and no user state is read.
"""

from __future__ import annotations

import json
from pathlib import Path

import model_tools
from gen_terminal_process_fixtures import _background, _foreground, _process

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "terminal_process.json"


def _load():
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_terminal_process_fixture_matches_python_source() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 6
    assert sum(case["tool"] == "terminal" for case in cases) == 3
    assert sum(case["tool"] == "process_manage" for case in cases) == 3

    for case in cases:
        args = case["args"]
        name = case["name"]
        if name == "terminal_background_session":
            fresh = _background(args["command"], args.get("notify", False))
        elif case["tool"] == "terminal":
            fresh = _foreground(args["command"], case["raw"])
        else:
            fresh = _process(args, case["raw"])
        assert fresh == case["expected"], name


def test_schemas_match_pinned_definitions() -> None:
    doc = _load()
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    live = {item["name"]: item for item in functions}
    assert set(doc["schemas"]) == {"terminal", "process_manage"}
    for name, pinned in doc["schemas"].items():
        assert live[name]["description"] == pinned["description"], name
        assert live[name]["parameters"] == pinned["parameters"], name
