"""Record deterministic stream-monitor pure-decision fixtures (F3 stream monitor).

The Python file ``agent/chat_completion_stream_monitor.py`` has no standalone pure
functions: its decisions live inside ``StreamingWaitMonitor`` methods that also read
``time.time()``, mutate agent state and emit notices. Every case below drives the REAL
method with all impure inputs injected, and uses a fake agent / fake monitor namespace
so the emission tail is a no-op that is only observed for classification:

  * ``_claims_liveness``          (lines 38-40)
  * ``_show_prompt_progress``     (lines 146-172)
  * ``_poll_local_load_notice``   (lines 116-144; its in-memory local-load probe is
    stubbed through ``sys.modules`` so no real model server is read)
  * ``_skip_sleep``               (lines 174-184; ``time.time`` patched with now)
  * ``_note_attempt_kill``        (lines 54-81; ``_abandon_wedged_worker`` stubbed)
  * ``_heartbeat``                (lines 186-206; real ``WaitNoticeState.should_emit``)
  * the inline stale check        (line 294; the exact pinned expression is evaluated
    against the real injected ``_stream_stale_timeout`` attribute)

Two genuinely pure helpers called by that file are recorded directly:
  * ``agent.local_prompt_progress.prompt_progress_percent`` (lines 66-75)
  * ``agent.chat_completion_wait_notice._near_deadline`` / ``WaitNoticeState`` (14, 17-18, 87-94)

The Rust port is ``rust/hermes_providers/src/stream_monitor.rs``. No real clock,
sleep, thread, env, fs or network is read. Non-finite floats are encoded as the
string sentinels ``"inf"`` / ``"-inf"`` / ``"nan"`` because JSON has no portable form.
"""

from __future__ import annotations

import contextlib
import json
import math
import sys
import types
from pathlib import Path
from unittest.mock import patch

import agent.chat_completion_stream_monitor as monitor_mod
import agent.chat_completion_wait_notice as wait_notice
import agent.local_prompt_progress as prompt_progress

OUT = Path(__file__).resolve().parent / "fixtures" / "stream_monitor.json"

# The monitor imports this module lazily (line 122). A stub in sys.modules keeps the
# real (dependency-heavy) module from being imported; the probe result is injected.
_LOCAL_STUB = types.ModuleType("agent.chat_completion_local")
_LOCAL_STUB._managed_local_load_notice = lambda agent, kwargs: None


@contextlib.contextmanager
def _local_probe(result: object):
    saved = sys.modules.get("agent.chat_completion_local")
    sys.modules["agent.chat_completion_local"] = _LOCAL_STUB
    with patch.object(_LOCAL_STUB, "_managed_local_load_notice", return_value=result):
        try:
            yield
        finally:
            if saved is None:
                sys.modules.pop("agent.chat_completion_local", None)
            else:
                sys.modules["agent.chat_completion_local"] = saved


def _enc_float(value: float) -> float | str:
    if math.isinf(value):
        return "inf" if value > 0 else "-inf"
    if math.isnan(value):
        return "nan"
    return value


class _FakeAgent:
    def __init__(self) -> None:
        self.events: list[tuple] = []

    def _emit_wait_notice(self, text: str) -> None:
        self.events.append(("notice", text))

    def _touch_activity(self, text: str) -> None:
        self.events.append(("touch", text))

    def _emit_diagnostic_wait(self, text: str) -> None:
        self.events.append(("diag", text))

    def _reset_stream_delivery_tracking(self) -> None:
        self.events.append(("reset",))

    def _buffer_diagnostic_status(self, text: str) -> None:
        self.events.append(("status", text))


def _mon(
    last_load_poll: float = 0.0,
    load_notice_shown: bool = False,
    load_notice_misses: int = 0,
    phase: str | None = None,
    watchdog_label: str | None = None,
    near_shown: bool = False,
) -> types.SimpleNamespace:
    notice = wait_notice.WaitNoticeState()
    notice.phase = phase
    notice.watchdog_label = watchdog_label
    notice.near_shown = near_shown
    return types.SimpleNamespace(
        last_heartbeat=0.0,
        last_load_poll=last_load_poll,
        load_notice_shown=load_notice_shown,
        load_notice_misses=load_notice_misses,
        wait_notice_started_ts=None,
        wait_notice=notice,
    )


