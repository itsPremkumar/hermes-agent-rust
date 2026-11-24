"""Python-side freshness guard for the native async-utils fixtures.

Re-executes the pinned REAL helpers ``safe_schedule_threadsafe`` and
``consume_detached_task_result`` from ``agent.async_utils`` over each recorded literal case (fake
loop/coroutine/logger/task only — no live event loop, thread, clock or logging config) and checks
the outcomes still match ``migration/fixtures/async_utils.json``. The Rust replay is
``rust/hermes_core/tests/async_utils_parity.rs``.

A change to either helper fails this guard until the fixture is regenerated with
``migration/gen_async_utils_fixtures.py``. Freshness only — no crate build, no tool execution, no
LLM, no real user home, config, network, clock or lock held across calls.
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.async_utils import (  # noqa: E402
    consume_detached_task_result,
    safe_schedule_threadsafe,
)
from gen_async_utils_fixtures import (  # noqa: E402
    CASES,
    DEFAULT_LOG_LEVEL,
    DEFAULT_LOG_MESSAGE,
    EXPECTED_KEYS,
    FACT_KEYS,
    LOG_CALL_KEYS,
    FakeCoroutine,
    FakeLogger,
    FakeLoop,
    FakeTask,
    _expected,
)

FIXTURE = _HERE / "fixtures" / "async_utils.json"

BOOL_FACT_KEYS = {
    "loop_is_none",
    "is_coroutine",
    "loop_call_raises",
    "loop_call_error_is_exception",
    "logger_is_none",
}

SCHEDULES = {"scheduled", "suppressed", "propagated"}
CONSUMES = {"observed", "swallowed", "propagated"}
EXCEPTION_KINDS = {"none", "cancelled", "exception", "other_base"}


def test_async_utils_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        # The outcomes come from executing the REAL helpers on injected fakes.
        assert case["expected"] == _expected(source["facts"]), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in BOOL_FACT_KEYS:
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        assert isinstance(case["facts"]["log_message"], str), case["name"]
        assert isinstance(case["facts"]["log_level"], int), case["name"]
        assert isinstance(case["facts"]["exception_text"], str), case["name"]
        assert case["facts"]["exception_kind"] in EXCEPTION_KINDS, case["name"]

        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["schedule"] in SCHEDULES, case["name"]
        assert case["expected"]["consume"] in CONSUMES, case["name"]
        assert isinstance(case["expected"]["future_returned"], bool), case["name"]
        assert isinstance(case["expected"]["coroutine_closed"], bool), case["name"]
        log_call = case["expected"]["log_call"]
        if log_call is not None:
            assert set(log_call) == LOG_CALL_KEYS, case["name"]
            assert isinstance(log_call["level"], int), case["name"]
            assert isinstance(log_call["message"], str), case["name"]
            assert isinstance(log_call["rendered"], str), case["name"]
            assert isinstance(log_call["used_default_logger"], bool), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented API)."""
    # safe_schedule_threadsafe (async_utils.py:20-40): loop None / non-coroutine / caught
    # Exception failure all close (when a coroutine) and log once, returning None; a BaseException
    # from the loop escapes; a healthy loop returns a Future.
    def schedule(**overrides):
        return safe_schedule_threadsafe(
            FakeCoroutine(),
            FakeLoop(),
            logger=FakeLogger(),
            log_message=DEFAULT_LOG_MESSAGE,
            log_level=DEFAULT_LOG_LEVEL,
            **overrides,
        )

    assert schedule() is not None
    coro = FakeCoroutine()
    logger = FakeLogger()
    assert safe_schedule_threadsafe(coro, None, logger=logger) is None
    assert coro.closed
    assert len(logger.calls) == 1
    assert logger.calls[0][2][0] == DEFAULT_LOG_MESSAGE
    assert logger.calls[0][0] == DEFAULT_LOG_LEVEL

    coro = FakeCoroutine()
    assert safe_schedule_threadsafe(coro, FakeLoop(), logger=FakeLogger()) is not None
    assert not coro.closed

    coro = FakeCoroutine()
    assert (
        safe_schedule_threadsafe(coro, FakeLoop(raises=RuntimeError("Event loop is closed")), logger=FakeLogger())
        is None
    )
    assert coro.closed

    coro = FakeCoroutine()
    try:
        safe_schedule_threadsafe(coro, FakeLoop(raises=asyncio.CancelledError()), logger=FakeLogger())
    except BaseException:
        pass
    else:
        raise AssertionError("CancelledError must escape `except Exception`")
    assert not coro.closed  # a propagating error never reaches the recovery body (`:37-38`)

    # consume_detached_task_result (async_utils.py:43-50): CancelledError and Exception are
    # swallowed; another BaseException propagates.
    consume_detached_task_result(FakeTask())
    consume_detached_task_result(FakeTask(raises=RuntimeError("task failed")))
    consume_detached_task_result(FakeTask(raises=asyncio.CancelledError()))
    try:
        consume_detached_task_result(FakeTask(raises=KeyboardInterrupt()))
    except BaseException:
        pass
    else:
        raise AssertionError("KeyboardInterrupt must escape the `except` tuple")
