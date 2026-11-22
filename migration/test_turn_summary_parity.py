"""Python-side freshness guard for the native turn-summary fixtures.

Re-runs the pinned helpers over each recorded literal case and checks the collected tally,
eligibility verdict, segment copy, truncation decision, exact rendered summary and token-flow
readout still match ``migration/fixtures/turn_summary.json``. The Rust replay is
``rust/hermes_core/tests/turn_summary_parity.rs``.

The real turn-summary helpers are imported directly from ``agent/turn_summary.py`` and
*executed*; the small ``_segments`` slice (the inline segment-building part of
``format_turn_summary``) lives in the generator with a source citation and is cross-checked
here against the real rendered copy. A change to the real source or the inlined slice fails
this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config,
network, clock or filesystem write.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.turn_summary import (  # noqa: E402 — the real, pinned source
    SUMMARY_PREFIX as REAL_SUMMARY_PREFIX,
    TurnSummaryCollector,
    TurnTally,
    _extract_line_deltas as real_extract_line_deltas,
    _MAX_SEGMENTS as REAL_MAX_SEGMENTS,
    _MIN_TOOLLESS_SECONDS as REAL_MIN_TOOLLESS_SECONDS,
    _pluralize as real_pluralize,
    format_elapsed as real_format_elapsed,
    format_token_flow as real_format_token_flow,
    format_turn_summary as real_format_turn_summary,
)
from gen_turn_summary_fixtures import (  # noqa: E402
    CASES,
    MAX_SEGMENTS,
    MIN_TOOLLESS_SECONDS,
    SUMMARY_PREFIX,
    _expected,
    _segments,
)

FIXTURE = _HERE / "fixtures" / "turn_summary.json"


def _collect(inp: dict):
    collector = TurnSummaryCollector()
    collector.begin()
    for event in inp["events"]:
        collector.record_tool(event["name"], result=event["result"], is_error=event["is_error"])
    return collector.tally


def _tally_dict(tally) -> dict:
    return {
        "verbs": [
            [verb, [[plural, count] for plural, count in nouns.items()]]
            for verb, nouns in tally.verbs.items()
        ],
        "other_tools": tally.other_tools,
        "lines_added": tally.lines_added,
        "lines_removed": tally.lines_removed,
        "has_line_deltas": tally.has_line_deltas,
    }


def test_turn_summary_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["input"] == source["input"], name
        assert case["expected"] == _expected(source), name

        inp = case["input"]
        expected = case["expected"]
        tally = _collect(inp)
        assert _tally_dict(tally) == expected["tally"], name
        assert tally.total_tools == expected["total_tools"], name
        assert real_format_elapsed(inp["elapsed"]) == expected["format_elapsed"], name

        line = real_format_turn_summary(inp["elapsed"], tally, max_segments=inp["max_segments"])
        assert line == expected["summary"], name

        # The generator's inlined segment slice must reconstruct the real rendered copy
        # whenever the real formatter decided there was something worth saying.
        full_segments = _segments(tally)
        assert full_segments == expected["segments"], name
        if line:
            if inp["max_segments"] > 0 and len(full_segments) > inp["max_segments"]:
                shown = full_segments[: inp["max_segments"]] + [
                    f"+{len(full_segments) - inp['max_segments']} more"
                ]
            else:
                shown = full_segments
            rebuilt = f"{SUMMARY_PREFIX} " + " · ".join(
                [real_format_elapsed(inp["elapsed"])] + shown
            )
            assert rebuilt == expected["summary"], name
        assert ("suppressed" if line == "" else "rendered") == expected["verdict"], name
        assert expected["truncated"] == (
            inp["max_segments"] > 0 and len(full_segments) > inp["max_segments"]
        ), name

        assert real_format_token_flow(inp["tokens"], arrow=inp["arrow"]) == expected["token_flow"], name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        assert isinstance(name, str), name
        assert set(case["input"]) == {"events", "elapsed", "max_segments", "arrow", "tokens"}, name
        for event in case["input"]["events"]:
            assert set(event) == {"name", "result", "is_error"}, name
            assert event["name"] is None or isinstance(event["name"], str), name
            assert isinstance(event["is_error"], bool), name
        assert isinstance(case["input"]["elapsed"], (int, float)), name
        assert isinstance(case["input"]["max_segments"], int), name
        assert isinstance(case["input"]["arrow"], str), name
        assert set(case["expected"]) == {
            "tally",
            "total_tools",
            "format_elapsed",
            "segments",
            "verdict",
            "summary",
            "truncated",
            "token_flow",
        }, name


def test_real_helper_rules_are_pinned() -> None:
    """The ported helpers keep the real Python source behaviour (no invented API)."""
    assert SUMMARY_PREFIX == REAL_SUMMARY_PREFIX == "⋯"
    assert MIN_TOOLLESS_SECONDS == REAL_MIN_TOOLLESS_SECONDS == 2.0
    assert MAX_SEGMENTS == REAL_MAX_SEGMENTS == 4

    # format_elapsed (:147-153), including banker's rounding.
    assert real_format_elapsed(-5.0) == "0.0s"
    assert real_format_elapsed(1.25) == "1.2s"
    assert real_format_elapsed(119.5) == "2m00s"
    assert real_format_elapsed(125.4) == "2m05s"

    # _pluralize (:156-163).
    assert real_pluralize(1, "files") == "1 file"
    assert real_pluralize(3, "files") == "3 files"
    assert real_pluralize(1, "memories") == "1 memory"

    # _extract_line_deltas (:76-102): patch only, headers excluded, empty = unknown.
    assert real_extract_line_deltas("patch", {"diff": "+a\n-b"}) == (1, 1)
    assert real_extract_line_deltas("patch", {"diff": "+++ a\n--- b"}) is None
    assert real_extract_line_deltas("read_file", {"diff": "+a"}) is None

    # format_turn_summary (:166-193) — the two real outcome values.
    assert real_format_turn_summary(1.0, TurnTally()) == ""
    assert real_format_turn_summary(3.0, TurnTally()) == "⋯ 3.0s"

    # format_token_flow (:196-209) — thresholds and int() coercion.
    assert real_format_token_flow(0) == ""
    assert real_format_token_flow(-5) == ""
    assert real_format_token_flow(999) == "↓ 999 tok"
    assert real_format_token_flow(1000) == "↓ 1.0k tok"
    assert real_format_token_flow(999999) == "↓ 1000.0k tok"
    assert real_format_token_flow(1000000) == "↓ 1.0M tok"
    assert real_format_token_flow(True) == "↓ 1 tok"
    assert real_format_token_flow(False) == ""
    assert real_format_token_flow(" 1234 ") == "↓ 1.2k tok"
    assert real_format_token_flow("12.5") == ""
    assert real_format_token_flow(1.9) == "↓ 1 tok"
