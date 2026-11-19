"""Python-side freshness guard for the native ``delegate_task`` fixtures.

Re-records every section from the pinned Python with the same child-run stubs
the generator uses (no real subagent is ever spawned, no network, no user
state: the process runs against a throwaway ``HERMES_HOME``) and asserts the
committed fixture bytes still match.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

from gen_delegate_task_fixtures import (
    _HERMES_HOME,
    _derivations,
    _live_definition,
    _python_only_refusals,
    _refusal_cases,
    _spawn_cases,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "delegate_task.json"


def _pin_hermes_home() -> None:
    """Re-assert this generator's throwaway home before recording.

    Sibling fixture generators also set ``HERMES_HOME`` at import time and
    pytest imports every test module before running any, so the last import
    wins; without the re-pin the re-record would silently embed a sibling's
    throwaway home and drift from the committed fixture.
    """
    os.environ["HERMES_HOME"] = _HERMES_HOME


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    spawns = [case for case in cases if case.get("kind") == "spawn"]
    refusals = [case for case in cases if case.get("kind") != "spawn"]
    assert len(spawns) == 7
    assert len(refusals) == 22
    assert len(doc["python_only_refusals"]) == 6
    assert set(doc["schema"]) == {"wire", "oneshot_variant", "static_description", "toolset"}
    assert doc["schema"]["toolset"] == "delegation"
    assert set(doc["derivations"]) == {
        "normalize_role",
        "strip_model_hidden_task_fields",
        "model_background_value",
        "tasks_param_description",
        "top_level_description",
        "credential_overrides",
        "route_overrides",
        "output_contract",
        "oneshot_spawn_budget",
    }


def test_schema_matches_pinned_definitions() -> None:
    _pin_hermes_home()
    doc = _load()
    assert _live_definition() == doc["schema"]


def test_derivations_match_python_source() -> None:
    _pin_hermes_home()
    doc = _load()
    assert _derivations() == doc["derivations"]


def test_python_only_refusals_match_python_source() -> None:
    _pin_hermes_home()
    doc = _load()
    fresh = {(case["name"], case["expected"]) for case in _python_only_refusals()}
    recorded = {(case["name"], case["expected"]) for case in doc["python_only_refusals"]}
    assert fresh == recorded


def test_refusal_cases_match_python_source() -> None:
    _pin_hermes_home()
    doc = _load()
    recorded = {case["name"]: case for case in doc["cases"] if case.get("kind") != "spawn"}
    for fresh in _refusal_cases():
        case = recorded[fresh["name"]]
        assert fresh["args"] == case["args"], fresh["name"]
        assert fresh["expected"] == case["expected"], fresh["name"]


def test_spawn_cases_match_python_source() -> None:
    _pin_hermes_home()
    doc = _load()
    recorded = {case["name"]: case for case in doc["cases"] if case.get("kind") == "spawn"}
    fresh_by_name = {case["name"]: case for case in _spawn_cases()}
    assert set(fresh_by_name) == set(recorded)
    for name, fresh in fresh_by_name.items():
        assert fresh == recorded[name], name
