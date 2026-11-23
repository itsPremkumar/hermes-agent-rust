"""Record deterministic adaptive-startup progress decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_progress.rs`) is a pure decision layer over
injected facts. Every expected value here is produced by a REAL pinned Python helper:

* ``hermes_cli/gateway_runtime_progress.py::StartRunway.__init__`` — the finite/positive timeout
  gate and the ``deadline`` / ``cap`` setup.
* ``hermes_cli/gateway_runtime_progress.py::StartRunway.extend`` — the sampling gate and the
  per-window CPU-progress classification that moves a pending start's deadline forward.

The module's side-effecting collaborators — ``time.monotonic``, ``_starting_owner_pid``
(runtime lock + PID record + process table) and ``_cpu_seconds`` (psutil) — are injected via
``patch.object``. No real process, clock, environment, filesystem, network or socket is touched.
The generator only reads the resulting deadline/window/sample state off the real ``StartRunway``
and classifies the branch from those observations.

Run with the pinned test python:
  <test python> migration/gen_gateway_progress_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli import gateway_runtime_progress as progress  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "gateway_progress.json"
NOW = 1000.0


# --------------------------------------------------------------------------- init --------------
def _init_case(name: str, *, timeout: Any, default: float = 60.0, now: float = NOW) -> dict[str, Any]:
    """Drive the REAL `StartRunway.__init__` with the clock injected."""
    adaptive = timeout is None
    if timeout == "inf":
        value, special = float("inf"), "inf"
    elif timeout == "nan":
        value, special = float("nan"), "nan"
    else:
        value, special = timeout, None

    with patch.object(progress.time, "monotonic", return_value=now):
        try:
            runway = progress.StartRunway(value, default)
            code, deadline, cap = "ready", runway.deadline, runway._cap
        except ValueError:
            code, deadline, cap = "invalid_timeout", None, None

    resolved = default if adaptive else (0.0 if special else value)
    return {
        "kind": "init",
        "name": name,
        "facts": {
            "check": "init",
            "adaptive": adaptive,
            "timeout": resolved,
            "timeout_special": special,
            "now": now,
            "sampled": 0.0,
            "deadline": deadline if deadline is not None else 0.0,
            "cap": cap if cap is not None else 0.0,
            "has_homes": False,
            "has_child": False,
            "owner_pid": None,
            "cpu_seconds": None,
            "window": None,
        },
        "expected": {"code": code, "deadline": deadline, "cap": cap, "should_report": None},
    }


# --------------------------------------------------------------------------- extend ------------
def _extend_case(
    name: str,
    *,
    adaptive: bool = True,
    timeout: float = 60.0,
    default: float = 60.0,
    now: float,
    sampled: float,
    deadline: float,
    cap: float,
    window: tuple[int, float, float] | None,
    owner_pid: int | None,
    cpu: float | None,
    homes: tuple[str, ...] = ("home",),
    child: bool = False,
) -> dict[str, Any]:
    """Drive the REAL `StartRunway.extend` with clock/owner/CPU injected, then classify the
    branch from the state transitions the real method performed."""
    # Construct at a neutral clock, then pin the pre-call decision state directly so each case
    # is independent and deterministic.
    with patch.object(progress.time, "monotonic", return_value=0.0):
        runway = progress.StartRunway(None if adaptive else timeout, default)
    runway.deadline = deadline
    runway._cap = cap
    runway._sampled = sampled
    runway._window = window

    child_obj = object() if child else None
    with (
        patch.object(progress.time, "monotonic", return_value=now),
        patch.object(progress, "_starting_owner_pid", lambda _homes, _child: owner_pid),
        patch.object(progress, "_cpu_seconds", lambda _pid: cpu),
    ):
        after = runway.extend(tuple(homes), child_obj)
        sampled_after = runway._sampled
        window_after = runway._window

    # The gate passes exactly when extend consumed a sample (it stamps `_sampled = now`).
    reports = sampled_after == now
    # Cross-check the gate against the injected facts, so the fixture is pinned to real control
    # flow rather than to a hand-written guess.
    throttled = now - sampled < progress._SAMPLE_EVERY_S and now < deadline
    assert reports == (adaptive and bool(homes or child) and not throttled), name

    if not adaptive:
        code = "hard_deadline"
    elif not homes and not child:
        code = "nothing_to_wait_on"
    elif not reports:
        code = "throttled"
    elif owner_pid is None or cpu is None or window is None or window[0] != owner_pid:
        code = "fresh_window"
    elif now - window[1] < progress.PROGRESS_WINDOW_S:
        code = "waiting"
    elif cpu - window[2] >= progress._MIN_CPU_PER_WINDOW_S:
        code = "progressing"
    else:
        code = "stalled"

    # The real deadline outcome must agree with the classification.
    if code == "progressing":
        expected_deadline = min(cap, max(deadline, now + progress._LEAD_S))
    else:
        expected_deadline = deadline
    assert after == expected_deadline, (name, after, expected_deadline)
    if code == "progressing":
        assert window_after == (owner_pid, now, cpu), (name, window_after)
    elif code == "stalled":
        assert window_after == (owner_pid, now, cpu), (name, window_after)

    resolved = default if adaptive else timeout
    return {
        "kind": "extend",
        "name": name,
        "facts": {
            "check": "extend",
            "adaptive": adaptive,
            "timeout": resolved,
            "timeout_special": None,
            "now": now,
            "sampled": sampled,
            "deadline": deadline,
            "cap": cap,
            "has_homes": bool(homes),
            "has_child": bool(child),
            "owner_pid": owner_pid,
            "cpu_seconds": cpu,
            "window": list(window) if window is not None else None,
        },
        "expected": {"code": code, "deadline": after, "cap": None, "should_report": reports},
    }


# --------------------------------------------------------------------------- cases --------------
def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # init (6): timeout gate + ready deadline/cap setup.
    cases.append(_init_case("in_default_adaptive", timeout=None))
    cases.append(_init_case("in_explicit_hard", timeout=10.0))
    cases.append(_init_case("in_zero_timeout", timeout=0.0))
    cases.append(_init_case("in_negative_timeout", timeout=-1.0))
    cases.append(_init_case("in_inf_timeout", timeout="inf"))
    cases.append(_init_case("in_nan_timeout", timeout="nan"))

    # extend (16): every branch of the sampling gate and progress classification.
    cases.append(_extend_case(
        "ex_hard_deadline", adaptive=False, now=1005.0, sampled=1004.5,
        deadline=1060.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=2.0,
    ))
    cases.append(_extend_case(
        "ex_nothing_to_wait", homes=(), now=1005.0, sampled=0.0,
        deadline=1060.0, cap=1300.0, window=None, owner_pid=4242, cpu=1.0,
    ))
    cases.append(_extend_case(
        "ex_throttled_recent", now=1000.5, sampled=1000.0,
        deadline=1060.0, cap=1300.0, window=None, owner_pid=4242, cpu=1.0,
    ))
    cases.append(_extend_case(
        "ex_due_at_deadline", now=1060.0, sampled=1059.5,
        deadline=1060.0, cap=1300.0, window=(4242, 1055.0, 1.0), owner_pid=4242, cpu=1.0,
    ))
    cases.append(_extend_case(
        "ex_no_owner", now=1005.0, sampled=0.0,
        deadline=1060.0, cap=1300.0, window=None, owner_pid=None, cpu=None,
    ))
    cases.append(_extend_case(
        "ex_owner_cpu_unreadable", now=1005.0, sampled=0.0,
        deadline=1060.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=None,
    ))
    cases.append(_extend_case(
        "ex_no_window", now=1005.0, sampled=0.0,
        deadline=1060.0, cap=1300.0, window=None, owner_pid=4242, cpu=1.0,
    ))
    cases.append(_extend_case(
        "ex_owner_changed", now=1005.0, sampled=0.0,
        deadline=1060.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=9999, cpu=1.0,
    ))
    cases.append(_extend_case(
        "ex_window_not_elapsed", now=1005.0, sampled=1000.0,
        deadline=1060.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=1.5,
    ))
    cases.append(_extend_case(
        "ex_progressing_extends", now=1020.0, sampled=1019.0,
        deadline=1030.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=2.0,
    ))
    cases.append(_extend_case(
        "ex_progressing_capped", now=1295.0, sampled=1294.0,
        deadline=1290.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=2.0,
    ))
    cases.append(_extend_case(
        "ex_progressing_no_lower", now=1010.0, sampled=1009.0,
        deadline=1200.0, cap=1300.0, window=(4242, 990.0, 1.0), owner_pid=4242, cpu=2.0,
    ))
    cases.append(_extend_case(
        "ex_stalled_small_delta", now=1020.0, sampled=1019.0,
        deadline=1030.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=1.05,
    ))
    cases.append(_extend_case(
        "ex_progressing_exact_boundary", now=1015.0, sampled=1014.0,
        deadline=1020.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=1.1,
    ))
    cases.append(_extend_case(
        "ex_stalled_just_below", now=1020.0, sampled=1019.0,
        deadline=1030.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=1.099,
    ))
    cases.append(_extend_case(
        "ex_child_only_wait_target", homes=(), child=True, now=1020.0, sampled=1019.0,
        deadline=1030.0, cap=1300.0, window=(4242, 1000.0, 1.0), owner_pid=4242, cpu=2.0,
    ))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 22, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
