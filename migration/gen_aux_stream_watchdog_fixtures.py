"""Record deterministic auxiliary-stream-watchdog decisions from the pinned Python source.

F4 port of the CPU-bound, no-I/O decision layer around ``ChatStreamWatchdog``. There is NO
standalone pure helper in ``agent/auxiliary_stream_watchdog.py``: every ported rule is a pure
slice of a REAL method, executed here with an injected clock, a fake timer and a null lock so
no thread, socket, sleep, env, filesystem, config loader, agent or LLM is touched.

Real methods executed directly (with ``awake_seconds`` replaced by an injected constant):

* ``ChatStreamWatchdog._rearm`` (``agent/auxiliary_stream_watchdog.py:81-88``) — the
  re-arm/heartbeat decision; ``threading.Timer`` is replaced by a recorder (no thread started).
* ``ChatStreamWatchdog._fire`` (``:102-115``) — the retired / reschedule / fired verdict;
  the socket shutdown at ``:113-115`` is disabled by injecting ``_sock = None``.
* ``ChatStreamWatchdog.timeout_error`` (``:124-134``) — the exact no-progress vs stalled wording.

Inlined pure slices of real functions (no independent rule invented):

* ``chat_stream_windows``' final timeout clamp (``:154-158``); its config/contextvar resolution
  (``:144-153``) reads live state, so the resolved windows are injected as facts.
* ``consume_chat_stream``' terminal-chunk rule (``:179-180``).
* ``_AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS`` (``agent/auxiliary_client.py:405``) is the 60s
  default; importing that module pulls heavy deps, so the literal is cited rather than imported.

The Rust replay is ``rust/hermes_core/tests/aux_stream_watchdog_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_aux_stream_watchdog_fixtures.py
"""

from __future__ import annotations

import contextlib
import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_stream_watchdog as watchdog_mod  # noqa: E402 — real, pinned source
from agent.auxiliary_stream_watchdog import ChatStreamWatchdog  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_stream_watchdog.json"

# agent/auxiliary_client.py:405 (verbatim literal; that module has heavy import deps).
AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS = 60.0


# ---- execute the REAL methods with injected clock / fake timer / null lock -----------------


@contextlib.contextmanager
def injected_clock(now: float):
    """Replace the module's awake clock with an injected constant, then restore it."""
    original = watchdog_mod.awake_seconds
    watchdog_mod.awake_seconds = lambda: now
    try:
        yield
    finally:
        watchdog_mod.awake_seconds = original


class _FakeTimer:
    """Stand-in for threading.Timer: records cancel(), never starts a thread."""

    def __init__(self) -> None:
        self.cancelled = False

    def cancel(self) -> None:
        self.cancelled = True


def _blank_watchdog() -> ChatStreamWatchdog:
    """A real ChatStreamWatchdog shell with no side-effecting resources attached."""
    obj = object.__new__(ChatStreamWatchdog)
    obj._lock = contextlib.nullcontext()  # no threading.Lock
    obj._timer = None
    obj._deadline = None
    obj._generation = 0
    obj._done = False
    obj.fired = False
    obj.saw_progress = False
    obj._sock = None  # disables _shutdown_socket in real _fire
    obj.window = 0.0
    obj.first_token_window = None
    obj._started = 0.0
    obj._scheduled = []
    obj._schedule = lambda delay: obj._scheduled.append(delay)  # no threading.Timer
    return obj


def rearm_deadline(now: float, window: float) -> float:
    """Pure slice of real ``_rearm`` (`:84`): ``awake_seconds() + window``."""
    return now + window


def rearm_needed(
    previous_deadline: float | None, now: float, window: float, timer_pending: bool
) -> bool:
    """Run the REAL ``_rearm`` (`:81-88`) with an injected clock and fake timer."""
    obj = _blank_watchdog()
    obj._deadline = previous_deadline
    obj._timer = _FakeTimer() if timer_pending else None
    with injected_clock(now):
        obj._rearm(window)
    return bool(obj._scheduled)


def fire_remaining(deadline: float | None, now: float) -> float:
    """Pure slice of real ``_fire`` (`:108`); ``None`` deadline never reaches the subtraction."""
    return 0.0 if deadline is None else deadline - now


def fire_verdict(
    done: bool,
    deadline: float | None,
    generation: int,
    timer_generation: int,
    now: float,
) -> str:
    """Run the REAL ``_fire`` (`:102-115`) with an injected clock and no socket."""
    obj = _blank_watchdog()
    obj._done = done
    obj._deadline = deadline
    obj._generation = generation
    with injected_clock(now):
        obj._fire(timer_generation)
    if obj.fired:
        return "fired"
    if obj._scheduled:
        return "reschedule"
    return "retired"


def timeout_kind(saw_progress: bool) -> str:
    """Pure branch of real ``timeout_error`` (`:128`)."""
    return "stalled" if saw_progress else "no_progress"


def timeout_message(
    saw_progress: bool,
    first_token_window: float | None,
    window: float,
    started: float,
    now: float,
) -> str:
    """Run the REAL ``timeout_error`` (`:124-134`) with an injected clock."""
    obj = _blank_watchdog()
    obj.saw_progress = saw_progress
    obj.first_token_window = first_token_window
    obj.window = window
    obj._started = started
    with injected_clock(now):
        return str(obj.timeout_error())


# ---- inlined pure slices of the remaining real functions -------------------


def clamp_windows(
    window: float, first_token_window: float | None, request_timeout: float | None
) -> list:
    """Final clamp of real ``chat_stream_windows`` (`:154-158`)."""
    if request_timeout is not None and request_timeout > 0:
        window = min(window, float(request_timeout))
        first_token_window = (
            min(first_token_window, float(request_timeout))
            if first_token_window is not None
            else None
        )
    return [window, first_token_window]