def _monitor(**attrs: object) -> monitor_mod.StreamingWaitMonitor:
    obj = object.__new__(monitor_mod.StreamingWaitMonitor)
    base: dict[str, object] = dict(
        agent=_FakeAgent(),
        last_chunk_time={"t": 0.0},
        _liveness_withheld_at=None,
        _mon=_mon(),
        clients=types.SimpleNamespace(diag={}),
        api_kwargs={"model": "test-model"},
        stream_attempt_lock=contextlib.nullcontext(),
        stream_attempt_state={"current": 0},
        _released_attempt=0,
        _last_killed_attempt=0,
        _same_attempt_kills=0,
        worker=None,
        prompt_progress=None,
        _stream_stale_timeout=math.inf,
        deltas_were_sent={"yes": False},
        provider_tool_in_flight={"yes": False},
        result={},
    )
    base.update(attrs)
    for key, value in base.items():
        setattr(obj, key, value)
    return obj


def _progress_payload(payload: dict | None, at: float) -> dict | None:
    return None if payload is None else {"t": at, "progress": payload}


# --- real-method references ---------------------------------------------------------

def claims_ref(withheld: float | None, last_chunk: float) -> str:
    obj = _monitor(_liveness_withheld_at=withheld, last_chunk_time={"t": last_chunk})
    return "claims_liveness" if obj._claims_liveness() else "withholds_liveness"


def stale_ref(now: float, last_chunk: float, timeout: float | None) -> tuple[str, float]:
    obj = _monitor(last_chunk_time={"t": last_chunk}, _stream_stale_timeout=timeout)
    elapsed = now - obj.last_chunk_time["t"]  # pinned line 293
    stale = elapsed > obj._stream_stale_timeout  # pinned line 294
    return ("stale" if stale else "not_stale"), elapsed


def progress_ref(
    now: float,
    last_load_poll: float,
    first_chunk_at: float | None,
    progress: dict | None,
    at: float,
) -> str:
    diag = {} if first_chunk_at is None else {"first_chunk_at": first_chunk_at}
    obj = _monitor(
        _mon=_mon(last_load_poll=last_load_poll),
        last_chunk_time={"t": at},
        clients=types.SimpleNamespace(diag=diag),
        prompt_progress=_progress_payload(progress, at),
    )
    return "prompt_progress" if obj._show_prompt_progress(now) else "no_prompt_progress"


def poll_load_ref(
    now: float,
    last_chunk: float,
    last_load_poll: float,
    shown: bool,
    misses: int,
    present: bool,
) -> tuple[str, dict]:
    mon_state = _mon(last_load_poll=last_load_poll, load_notice_shown=shown, load_notice_misses=misses)
    obj = _monitor(_mon=mon_state, last_chunk_time={"t": last_chunk})
    with _local_probe("llama loading" if present else None):
        got = obj._poll_local_load_notice(now)
    if got:
        progress_shown = any(
            event[0] == "notice" and "processing prompt" in event[1]
            for event in obj.agent.events
        )
        label = "prompt_progress" if progress_shown else "load_notice_shown"
    elif mon_state.last_load_poll != now:
        label = "skip_local_load"  # gate failed; the probe was never polled
    elif shown and not mon_state.load_notice_shown:
        label = "clear_load_notice"
    else:
        label = "keep_load_notice"
    return label, {
        "last_load_poll": mon_state.last_load_poll,
        "load_notice_shown": mon_state.load_notice_shown,
        "load_notice_misses": mon_state.load_notice_misses,
    }


def skip_sleep_ref(last_chunk: float, last_heartbeat: float, slept: float, now: float) -> tuple[str, float, float]:
    mon_state = _mon()
    mon_state.last_heartbeat = last_heartbeat
    obj = _monitor(_mon=mon_state, last_chunk_time={"t": last_chunk})
    with patch.object(monitor_mod.time, "time", lambda: now):
        obj._skip_sleep(slept)
    return ("sleep_skipped" if slept > 0 else "sleep_unchanged",
            obj.last_chunk_time["t"], mon_state.last_heartbeat)


