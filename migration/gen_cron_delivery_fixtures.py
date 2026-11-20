"""Record deterministic cron **delivery / occurrence state-machine** cases from pinned Python.

The Rust port (`rust/hermes_backend/src/cron_runtime.rs`, the additive F8-Cron slice) is a pure
decision state machine over injected facts: no scheduler, timers, wall-clock/env reads, DB or
sends. Every gate's expected value here is computed by a real pinned Python helper:

* ``cron.jobs.is_job_runnable`` / ``_has_pause_marker`` / ``is_terminal_job`` /
  ``_is_recoverable_error_job`` — the enabled / paused / terminal gates.
* ``cron.occurrences.scheduled_instant`` — the exact canonical-UTC occurrence identity used as
  the dedup key (naive/off-schedule values carry no identity).
* ``cron.occurrences.completed_occurrence`` — the completed-occurrence dedup gate, driven by an
  in-memory stand-in for ``cron.executions._transaction`` (no real DB, no user state).
* ``cron.jobs._classify_dispatch_lateness`` / ``_compute_grace_seconds`` — lateness classes.
* ``cron.unreachable_retry.RETRY_DELAYS_SECONDS`` — the bounded Cowork retry ladder length used
  by the delivery-result classification.

Two facts are *modelled*, not ported, and are marked as such: ``profile`` on an occurrence is the
job-owning store scope compared against the ticker-bound ``active_profile`` (Python carries scope
in the per-profile ``HERMES_HOME``, not in ``jobs.json``), and the in-flight set is the injected
per-process running-job registry. No real gateway delivery, re-run timer or ledger write runs.

Run with the pinned test python:
  <test python> migration/gen_cron_delivery_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from cron import executions as _executions  # noqa: E402
from cron.constants import is_recurring  # noqa: E402
from cron.delivery_outcome import _LEDGER_OUTCOME  # noqa: E402
from cron.jobs import (  # noqa: E402
    _classify_dispatch_lateness,
    _compute_grace_seconds,
    _has_pause_marker,
    _is_recoverable_error_job,
    is_job_runnable,
    is_terminal_job,
)
from cron.occurrences import completed_occurrence, scheduled_instant  # noqa: E402
from cron.unreachable_retry import RETRY_DELAYS_SECONDS  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "cron_delivery.json"

NOW = datetime.fromisoformat("2026-06-15T12:30:10+00:00")
_EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


def _epoch_ms(value: str) -> int:
    """Whole-second instants only: exact integer epoch ms, no float rounding."""
    parsed = datetime.fromisoformat(value)
    if parsed.tzinfo is None:  # Rust parse_iso treats a naive wall clock as UTC
        parsed = parsed.replace(tzinfo=UTC)
    delta = parsed.astimezone(UTC) - _EPOCH
    return (delta // timedelta(milliseconds=1))


def _job(
    job_id: str,
    *,
    kind: str = "interval",
    state: str = "scheduled",
    enabled: bool = True,
    paused_at: str | None = None,
    next_run_at: str | None = None,
    profile: str = "",
    catch_up: bool | None = None,
    prompt: str = "run",
) -> dict[str, Any]:
    """A literal job record (only the fields the pure gates read)."""
    schedule: dict[str, Any] = {"kind": kind}
    if kind in {"cron", "once"}:
        schedule["expr" if kind == "cron" else "run_at"] = (
            "0 9 * * *" if kind == "cron" else next_run_at
        )
    if kind == "interval":
        schedule["minutes"] = 30
    return {
        "id": job_id,
        "name": job_id,
        "prompt": prompt,
        "schedule": schedule,
        "enabled": enabled,
        "state": state,
        "paused_at": paused_at,
        "next_run_at": next_run_at,
        "profile": profile,
        "catch_up": catch_up,
    }


def _occurrence(
    job: dict[str, Any],
    *,
    at: str,
    lateness_seconds: float,
    grace_seconds: int,
    profile: str | None = None,
) -> dict[str, Any]:
    return {
        "job_id": job["id"],
        "profile": job["profile"] if profile is None else profile,
        "scheduled_instant": scheduled_instant(at),
        "due_ms": _epoch_ms(at),
        "lateness_ms": int(lateness_seconds * 1000),
        "grace_ms": grace_seconds * 1000,
        "lateness": _classify_dispatch_lateness(lateness_seconds, grace_seconds),
    }


@contextmanager
def _fake_transaction(rows: list[dict[str, Any]]):
    """In-memory stand-in for the executions ledger transaction used by ``completed_occurrence``."""

    class _Cursor:
        def __init__(self, selected: list[dict[str, Any]]) -> None:
            self._selected = selected

        def fetchall(self) -> list[dict[str, Any]]:
            return self._selected

    class _Conn:
        def execute(self, _sql: str, params: tuple[Any, ...]) -> _Cursor:
            job_id, instant = params
            selected = [
                {
                    "id": row["id"],
                    "finished_at": row.get("finished_at"),
                    "claimed_at": row.get("claimed_at"),
                }
                for row in rows
                if row.get("job_id") == job_id
                and row.get("scheduled_instant") == instant
                and row.get("status") == "completed"
            ]
            return _Cursor(selected)

    yield _Conn()


def _plan_decision(
    job: dict[str, Any], occurrence: dict[str, Any], facts: dict[str, Any]
) -> dict[str, Any]:
    """Apply the pinned Python gates in the same order as Rust ``plan_delivery``."""
    if not is_job_runnable(job):
        reason = "paused" if _has_pause_marker(job) else "disabled"
        return {"deliver": False, "reason": reason}
    if is_terminal_job(job) and not _is_recoverable_error_job(job):
        return {"deliver": False, "reason": "terminal"}
    if occurrence["profile"] and occurrence["profile"] != facts["active_profile"]:
        return {"deliver": False, "reason": "profile_scope_mismatch"}
    instant = occurrence["scheduled_instant"]
    if instant is None:
        return {"deliver": False, "reason": "missing_occurrence_id"}
    with patch.object(_executions, "_transaction", lambda: _fake_transaction(facts["completed"])):
        if completed_occurrence(job, instant):
            return {"deliver": False, "reason": "duplicate_occurrence"}
    if occurrence["job_id"] in facts["in_flight"]:
        return {"deliver": False, "reason": "in_flight"}
    return {
        "deliver": True,
        "plan": {
            "job_id": job["id"],
            "name": job["name"],
            "scheduled_instant": instant,
            "lateness": occurrence["lateness"],
            "manual": False,
            "prompt": job.get("prompt", ""),
        },
    }


def _plan_case(
    name: str,
    job: dict[str, Any],
    occurrence: dict[str, Any],
    facts: dict[str, Any],
) -> dict[str, Any]:
    return {
        "facts": facts,
        "job": job,
        "kind": "plan",
        "name": name,
        "occurrence": occurrence,
        "expected": _plan_decision(job, occurrence, facts),
    }


def _due_occurrences(
    jobs: list[dict[str, Any]], now: datetime, grace_seconds: int
) -> list[dict[str, Any]]:
    """Literal selection over injected facts, using pinned helpers for every gate/classification."""
    due: list[dict[str, Any]] = []
    for job in jobs:
        if not is_job_runnable(job) or (
            is_terminal_job(job) and not _is_recoverable_error_job(job)
        ):
            continue
        nxt = job.get("next_run_at")
        if not nxt:
            continue
        at = datetime.fromisoformat(nxt)
        if at.tzinfo is None:
            at = at.replace(tzinfo=UTC)
        if _epoch_ms(nxt) > _epoch_ms(now.isoformat()):
            continue
        lateness_seconds = (now - at).total_seconds()
        lateness = _classify_dispatch_lateness(lateness_seconds, grace_seconds)
        if lateness == "catch_up":
            # Every job in the occurrence scenarios pins catch_up explicitly: no config read.
            if job.get("catch_up") is False:
                continue
            assert isinstance(job.get("catch_up"), bool)
        due.append(_occurrence(job, at=nxt, lateness_seconds=lateness_seconds,
                               grace_seconds=grace_seconds))
    due.sort(key=lambda o: (o["profile"], o["job_id"], o["due_ms"]))
    return due


def _occurrence_case(
    name: str, jobs: list[dict[str, Any]], grace_seconds: int
) -> dict[str, Any]:
    return {
        "expected": _due_occurrences(jobs, NOW, grace_seconds),
        "grace_seconds": grace_seconds,
        "jobs": jobs,
        "kind": "occurrence",
        "name": name,
        "now": NOW.isoformat(),
    }


def _result_case(
    name: str, state: dict[str, Any], result: dict[str, Any]
) -> dict[str, Any]:
    """Apply one outcome using the pinned ladder length; mirrors Rust ``apply_delivery_result``."""
    nxt = dict(state)
    if result["delivered"]:
        nxt.update(delivered=True, failed=False, retry_class="none", retry_attempt=0)
    else:
        nxt["delivered"] = False
        nxt["failed"] = True
        rungs = len(RETRY_DELAYS_SECONDS)
        transient = result["transient_unreachable"]
        applies = result["retry_applicable"]
        attempt = result["retry_attempt"]
        if applies and attempt < rungs:
            nxt["retry_class"] = "transient_unreachable" if transient else "none"
            nxt["retry_attempt"] = attempt + 1 if transient else attempt
        elif transient and applies:
            nxt["retry_class"] = "exhausted"
            nxt["retry_attempt"] = attempt
        else:
            nxt["retry_class"] = "none"
            nxt["retry_attempt"] = attempt
    return {
        "kind": "result",
        "name": name,
        "result": result,
        "state": state,
        "expected": nxt,
    }


def build_cases() -> list[dict[str, Any]]:
    at = "2026-06-15T12:30:00+00:00"
    grace = _compute_grace_seconds({"kind": "interval", "minutes": 30}, None)

    # --- plan cases (6) --------------------------------------------------------------------
    base = _job("p1", next_run_at=at)
    occ = _occurrence(base, at=at, lateness_seconds=10, grace_seconds=grace)
    no_facts = {
        "active_profile": "default",
        "completed": [],
        "in_flight": [],
    }

    cases: list[dict[str, Any]] = []
    cases.append(_plan_case("deliver_on_time", base, occ, no_facts))

    disabled = _job("p2", next_run_at=at, enabled=False)
    cases.append(_plan_case(
        "disabled",
        disabled,
        _occurrence(disabled, at=at, lateness_seconds=10, grace_seconds=grace),
        no_facts,
    ))

    terminal = _job("p3", next_run_at=at, state="completed")
    cases.append(_plan_case(
        "terminal",
        terminal,
        _occurrence(terminal, at=at, lateness_seconds=10, grace_seconds=grace),
        no_facts,
    ))

    duplicate = _job("p4", next_run_at=at)
    duplicate_occ = _occurrence(duplicate, at=at, lateness_seconds=10, grace_seconds=grace)
    cases.append(_plan_case("duplicate_occurrence", duplicate, duplicate_occ, {
        "active_profile": "default",
        "completed": [{
            "claimed_at": "2026-06-15T12:30:00+00:00",
            "finished_at": "2026-06-15T12:30:40+00:00",
            "id": "exec-1",
            "job_id": "p4",
            "scheduled_instant": duplicate_occ["scheduled_instant"],
            "status": "completed",
        }],
        "in_flight": [],
    }))

    scoped = _job("p5", next_run_at=at)
    cases.append(_plan_case(
        "profile_scope_mismatch",
        scoped,
        _occurrence(scoped, at=at, lateness_seconds=10, grace_seconds=grace,
                    profile="coder"),
        no_facts,
    ))

    flying = _job("p6", next_run_at=at)
    cases.append(_plan_case(
        "in_flight",
        flying,
        _occurrence(flying, at=at, lateness_seconds=10, grace_seconds=grace),
        {"active_profile": "default", "completed": [], "in_flight": ["p6"]},
    ))

    # --- occurrence cases (2) --------------------------------------------------------------
    cases.append(_occurrence_case("due_selection_mix", [
        _job("o1", next_run_at=at, catch_up=True),                              # on time
        _job("o2", next_run_at="2026-06-15T12:45:00+00:00", catch_up=True),     # future
        _job("o3", next_run_at="2026-06-15T12:00:00+00:00", catch_up=False),    # miss, no catch-up
        _job("o4", next_run_at=at, paused_at="2026-06-15T12:00:00+00:00"),      # paused
        _job("o5", next_run_at="2026-06-15T12:29:40", profile="coder",          # naive: no id
             catch_up=True),
    ], grace))

    # `is_recurring` is the pinned helper behind recoverable-error classification.
    error_job = _job("o6", kind="cron", state="error", next_run_at=at, catch_up=True)
    assert is_recurring(error_job)
    terminal_error = _job("o7", kind="once", state="error", next_run_at=at)
    assert not is_recurring(terminal_error)
    cases.append(_occurrence_case(
        "recoverable_error_scoped_out", [error_job, terminal_error], grace
    ))

    # --- result cases (4) ------------------------------------------------------------------
    # `_LEDGER_OUTCOME` is the pinned terminal-status map the classification mirrors.
    assert _LEDGER_OUTCOME["delivered"] == "delivered"
    assert _LEDGER_OUTCOME["unknown"] == "failed"
    initial = {
        "delivered": False,
        "failed": False,
        "job_id": "r1",
        "retry_attempt": 0,
        "retry_class": "none",
        "scheduled_instant": at,
    }
    cases.append(_result_case("delivered", initial, {
        "delivered": True, "retry_applicable": True, "retry_attempt": 0,
        "retry_rungs": len(RETRY_DELAYS_SECONDS), "transient_unreachable": False,
    }))
    cases.append(_result_case("transient_retry", initial, {
        "delivered": False, "retry_applicable": True, "retry_attempt": 0,
        "retry_rungs": len(RETRY_DELAYS_SECONDS), "transient_unreachable": True,
    }))
    cases.append(_result_case("retry_exhausted", initial, {
        "delivered": False, "retry_applicable": True,
        "retry_attempt": len(RETRY_DELAYS_SECONDS),
        "retry_rungs": len(RETRY_DELAYS_SECONDS), "transient_unreachable": True,
    }))
    cases.append(_result_case("plain_failure", initial, {
        "delivered": False, "retry_applicable": True, "retry_attempt": 0,
        "retry_rungs": len(RETRY_DELAYS_SECONDS), "transient_unreachable": False,
    }))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 12, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