def consume_verdict(fired: bool, finish_reason: bool) -> str:
    """Terminal-chunk rule of real ``consume_chat_stream`` (`:179-180`)."""
    return "raise_timeout" if fired and not finish_reason else "keep_response"


def watch_verdict(fire: str, consume: str, saw_progress: bool) -> str:
    """Compose the real per-method outcomes into the emitted watchdog verdict."""
    if fire in ("retired", "reschedule"):
        return fire
    if consume == "keep_response":
        return "keep_response"
    return "stalled" if saw_progress else "no_progress"


# ---- deterministic case construction ---------------------------------------


def facts(**overrides: object) -> dict:
    """All injected facts for one fire tick, with safe defaults."""
    base = {
        "done": False,
        "deadline": 1060.0,
        "generation": 2,
        "timer_generation": 2,
        "now": 1000.0,
        "timer_pending": True,
        "previous_deadline": 1060.0,
        "window": 60.0,
        "first_token_window": 300.0,
        "started": 997.0,
        "saw_progress": False,
        "finish_reason": False,
        "request_timeout": None,
    }
    base.update(overrides)
    return base


CASES = [
    # 1. Pending timer, deadline still 60s away: heartbeat reschedules.
    {"name": "first_token_window_reschedules", "facts": facts()},
    # 2. Deadline reached before any token: no-progress timeout.
    {"name": "first_token_no_progress_stall", "facts": facts(now=1060.0, started=1000.0)},
    # 3. Deadline reached after a token: mid-stream stall.
    {
        "name": "mid_stream_stall_goes_stalled",
        "facts": facts(now=1060.0, started=700.0, saw_progress=True),
    },
    # 4. Terminal chunk present: a fired watchdog is teardown, not an error.
    {
        "name": "terminal_chunk_fired_keeps_response",
        "facts": facts(now=1060.0, started=700.0, saw_progress=True, finish_reason=True),
    },
    # 5-7. The three retired paths of real _fire (:106).
    {"name": "finished_watchdog_retired", "facts": facts(done=True, now=1060.0)},
    {"name": "unarmed_watchdog_retired", "facts": facts(deadline=None, now=1060.0)},
    {"name": "stale_timer_generation_retired", "facts": facts(timer_generation=1, now=1060.0)},
    # 8-9. An overdue deadline and one exactly at the deadline both fire (remaining > 0 is the
    # only reschedule case; the comparison is strict).
    {"name": "overdue_deadline_fires", "facts": facts(now=1060.5, started=997.0)},
    {"name": "exactly_at_deadline_fires", "facts": facts(now=1060.0, started=997.0)},
    # 10-13. The four real _rearm branches.
    {
        "name": "no_timer_pending_always_rearms",
        "facts": facts(timer_pending=False, previous_deadline=None),
    },
    {
        "name": "pending_timer_no_previous_deadline",
        "facts": facts(timer_pending=True, previous_deadline=None),
    },
    {
        "name": "first_token_swaps_to_shorter_window",
        "facts": facts(previous_deadline=1300.0, window=60.0),
    },
    {
        "name": "later_deadline_keeps_pending_timer",
        "facts": facts(previous_deadline=1040.0, window=60.0),
    },
    # 14-18. chat_stream_windows' final clamp (:154-158).
    {
        "name": "request_timeout_clamps_both_windows",
        "facts": facts(window=300.0, first_token_window=900.0, request_timeout=120.0),
    },
    {
        "name": "request_timeout_clamps_window_only",
        "facts": facts(window=300.0, first_token_window=None, request_timeout=45.0),
    },
    {"name": "no_request_timeout_keeps_windows", "facts": facts(request_timeout=None)},
    {"name": "zero_request_timeout_ignored", "facts": facts(request_timeout=0.0)},
    {"name": "negative_request_timeout_ignored", "facts": facts(request_timeout=-5.0)},
    # 19-20. Exact real timeout_error wording at the formatting edges.
    {
        "name": "zero_first_token_window_message",
        "facts": facts(now=1060.0, deadline=1060.0, started=1000.0, first_token_window=0.0),
    },
    {
        "name": "fractional_window_message",
        "facts": facts(now=1000.5, deadline=1000.5, started=1000.0, window=0.5, saw_progress=True),
    },
    # 21-22. Tiny positive remainder still reschedules; a no-progress stream with a finish
    # reason keeps the response instead of raising.
    {"name": "reschedule_with_tiny_remaining", "facts": facts(now=1059.5, deadline=1060.0)},
    {
        "name": "keep_response_without_progress",
        "facts": facts(now=1060.0, started=1000.0, finish_reason=True),
    },
]


def _expected(f: dict) -> dict:
    new_deadline = rearm_deadline(f["now"], f["window"])
    remaining = fire_remaining(f["deadline"], f["now"])
    fire = fire_verdict(
        f["done"], f["deadline"], f["generation"], f["timer_generation"], f["now"]
    )
    kind = timeout_kind(f["saw_progress"])
    consume = consume_verdict(fire == "fired", f["finish_reason"])
    verdict = watch_verdict(fire, consume, f["saw_progress"])
    return {
        "rearm_deadline": new_deadline,
        "rearm_needed": rearm_needed(
            f["previous_deadline"], f["now"], f["window"], f["timer_pending"]
        ),
        "fire_remaining": remaining,
        "fire_verdict": fire,
        "timeout_kind": kind,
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


def main() -> None:
    cases = [{**case, "expected": _expected(case["facts"])} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