def kill_ref(
    attempt: int,
    released: int,
    last_killed: int,
    kills: int,
    worker: bool,
    last_chunk: float,
    withheld: float | None,
) -> tuple[str, dict]:
    obj = _monitor(
        stream_attempt_state={"current": attempt},
        _released_attempt=released,
        _last_killed_attempt=last_killed,
        _same_attempt_kills=kills,
        worker=object() if worker else None,
        last_chunk_time={"t": last_chunk},
        _liveness_withheld_at=withheld,
    )
    with patch.object(monitor_mod.logger, "error"):
        if worker:
            with patch.object(
                monitor_mod.StreamingWaitMonitor,
                "_abandon_wedged_worker",
                lambda self, *args: None,
            ):
                got = obj._note_attempt_kill(90.0, "stale")
        else:
            got = obj._note_attempt_kill(90.0, "stale")

    # Derive the branch from the pinned conditions (lines 63-80) and cross-check both
    # the method's real boolean return and the state it actually mutated.
    if attempt == released:  # line 63
        label = "kill_not_counted"
        next_kills, next_withheld, next_attempt = kills, withheld, last_killed
    else:
        rekill = bool(attempt) and attempt == last_killed  # line 65
        next_attempt = attempt
        next_kills = kills + 1 if rekill else 1  # line 67
        next_withheld = withheld if rekill else None  # lines 68-69
        if not attempt or next_kills < monitor_mod._STALE_ABANDON_KILLS:  # line 70
            label = "kill_not_counted"
        elif worker:  # lines 72-74
            label = "abandon_worker"
        else:  # lines 75-81
            label = "withhold_inline_liveness"
            next_withheld = last_chunk
    expected = {
        "last_killed_attempt": next_attempt,
        "same_attempt_kills": next_kills,
        "liveness_withheld_at": (
            None if next_withheld is None else _enc_float(next_withheld)
        ),
    }
    actual = {
        "last_killed_attempt": obj._last_killed_attempt,
        "same_attempt_kills": obj._same_attempt_kills,
        "liveness_withheld_at": (
            None if obj._liveness_withheld_at is None else _enc_float(obj._liveness_withheld_at)
        ),
    }
    if got != (label == "abandon_worker") or actual != expected:
        raise AssertionError(f"kill_ref mismatch: {label} / {got} / {actual} != {expected}")
    return label, expected


def heartbeat_ref(
    waiting_secs: int,
    first_chunk_at: float | None,
    withheld: float | None,
    last_chunk: float,
    stale: float | None,
    phase: str | None,
    watchdog_label: str | None,
    near_shown: bool,
) -> dict:
    mon_state = _mon(phase=phase, watchdog_label=watchdog_label, near_shown=near_shown)
    diag = {} if first_chunk_at is None else {"first_chunk_at": first_chunk_at}
    obj = _monitor(
        _mon=mon_state,
        last_chunk_time={"t": last_chunk},
        _liveness_withheld_at=withheld,
        _stream_stale_timeout=stale,
        clients=types.SimpleNamespace(diag=diag),
    )
    obj._heartbeat(waiting_secs)
    if not obj.agent.events:
        label = "heartbeat_withheld"
    elif any(event[0] == "notice" for event in obj.agent.events):
        label = "heartbeat_emit"
    else:
        label = "heartbeat_touch"
    remaining = (
        stale - waiting_secs
        if label == "heartbeat_emit" and stale is not None and stale != math.inf
        else None
    )
    return {
        "expected": label,
        "expected_phase": mon_state.wait_notice.phase,
        "expected_watchdog_label": mon_state.wait_notice.watchdog_label,
        "expected_near_shown": mon_state.wait_notice.near_shown,
        "expected_watchdog_remaining": None if remaining is None else _enc_float(remaining),
    }


