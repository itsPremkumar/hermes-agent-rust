"""Python-side freshness guard for the native prompt-assembly fixtures.

Re-runs the pinned, verbatim-ported pure helpers (in
``gen_prompt_assembly_fixtures``) over every recorded literal case and checks
that the effective cap, per-file head/tail truncation, system-section join,
path guard and logged-not-queued hint merge still match
``migration/fixtures/prompt_assembly.json``. The Rust replay is
``rust/hermes_core/tests/prompt_assembly_parity.rs``.

The helpers are inlined in the generator (rather than imported from
``agent.prompt_builder`` / ``agent.subdirectory_hints``) because the real
functions read config, resolve paths against the live filesystem, log, and
depend on the agent loop. They are copied verbatim with source line citations,
so a change to those ports fails the guard until the fixture is regenerated.

This is a freshness check only — it does not build the native crate or call an
LLM. No real user home, config, network or clock is read.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_prompt_assembly_fixtures import (  # noqa: E402
    CASES,
    apply_context_cap,
    compose_system_sections,
    effective_context_cap,
    is_context_path_allowed,
    merge_hint_into_tool_result,
)

FIXTURE = _HERE / "fixtures" / "prompt_assembly.json"


def test_prompt_assembly_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 12 <= len(cases) <= 20
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in (
            "files", "cap", "dynamic_cap", "sections", "path_checks",
            "result", "hint", "max_chars",
        ):
            assert case[key] == source[key], f"{name}: {key}"

        expected = case["expected"]
        assert expected["effective_cap"] == effective_context_cap(
            case["cap"], case["dynamic_cap"]
        ), name
        assert expected["capped_files"] == apply_context_cap(
            case["files"], case["cap"], case["dynamic_cap"]
        ), name
        assert expected["composed"] == compose_system_sections(case["sections"]), name
        assert expected["path_allowed"] == [
            is_context_path_allowed(pc["path"], pc["cwd"])
            for pc in case["path_checks"]
        ], name
        assert expected["merged"] == merge_hint_into_tool_result(
            case["result"], case["hint"], case["max_chars"]
        ), name


def test_fixture_uses_literal_inputs_and_no_time_env_values() -> None:
    """Every case is closed literal data: no clock/env/config values in prompts."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    allowed_keys = {
        "name", "files", "cap", "dynamic_cap", "sections", "path_checks",
        "result", "hint", "max_chars", "expected",
    }
    for case in cases:
        assert set(case) == allowed_keys, case["name"]
        assert isinstance(case["cap"], int) and isinstance(case["dynamic_cap"], int)
        for file in case["files"]:
            assert set(file) == {"path", "content"}, case["name"]
        for section in case["sections"]:
            assert isinstance(section, str), case["name"]
        for pc in case["path_checks"]:
            assert set(pc) == {"path", "cwd", "allowed"}, case["name"]


def test_composed_system_sections_are_byte_stable() -> None:
    """Identical inputs -> identical bytes (the prompt-cache invariant)."""
    sections = ["## A\n\nalpha", "## B\n\nbeta"]
    first = compose_system_sections(sections)
    for _ in range(5):
        assert compose_system_sections(list(sections)) == first
    assert compose_system_sections([]) == ""


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
