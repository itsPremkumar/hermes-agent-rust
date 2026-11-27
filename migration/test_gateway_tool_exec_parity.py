"""Freshness guard for the safe-tool-execution policy fixtures.

Re-reads the pinned shapes from the real Python sources with :mod:`ast`, recomputes every
recorded verdict from its injected facts with the stdlib mirror, and fails if the committed
fixture bytes drift. The generator itself asserts the source constants and vocabularies, so a
change to terminal validation, cwd policy, env scrubbing, output limits, check_fn gating or
gateway prompt capabilities breaks generation here.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_tool_exec_fixtures import (
    CAPABILITY_KINDS,
    FACT_KEYS,
    RESULT_FIELDS,
    TEARDOWN_ACTIONS,
    build,
    cases,
    mirror,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_tool_exec.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_sources() -> None:
    schema = _load()["schema"]
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["result_fields"] == list(RESULT_FIELDS)
    assert schema["capability_kinds"] == list(CAPABILITY_KINDS)
    assert schema["teardown_actions"] == list(TEARDOWN_ACTIONS)
    defaults = schema["defaults"]
    assert defaults["timeout_s"] == 180
    assert defaults["foreground_max_s"] == 600
    assert defaults["guard_floor_s"] == 30
    assert defaults["output_byte_cap"] == 50_000
    assert defaults["head_ratio"] == 0.4
    assert defaults["sudo_timeout_s"] == defaults["request_timeout_s"] == 120
    assert defaults["force_env_prefix"] == "_HERMES_FORCE_"


def test_case_count_and_names() -> None:
    recorded = _load()["cases"]
    assert len(recorded) == 34
    assert len({case["name"] for case in recorded}) == 34


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert tuple(case["input"]) == FACT_KEYS, case["name"]
        assert mirror(case["input"]) == case["expected"], case["name"]
        assert tuple(case["expected"]) == RESULT_FIELDS, case["name"]
        # A deny always carries a typed reason; an execute never does.
        verdict = case["expected"]
        assert (verdict["deny_reason"] is None) == (verdict["action"] == "execute"), case["name"]


def test_fail_closed_cases_are_recorded() -> None:
    by_name = {case["name"]: case["expected"] for case in _load()["cases"]}
    for name in (
        "approval_no_capability",
        "approval_denied",
        "approval_pending",
        "sudo_no_capability",
        "sudo_no_answer",
        "clarify_no_capability",
        "clarify_no_answer",
    ):
        assert by_name[name]["action"] == "deny", name
        assert by_name[name]["deny_reason"], name
