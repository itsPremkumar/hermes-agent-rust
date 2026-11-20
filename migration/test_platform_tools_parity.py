"""Python-side freshness guard for the native platform-tool fixtures.

Replays every recorded case against the pinned Python handlers with the same
deterministic backend fakes the generator uses (throwaway HERMES_HOME, no live
Discord/Feishu client, no catalog store, no reaction session, no credentials),
and re-reads all eleven schemas from
``get_tool_definitions(enabled_toolsets=[...], skip_tool_search_assembly=True)``.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
from unittest.mock import patch

import model_tools  # noqa: F401  (triggers tool discovery)
import tools.registry as registry_mod
import gen_platform_tools_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "platform_tools.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_platform_tools_fixture_matches_python_source() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 26
    assert set(doc["schemas"]) == set(gen.TOOLS)

    # Sibling generators also set HERMES_HOME at import time; re-pin this
    # generator's throwaway home before replaying, then normalise exactly as
    # the generator does (temp-home paths become <TMP>).
    os.environ["HERMES_HOME"] = gen._HERMES_HOME
    fresh = gen._normalize(gen._cases())
    assert [case["name"] for case in fresh] == [case["name"] for case in cases]
    for recorded, replayed in zip(cases, fresh):
        name = recorded["name"]
        assert replayed["expected"] == recorded["expected"], name
        assert replayed["backend_result"] == recorded["backend_result"], f"{name} backend result"
        assert replayed["serialization"] == recorded["serialization"], f"{name} serialization"


def test_schemas_match_pinned_definitions() -> None:
    doc = _load()
    os.environ["HERMES_HOME"] = gen._HERMES_HOME
    registry_mod.invalidate_check_fn_cache()
    with contextlib_patches():
        live = gen._schemas()
    assert set(live) == set(gen.TOOLS)
    for name, pinned in doc["schemas"].items():
        assert name in live, name
        assert live[name]["description"] == pinned["description"], name
        assert live[name]["parameters"] == pinned["parameters"], name


def contextlib_patches():
    """The same schema patches the generator applies, wrapped for the test."""
    import contextlib

    stack = contextlib.ExitStack()
    for p in gen._schema_patches():
        stack.enter_context(p)
    return stack
