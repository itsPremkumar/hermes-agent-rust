"""Python-side freshness guard for the native web / code / session fixtures.

Replays every recorded case against the pinned Python handlers with the same
side-effect-free fakes the generator uses, and re-reads all four schemas from
``get_tool_definitions(skip_tool_search_assembly=True)``. No network, subprocess,
kernel or DB access happens here.
"""

from __future__ import annotations

import json
from pathlib import Path

import model_tools
from gen_web_exec_session_fixtures import (
    _TOOLS,
    _cell,
    _discovery,
    _extract,
    _search,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "web_exec_session.json"


def _load():
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_web_exec_session_fixture_matches_python_source() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 13
    counts = {"web_search": 3, "web_extract": 4, "execute_code": 3, "session_search": 3}
    for tool, expected in counts.items():
        assert sum(case["tool"] == tool for case in cases) == expected, tool

    for case in cases:
        args = case["args"]
        name = case["name"]
        raw = case["raw"]
        if case["tool"] == "web_search":
            fresh = _search(raw, args["query"], args.get("limit", 5))
        elif case["tool"] == "web_extract":
            fresh = _extract(raw, args["urls"], args.get("char_limit"))
        elif case["tool"] == "execute_code":
            _, fresh = _cell(
                raw["status"], raw["payload"], timeout=raw.get("timeout", 30)
            )
        else:
            extra = {k: v for k, v in raw.items() if k != "results"}
            _, fresh = _discovery(raw["results"], args["query"], args.get("detail", "adaptive"), extra)
        assert fresh == case["expected"], name


def test_schemas_match_pinned_definitions() -> None:
    doc = _load()
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    live = {item["name"]: item for item in functions}
    assert set(doc["schemas"]) == set(_TOOLS)
    for name, pinned in doc["schemas"].items():
        assert live[name]["description"] == pinned["description"], name
        assert live[name]["parameters"] == pinned["parameters"], name
