"""Freshness guard for `session.events.since` replay fixtures.

Re-reads the pinned wire shape from `tui_gateway`, recomputes every recorded verdict from its
injected facts with the stdlib mirror, and fails if the committed fixture bytes drift.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_replay_fixtures import (
    DEFAULT_CAP,
    FACT_KEYS,
    METHOD,
    RESULT_FIELDS,
    build,
    cases,
    mirror,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_replay.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    schema = _load()["schema"]
    assert schema["method"] == METHOD == "session.events.since"
    assert schema["result_fields"] == list(RESULT_FIELDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["default_cap"] == DEFAULT_CAP == 512


def test_case_count_and_names() -> None:
    recorded = _load()["cases"]
    assert len(recorded) == 8
    assert len({case["name"] for case in recorded}) == 8


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert tuple(case["input"]) == FACT_KEYS, case["name"]
        assert mirror(case["input"]) == case["expected"], case["name"]
        assert tuple(case["expected"]) == RESULT_FIELDS, case["name"]
