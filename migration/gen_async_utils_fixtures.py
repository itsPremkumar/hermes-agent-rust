"""Record deterministic async/sync bridging decisions from the pinned Python.

F4 async-utils port of the CPU-bound decision layer of ``agent/async_utils.py``: the leak-safe
schedule gate ``safe_schedule_threadsafe`` (:20-40) and the detached-task callback
``consume_detached_task_result`` (:43-50). Both helpers are imported from the REAL pinned source
and EXECUTED here on injected fakes (a fake loop whose ``call_soon_threadsafe`` never drives a
callback, a ``collections.abc.Coroutine`` fake with a recorded ``close()``, a fake logger and a
fake task). No real event loop, thread, clock, filesystem, network, logger config or LLM is used.

The outcomes of those real executions are recorded as the fixture's ``expected`` block and replayed
by ``rust/hermes_core/tests/async_utils_parity.rs``. A change to either helper fails the freshness
guard in ``migration/test_async_utils_parity.py`` until the fixture is regenerated.

Run with the pinned test python:
  <test python> migration/gen_async_utils_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import sys
from collections.abc import Coroutine as ABCCoroutine
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.async_utils import (  # noqa: E402
    consume_detached_task_result,
    safe_schedule_threadsafe,
)

OUT = _REPO / "migration" / "fixtures" / "async_utils.json"

FACT_KEYS = {
    "loop_is_none",
    "is_coroutine",
    "loop_call_raises",
    "loop_call_error_is_exception",
    "logger_is_none",
    "log_message",
    "log_level",
    "exception_text",
    "exception_kind",
}

EXPECTED_KEYS = {
    "schedule",
    "future_returned",
    "coroutine_closed",
    "log_call",
    "consume",
}

LOG_CALL_KEYS = {"level", "message", "rendered", "used_default_logger"}

DEFAULT_LOG_MESSAGE = "Failed to schedule coroutine on loop"
DEFAULT_LOG_LEVEL = 10  # logging.DEBUG


# ---- injected fakes: no live loop, coroutine, future, logger or task --------


class FakeCoroutine(ABCCoroutine):
    """A `collections.abc.Coroutine`, so `asyncio.iscoroutine` accepts it; close is observable."""

    def __init__(self) -> None:
        self.closed = False

    def __await__(self):
        return iter(())

    def send(self, value=None):
        raise StopIteration

    def throw(self, *args):
        raise StopIteration

    def close(self) -> None:
        self.closed = True


class FakeLoop:
    """Accepts `call_soon_threadsafe` but never invokes the callback: no loop ever runs."""

    def __init__(self, raises: BaseException | None = None) -> None:
        self.raises = raises
        self.callback = None

    def call_soon_threadsafe(self, callback, *args) -> None:
        if self.raises is not None:
            raise self.raises
        self.callback = callback


class FakeLogger:
    """Records the single `log.log(level, fmt, *args)` call of `async_utils.py:39`."""

    def __init__(self) -> None:
        self.calls: list[tuple] = []

    def log(self, level, fmt, *args) -> None:
        self.calls.append((level, fmt, args))


class FakeTask:
    """A task whose `exception()` either returns normally or raises an injected error family."""

    def __init__(self, raises: BaseException | None = None) -> None:
        self.raises = raises

    def exception(self):
        if self.raises is not None:
            raise self.raises
        return None


def _loop_error(facts: dict) -> BaseException | None:
    if not facts["loop_call_raises"]:
        return None
    if facts["loop_call_error_is_exception"]:
        return RuntimeError(facts["exception_text"])
    return asyncio.CancelledError()  # a BaseException outside `except Exception` (:36)


def _task_error(kind: str) -> BaseException | None:
    # The exact exception family is what `except (asyncio.CancelledError, Exception)` (:49) sees.
    if kind == "cancelled":
        return asyncio.CancelledError()
    if kind == "exception":
        return RuntimeError("task failed")
    if kind == "other_base":
        return KeyboardInterrupt()
    return None


def _expected(facts: dict) -> dict:
    """Execute both REAL helpers on fakes built solely from the injected facts."""
    coro = FakeCoroutine() if facts["is_coroutine"] else object()
    loop = None if facts["loop_is_none"] else FakeLoop(raises=_loop_error(facts))
    explicit_logger = None if facts["logger_is_none"] else FakeLogger()
    default_logger = FakeLogger()

    # :31 — `logger if logger is not None else _DEFAULT_LOGGER`; patch the module default so the
    # default-logger branch is observed without touching any real logging handler.
    with patch("agent.async_utils._DEFAULT_LOGGER", default_logger):
        try:
            future = safe_schedule_threadsafe(
                coro,
                loop,
                logger=explicit_logger,
                log_message=facts["log_message"],
                log_level=facts["log_level"],
            )
            schedule = "scheduled" if future is not None else "suppressed"
        except BaseException:
            # `except Exception` (:36) did not catch this error family.
            schedule = "propagated"

    closed = isinstance(coro, FakeCoroutine) and coro.closed
    active_logger = default_logger if explicit_logger is None else explicit_logger
    log_call = None
    if active_logger.calls:
        level, fmt, args = active_logger.calls[0]
        log_call = {
            "level": level,
            "message": args[0],
            "rendered": fmt % args,
            "used_default_logger": explicit_logger is None,
        }

    task = FakeTask(raises=_task_error(facts["exception_kind"]))
    try:
        consume_detached_task_result(task)
        consume = "observed" if facts["exception_kind"] == "none" else "swallowed"
    except BaseException:
        consume = "propagated"

    return {
        "schedule": schedule,
        "future_returned": schedule == "scheduled",
        "coroutine_closed": closed,
        "log_call": log_call,
        "consume": consume,
    }


# ---- deterministic cases ---------------------------------------------------


def case(name: str, **overrides) -> dict:
    facts = {
        "loop_is_none": False,
        "is_coroutine": True,
        "loop_call_raises": False,
        "loop_call_error_is_exception": True,
        "logger_is_none": True,
        "log_message": DEFAULT_LOG_MESSAGE,
        "log_level": DEFAULT_LOG_LEVEL,
        "exception_text": "",
        "exception_kind": "none",
    }
    facts.update(overrides)
    assert set(facts) == FACT_KEYS, (name, set(facts) ^ FACT_KEYS)
    return {"name": name, "facts": facts, "expected": _expected(facts)}


CASES = [
    # 1-4. Successful scheduling: the Future is returned, no close, no log (:35).
    case("schedule_ok_default_logger"),
    case(
        "schedule_ok_explicit_logger",
        logger_is_none=False,
        log_level=30,
        exception_kind="exception",
    ),
    case(
        "schedule_ok_custom_message",
        logger_is_none=False,
        log_message="schedule refused",
        log_level=40,
        exception_kind="cancelled",
    ),
    case(
        "schedule_ok_consumer_other_base",
        log_message="ignored on success",
        log_level=50,
        exception_kind="other_base",
    ),
    # 5-7. `loop is None` (:33-34): caught, coroutine closed, one log, `None` (:36-40).
    case(
        "schedule_loop_none_closes",
        loop_is_none=True,
        exception_text="loop is None",
    ),
    case(
        "schedule_loop_none_explicit_logger",
        loop_is_none=True,
        exception_text="loop is None",
        logger_is_none=False,
        log_message="bridge failed",
        log_level=20,
    ),
    case(
        "schedule_loop_none_non_coroutine",
        loop_is_none=True,
        is_coroutine=False,
        exception_text="loop is None",
    ),
    # 8-9. Non-coroutine rejected by `run_coroutine_threadsafe` at :35 (TypeError is an Exception).
    case(
        "schedule_non_coroutine_rejected",
        is_coroutine=False,
        exception_text="A coroutine object is required",
    ),
    case(
        "schedule_non_coroutine_custom_message",
        is_coroutine=False,
        exception_text="A coroutine object is required",
        log_message="bad coro",
        log_level=50,
        logger_is_none=False,
    ),
    # 10-11. `loop.call_soon_threadsafe` raises an Exception: caught, closed, logged (:36-40).
    case(
        "schedule_loop_closed",
        loop_call_raises=True,
        exception_text="Event loop is closed",
    ),
    case(
        "schedule_loop_shutdown_error",
        loop_call_raises=True,
        exception_text="shutdown in progress",
        log_message="could not schedule",
        log_level=40,
        logger_is_none=False,
    ),
    # 12-13. A BaseException from the loop escapes `except Exception` (:36): no close, no log.
    case(
        "schedule_loop_cancelled_propagates",
        loop_call_raises=True,
        loop_call_error_is_exception=False,
    ),
    case(
        "schedule_loop_keyboard_propagates",
        loop_call_raises=True,
        loop_call_error_is_exception=False,
        exception_kind="cancelled",
    ),
    # 14-17. `task.exception()` families (:48-50).
    case(
        "consume_none_observed",
        log_message="not logged on success",
    ),
    case("consume_cancelled_swallowed", exception_kind="cancelled"),
    case("consume_exception_swallowed", exception_kind="exception"),
    case("consume_other_base_propagated", exception_kind="other_base"),
    # 18-22. Mixed branches, pinning both helpers in one closed fact bundle.
    case(
        "mixed_loop_none_and_cancelled",
        loop_is_none=True,
        exception_text="loop is None",
        exception_kind="cancelled",
    ),
    case(
        "mixed_non_coroutine_and_exception",
        is_coroutine=False,
        exception_text="A coroutine object is required",
        exception_kind="exception",
    ),
    case(
        "mixed_loop_error_and_other_base",
        loop_call_raises=True,
        exception_text="loop closed",
        exception_kind="other_base",
    ),
    case(
        "mixed_propagated_and_observed",
        loop_call_raises=True,
        loop_call_error_is_exception=False,
        log_message="must not appear",
        log_level=60,
    ),
    case(
        "mixed_propagated_explicit_logger",
        loop_call_raises=True,
        loop_call_error_is_exception=False,
        logger_is_none=False,
        exception_kind="exception",
    ),
]


def main() -> None:
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(CASES, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(CASES)} cases)")


if __name__ == "__main__":
    main()
