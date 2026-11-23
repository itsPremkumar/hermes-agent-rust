"""Python-side freshness guard for the native auxiliary-stream-watchdog fixtures.

Re-runs the pinned real ``ChatStreamWatchdog`` methods (injected clock, fake timer, null lock)
and the inlined pure slices over every recorded literal case, then checks the result still
matches ``migration/fixtures/aux_stream_watchdog.json``. The Rust replay is
``rust/hermes_core/tests/aux_stream_watchdog_parity.rs``.

The three real methods are imported from ``agent/auxiliary_stream_watchdog.py`` and executed
with an injected clock — they own a timer, a lock and a socket, so the generator replaces those
with a recorder, ``contextlib.nullcontext()`` and ``_sock = None`` rather than changing the
source. A change to the real source or the inlined rules fails this guard until regeneration.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config file,
network, clock, thread, timer, socket, event or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.auxiliary_stream_watchdog as watchdog_mod  # noqa: E402 — real, pinned source
from agent.auxiliary_stream_watchdog import ChatStreamWatchdog  # noqa: E402
from gen_aux_stream_watchdog_fixtures import (  # noqa: E402
    AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS,
    CASES,
    _expected,
    clamp_windows,
    consume_verdict,
    fire_remaining,
    fire_verdict,
    rearm_deadline,
    rearm_needed,
    timeout_kind,
    timeout_message,
    watch_verdict,
)

FIXTURE = _HERE / "fixtures" / "aux_stream_watchdog.json"

FACT_KEYS = {
    "done",
    "deadline",
    "generation",
    "timer_generation",
    "now",
    "timer_pending",
    "previous_deadline",
    "window",
    "first_token_window",
    "started",
    "saw_progress",
    "finish_reason",
    "request_timeout",
}
EXPECTED_KEYS = {
    "rearm_deadline",
    "rearm_needed",
    "fire_remaining",
    "fire_verdict",
    "timeout_kind",
    "timeout_message",
    "clamp_windows",
    "consume_verdict",
    "verdict",
    "is_timeout",
}
FIRE_VERDICTS = {"retired", "reschedule", "fired"}
TIMEOUT_KINDS = {"no_progress", "stalled"}
CONSUME_VERDICTS = {"raise_timeout", "keep_response"}
WATCH_VERDICTS = FIRE_VERDICTS | TIMEOUT_KINDS | {"keep_response"}


def test_aux_stream_watchdog_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    assert AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS == 60.0  # auxiliary_client.py:405

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

        f = case["facts"]
        fire = fire_verdict(
            f["done"], f["deadline"], f["generation"], f["timer_generation"], f["now"]
        )
        consume = consume_verdict(fire == "fired", f["finish_reason"])
        verdict = watch_verdict(fire, consume, f["saw_progress"])
        recomputed = {
            "rearm_deadline": rearm_deadline(f["now"], f["window"]),
            "rearm_needed": rearm_needed(
                f["previous_deadline"], f["now"], f["window"], f["timer_pending"]
            ),
            "fire_remaining": fire_remaining(f["deadline"], f["now"]),
            "fire_verdict": fire,
            "timeout_kind": timeout_kind(f["saw_progress"]),
            "timeout_message": timeout_message(
                f["saw_progress"], f["first_token_window"], f["window"], f["started"], f["now"]
            ),
            "clamp_windows": clamp_windows(
                f["window"], f["first_token_window"], f["request_timeout"]
            ),
            "consume_verdict": consume,
            "verdict": verdict,
            "is_timeout": verdict in ("no_progress", "stalled"),
        }
        assert case["expected"] == recomputed, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in (
            "deadline",
            "now",
            "previous_deadline",
            "window",
            "first_token_window",
            "started",
            "request_timeout",
        ):
            value = case["facts"][key]
            assert value is None or isinstance(value, (int, float)), (case["name"], key)
        for key in ("done", "timer_pending", "saw_progress", "finish_reason"):
            assert isinstance(case["facts"][key], bool), case["name"]
        for key in ("generation", "timer_generation"):
            assert isinstance(case["facts"][key], int), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["fire_verdict"] in FIRE_VERDICTS, case["name"]
        assert case["expected"]["timeout_kind"] in TIMEOUT_KINDS, case["name"]
        assert case["expected"]["consume_verdict"] in CONSUME_VERDICTS, case["name"]
        assert case["expected"]["verdict"] in WATCH_VERDICTS, case["name"]
        assert isinstance(case["expected"]["is_timeout"], bool), case["name"]
        assert len(case["expected"]["clamp_windows"]) == 2, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    assert watchdog_mod.ChatStreamWatchdog is ChatStreamWatchdog

    # Real _rearm (agent/auxiliary_stream_watchdog.py:81-88).
    assert rearm_deadline(1000.0, 60.0) == 1060.0
    assert rearm_needed(1060.0, 1000.0, 60.0, True) is False  # equal deadline: no replace
    assert rearm_needed(None, 1000.0, 60.0, True) is False  # no pending timer replacement
    assert rearm_needed(None, 1000.0, 60.0, False) is True  # timer is None: always schedule
    assert rearm_needed(1300.0, 1000.0, 60.0, True) is True  # first token shortens the window

    # Real _fire (:102-115).
    assert fire_remaining(1060.0, 1000.0) == 60.0
    assert fire_remaining(None, 1000.0) == 0.0
    assert fire_verdict(False, 1060.0, 2, 2, 1000.0) == "reschedule"
    assert fire_verdict(False, 1060.0, 2, 2, 1060.0) == "fired"
    assert fire_verdict(False, 1060.0, 2, 2, 1060.5) == "fired"
    assert fire_verdict(True, 1060.0, 2, 2, 1060.0) == "retired"  # done
    assert fire_verdict(False, None, 2, 2, 1060.0) == "retired"  # unarmed
    assert fire_verdict(False, 1060.0, 2, 1, 1060.0) == "retired"  # stale generation

    # Real timeout_error (:124-134).
    assert timeout_kind(False) == "no_progress"
    assert timeout_kind(True) == "stalled"
    assert timeout_message(False, None, 60.0, 997.0, 1000.0) == (
        "Auxiliary chat stream produced no output within 0.0s "
        "(no-progress timeout, 3.0s elapsed)"
    )
    assert timeout_message(True, 300.0, 60.0, 700.0, 1000.0) == (
        "Auxiliary chat stream stalled: no new output for 60.0s "
        "(300.0s elapsed, timed out)"
    )

    # Inlined chat_stream_windows clamp (:154-158) and consume_chat_stream rule (:179-180).
    assert clamp_windows(300.0, 900.0, 120.0) == [120.0, 120.0]
    assert clamp_windows(300.0, None, 45.0) == [45.0, None]
    assert clamp_windows(300.0, 900.0, None) == [300.0, 900.0]
    assert clamp_windows(300.0, 900.0, 0.0) == [300.0, 900.0]
    assert clamp_windows(300.0, 900.0, -5.0) == [300.0, 900.0]
    assert consume_verdict(True, False) == "raise_timeout"
    assert consume_verdict(True, True) == "keep_response"
    assert consume_verdict(False, False) == "keep_response"
    assert watch_verdict("fired", "raise_timeout", False) == "no_progress"
    assert watch_verdict("fired", "raise_timeout", True) == "stalled"
    assert watch_verdict("fired", "keep_response", True) == "keep_response"
    assert watch_verdict("reschedule", "keep_response", False) == "reschedule"