def main() -> None:
    fixture: dict = {}

    # _claims_liveness (2): None claims; a chunk equal to the hold does not (strict >).
    claim_cases = [
        ("never_withheld", None, 10.0),
        ("chunk_at_withhold_is_not_liveness", 10.0, 10.0),
    ]
    fixture["claims_liveness"] = [
        {"name": name, "liveness_withheld_at": withheld, "last_chunk": last_chunk,
         "expected": claims_ref(withheld, last_chunk)}
        for name, withheld, last_chunk in claim_cases
    ]

    # inline stale check (4): strict >, infinite timeout, fractional timeout.
    stale_cases = [
        ("before_timeout", 40.0, 0.0, 60.0),
        ("exactly_at_timeout", 60.0, 0.0, 60.0),
        ("past_timeout", 60.5, 0.0, 60.0),
        ("infinite_timeout", 1_000_000.0, 0.0, math.inf),
    ]
    fixture["stale"] = [
        {
            "name": name, "now": now, "last_chunk": last_chunk,
            "stale_timeout": _enc_float(timeout) if timeout is not None else None,
            "expected": stale_ref(now, last_chunk, timeout)[0],
            "expected_elapsed": _enc_float(stale_ref(now, last_chunk, timeout)[1]),
        }
        for name, now, last_chunk, timeout in stale_cases
    ]

    # _show_prompt_progress (5): each early-return gate plus the True branch.
    progress_cases = [
        ("progress_shown", 101.0, 100.0, None, {"total": 8, "processed": 6}, 100.0),
        ("no_state", 101.0, 0.0, None, None, 100.0),
        ("first_token_arrived", 101.0, 100.0, 100.0, {"total": 8, "processed": 6}, 100.0),
        ("progress_too_old", 170.0, 0.0, None, {"total": 8, "processed": 6}, 100.0),
        ("poll_too_recent", 100.5, 100.0, None, {"total": 8, "processed": 6}, 100.0),
    ]
    fixture["show_prompt_progress"] = [
        {
            "name": name, "now": now, "last_load_poll": last_poll,
            "first_chunk_at": first, "progress": progress, "progress_at": at,
            "expected": progress_ref(now, last_poll, first, progress, at),
        }
        for name, now, last_poll, first, progress, at in progress_cases
    ]

    # _poll_local_load_notice (3): probe hit, quiet-gate miss, 3-miss escalation.
    poll_cases = [
        ("load_notice_shown", 5.0, 0.0, 0.0, False, 0, True),
        ("skip_recent_chunk", 1.0, 0.0, 0.0, False, 0, True),
        ("miss_escalates_to_clear", 5.0, 0.0, 0.0, True, 2, False),
    ]
    fixture["poll_local_load_notice"] = [
        {
            "name": name, "now": now, "last_chunk": last_chunk, "last_load_poll": last_poll,
            "load_notice_shown": shown, "load_notice_misses": misses,
            "load_notice_present": present,
            "expected": poll_load_ref(now, last_chunk, last_poll, shown, misses, present)[0],
            "expected_state": poll_load_ref(now, last_chunk, last_poll, shown, misses, present)[1],
        }
        for name, now, last_chunk, last_poll, shown, misses, present in poll_cases
    ]

    # _skip_sleep (2): min(old + slept, now) on both clocks; slept <= 0 is a no-op.
    sleep_cases = [
        ("sleep_extends_clocks", 10.0, 30.0, 20.0, 25.0),
        ("zero_sleep_is_noop", 10.0, 30.0, 0.0, 25.0),
    ]
    fixture["skip_sleep"] = [
        {
            "name": name, "last_chunk": last_chunk, "last_heartbeat": last_heartbeat,
            "slept": slept, "now": now,
            **dict(zip(
                ("expected", "expected_last_chunk", "expected_last_heartbeat"),
                skip_sleep_ref(last_chunk, last_heartbeat, slept, now),
            )),
        }
        for name, last_chunk, last_heartbeat, slept, now in sleep_cases
    ]

    # _note_attempt_kill (5): released attempt, first kill, re-kill clearing a hold,
    # third kill abandoning a worker, third kill holding an inline call's liveness.
    kill_cases = [
        ("released_attempt_ignored", 7, 7, 7, 2, True, 50.0, None),
        ("first_kill_below_threshold", 7, 0, 0, 0, False, 50.0, None),
        ("rekill_clears_withhold", 7, 0, 7, 1, False, 60.0, 50.0),
        ("third_kill_abandons_worker", 7, 0, 7, 2, True, 50.0, None),
        ("third_kill_withholds_inline", 7, 0, 7, 2, False, 50.0, None),
    ]
    fixture["note_attempt_kill"] = [
        {
            "name": name, "attempt": attempt, "released_attempt": released,
            "last_killed_attempt": last_killed, "same_attempt_kills": kills,
            "worker_present": worker, "last_chunk": last_chunk,
            "liveness_withheld_at": withheld,
            **dict(zip(
                ("expected", "expected_state"),
                kill_ref(attempt, released, last_killed, kills, worker, last_chunk, withheld),
            )),
        }
        for name, attempt, released, last_killed, kills, worker, last_chunk, withheld in kill_cases
    ]

    # _heartbeat (2): a short silence only touches; a 90s silence emits a fresh notice.
    heartbeat_cases = [
        ("short_silence_touches", 10, None, None, 0.0, 60.0, None, None, False),
        ("long_silence_emits_post_chunk", 90, 1.0, None, 0.0, 60.0, None, None, False),
    ]
    fixture["heartbeat"] = [
        {
            "name": name, "waiting_secs": waiting, "first_chunk_at": first,
            "liveness_withheld_at": withheld, "last_chunk": last_chunk,
            "stale_timeout": _enc_float(stale) if stale is not None else None,
            "notice": {"phase": phase, "watchdog_label": label, "near_shown": near},
            **heartbeat_ref(waiting, first, withheld, last_chunk, stale, phase, label, near),
        }
        for name, waiting, first, withheld, last_chunk, stale, phase, label, near in heartbeat_cases
    ]

    # prompt_progress_percent (2): the common case and Python's banker's rounding.
    percent_cases = [
        ("three_quarters", {"total": 8, "processed": 6}),
        ("twelve_point_five_rounds_down", {"total": 8, "processed": 1}),
    ]
    fixture["prompt_progress_percent"] = [
        {
            "name": name, "progress": payload,
            "expected": prompt_progress.prompt_progress_percent(payload),
        }
        for name, payload in percent_cases
    ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixture, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in fixture.values())} cases)")


if __name__ == "__main__":
    main()
