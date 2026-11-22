"""Record deterministic per-turn summary decisions from the pinned Python source.

F4 port of the CPU-bound, no-I/O slice of `agent/turn_summary.py`. The REAL Python helpers
used here (imported directly and *executed* on injected facts, with source citations):

* ``format_elapsed`` (:147-153), ``_pluralize`` (:156-163), ``_extract_line_deltas``
  (:76-102), ``format_turn_summary`` (:166-193), ``format_token_flow`` (:196-209), and the
  ``TurnSummaryCollector`` / ``TurnTally`` collection decision (:59-144).
* The constants ``SUMMARY_PREFIX`` (:25), ``_MIN_TOOLLESS_SECONDS`` (:27), ``_MAX_SEGMENTS``
  (:29), ``_VERB_PRIORITY`` (:54) and ``_EDIT_VERB`` (:52).

``format_turn_summary`` builds its segments inline, so the small ``_segments`` slice below
reproduces lines 172-184 verbatim (using the real ``_pluralize``, ``_VERB_PRIORITY`` and
``_EDIT_VERB``) to record the pre-truncation segments and the truncation decision. Every
input is a literal injected fact — no real user home, config, network, clock, filesystem,
agent or LLM call. The Rust replay is ``rust/hermes_core/tests/turn_summary_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_turn_summary_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.turn_summary import (  # noqa: E402 — real, side-effect-free pure source
    SUMMARY_PREFIX,
    TurnSummaryCollector,
    _EDIT_VERB as EDIT_VERB,
    _MAX_SEGMENTS as MAX_SEGMENTS,
    _MIN_TOOLLESS_SECONDS as MIN_TOOLLESS_SECONDS,
    _VERB_PRIORITY as VERB_PRIORITY,
    _pluralize as pluralize,
    format_elapsed,
    format_token_flow,
    format_turn_summary,
)

OUT = _REPO / "migration" / "fixtures" / "turn_summary.json"


def _segments(tally) -> list[str]:
    """Reproduce the segment-building slice of format_turn_summary (:172-184) verbatim."""
    ordered = [v for v in VERB_PRIORITY if v in tally.verbs] + [
        v for v in tally.verbs if v not in VERB_PRIORITY
    ]
    segments: list[str] = []
    for verb in ordered:
        parts = [pluralize(count, plural) for plural, count in tally.verbs[verb].items() if count]
        if not parts:
            continue
        segment = f"{verb} {', '.join(parts)}"
        if verb == EDIT_VERB and tally.has_line_deltas:
            segment += f" +{tally.lines_added} -{tally.lines_removed}"
        segments.append(segment)
    if tally.other_tools:
        segments.append(f"called {pluralize(tally.other_tools, 'tools')}")
    return segments


# ---- deterministic cases ---------------------------------------------------


def ev(name, result=None, is_error=False):
    return {"name": name, "result": result, "is_error": is_error}


def case(
    name,
    events,
    *,
    elapsed=12.4,
    max_segments=MAX_SEGMENTS,
    arrow="↓",
    tokens=0,
):
    return {
        "name": name,
        "input": {
            "events": events,
            "elapsed": elapsed,
            "max_segments": max_segments,
            "arrow": arrow,
            "tokens": tokens,
        },
    }


CASES = [
    # 1-2. Eligibility: empty + fast is a plain chat reply (""); empty + slow still shows time.
    case("empty_fast_suppressed", [], elapsed=1.0),
    case("empty_slow_elapsed_only", [], elapsed=3.0),
    # 3-5. Deltas only for patch results: a write_file diff is ignored, while a patch dict
    # diff and a patch JSON-string diff are counted (headers stripped).
    case("write_file_diff_ignored", [ev("write_file", {"diff": "+1\n-2\n"})]),
    case(
        "patch_dict_diff",
        [ev("patch", {"diff": "--- a\n+++ b\n+one\n+two\n-three\n"})],
    ),
    case("patch_json_string_diff", [ev("patch", '{"diff": "+a\\n-b"}')]),
    # 6-7. An all-header diff is "unknown" (not +0 -0); a non-JSON string is ignored.
    case("patch_no_plus_minus_unknown", [ev("patch", {"diff": "+++ a\n--- b"})]),
    case("patch_invalid_json", [ev("patch", "not json")]),
    # 8-9. Failed calls and internal (_-prefixed) tools never over-claim work.
    case("failed_edit_skipped", [ev("write_file", is_error=True), ev("read_file")]),
    case("internal_tool_skipped", [ev("_thinking"), ev("terminal")]),
    # 10. Unlisted (plugin/MCP) tools fall into the generic "called N tools" bucket.
    case("unknown_plugin_bucket", [ev("unknown_plugin"), ev("mcp_xyz")]),
    # 11. Singular-from-plural copy across several noun forms.
    case(
        "singular_plurals",
        [ev("read_file"), ev("web_extract"), ev("terminal")],
    ),
    # 12. Priority order (edited, read, ran) wins regardless of event order.
    case(
        "priority_order_ignores_event_order",
        [ev("terminal"), ev("web_extract"), ev("write_file"), ev("read_file")],
    ),
    # 13. Verbs outside the priority list keep first-seen order (memory before delegated).
    case(
        "first_seen_extra_verbs",
        [
            ev("memory"),
            ev("skill_view"),
            ev("write_file"),
            ev("todo_list"),
            ev("delegate_task"),
        ],
    ),
    # 14. Several nouns under one verb render as a comma-separated list.
    case(
        "multiple_nouns_same_verb",
        [ev("read_file"), ev("read_file"), ev("read_file"), ev("web_extract"), ev("web_extract")],
    ),
    # 15-18. Truncation: collapse to "+N more", the one-segment floor, disabled (<=0),
    # and exactly at the limit (no collapse).
    case(
        "truncate_max_two",
        [
            ev("write_file", {"diff": "+1"}),
            ev("read_file"),
            ev("terminal"),
            ev("web_extract"),
            ev("unknown_plugin"),
        ],
        max_segments=2,
    ),
    case(
        "truncate_max_one",
        [ev("write_file"), ev("read_file"), ev("terminal")],
        max_segments=1,
    ),
    case(
        "truncate_zero_disabled",
        [ev("write_file"), ev("read_file"), ev("terminal"), ev("web_extract"), ev("terminal")],
        max_segments=0,
    ),
    case(
        "exactly_at_limit",
        [ev("write_file"), ev("read_file"), ev("terminal"), ev("unknown_plugin")],
        max_segments=4,
    ),
    # 19-20. Elapsed copy: banker's rounding into minutes and a sub-second half-to-even tie.
    case("elapsed_bankers_rounding", [ev("terminal")], elapsed=119.5),
    case("elapsed_subsecond_half_even", [ev("terminal")], elapsed=1.25),
    # 21-24. Token-flow levels: raw, k, the 999999->1000.0k boundary and millions.
    case("token_flow_raw", [ev("terminal")], tokens=999),
    case("token_flow_k", [ev("terminal")], tokens=1234),
    case("token_flow_k_boundary", [ev("terminal")], tokens=999999),
    case("token_flow_millions", [ev("terminal")], tokens=2500000),
    # 24-25. Custom arrow + numeric-string count (non-positive / bad counts are pinned in
    # the freshness test's direct-rules checks).
    case("token_flow_custom_arrow", [ev("terminal")], tokens=" 1500 ", arrow="↑"),
]


def _expected(source: dict) -> dict:
    inp = source["input"]
    collector = TurnSummaryCollector()
    collector.begin()
    for event in inp["events"]:
        collector.record_tool(event["name"], result=event["result"], is_error=event["is_error"])
    tally = collector.tally

    segments = _segments(tally)
    line = format_turn_summary(inp["elapsed"], tally, max_segments=inp["max_segments"])
    truncated = inp["max_segments"] > 0 and len(segments) > inp["max_segments"]
    return {
        "tally": {
            "verbs": [
                [verb, [[plural, count] for plural, count in nouns.items()]]
                for verb, nouns in tally.verbs.items()
            ],
            "other_tools": tally.other_tools,
            "lines_added": tally.lines_added,
            "lines_removed": tally.lines_removed,
            "has_line_deltas": tally.has_line_deltas,
        },
        "total_tools": tally.total_tools,
        "format_elapsed": format_elapsed(inp["elapsed"]),
        "segments": segments,
        "verdict": "suppressed" if line == "" else "rendered",
        "summary": line,
        "truncated": truncated,
        "token_flow": format_token_flow(inp["tokens"], arrow=inp["arrow"]),
    }


def main() -> None:
    cases = [{**source, "expected": _expected(source)} for source in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)  prefix={SUMMARY_PREFIX!r} min={MIN_TOOLLESS_SECONDS}")


if __name__ == "__main__":
    main()
