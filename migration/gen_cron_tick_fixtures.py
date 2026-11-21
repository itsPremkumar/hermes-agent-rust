"""Record deterministic cron **tick engine** cases from pinned Python cron pure helpers.

The Rust port (`rust/hermes_backend/src/cron_runtime.rs`, the additive tick slice) composes the
delivery state machine into one pure tick: given an injected context (now, job snapshot, last-run
ledger, bound profile scope and the other "now" facts) it selects due occurrences, runs each
through the fail-closed delivery gates and detects last-run rows whose owning job is gone. The
ledger transition is a pure immutable map: planned occurrences become last-run rows so the next
tick dedups them.

Every expected value here is computed by real pinned Python helpers (no hand-authored oracle):

* ``cron.jobs.is_job_runnable`` / ``is_terminal_job`` / ``_is_recoverable_error_job`` — the scan
  gates that decide which jobs are eligible at all.
* ``cron.occurrences.scheduled_instant`` — the exact canonical-UTC occurrence identity (naive
  values carry no identity) used both as the dedup key and as the last-run row's slot.
* ``cron.occurrences.completed_occurrence`` — the completed-occurrence dedup gate, driven by an
  in-memory stand-in for ``cron.executions._transaction`` (no real DB, no user state).
* ``cron.jobs._classify_dispatch_lateness`` / ``_compute_grace_seconds`` — the lateness class.

Two facts are *modelled*, not ported, and are marked as such: a job's ``profile`` field stands in
for the per-profile ``HERMES_HOME`` store scope (Python carries scope in the home path, not in
``jobs.json``), and the in-flight set stands in for the process-local running-job registry. Orphan
detection is a pure set difference — last-run rows whose ``job_id`` is absent from the injected job
snapshot. No real timer, scheduler tick lock, delivery, agent run or ledger write runs.

Run with the pinned test python:
  <test python> migration/gen_cron_tick_fixtures.py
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
from cron.jobs import (  # noqa: E402
    _classify_dispatch_lateness,
    _compute_grace_seconds,
    _has_pause_marker,
    _is_recoverable_error_job,
    is_job_runnable,
    is_terminal_job,
)
from cron.occurrences import completed_occurrence, scheduled_instant  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "cron_tick.json"

NOW = datetime.fromisoformat("2026-06-15T12:30:10+00:00")
_EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


def _epoch_ms(value: str) -> int:
    """Whole-second instants only: exact integer epoch ms, no float rounding."""
    parsed = datetime.fromisoformat(value)
    if parsed.tzinfo is None:  # Rust parse_iso treats a naive wall clock as UTC
        parsed = parsed.replace(tzinfo=UTC)
    delta = parsed.astimezone(UTC) - _EPOCH
    return delta // timedelta(milliseconds=1)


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
    """A literal job record (only the fields the pure tick gates read)."""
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


def _ledger_row(
    job_id: str,
    instant: str,
    *,
    finished_at: str | None = None,
    claimed_at: str | None = None,
) -> dict[str, Any]:
    """A completed execution row the injected ledger gate may consult."""
    return {
        "claimed_at": claimed_at if claimed_at is not None else instant,
        "finished_at": finished_at,
        "id": f"exec-{job_id}-{instant}",
        "job_id": job_id,
        "scheduled_instant": instant,
        "status": "completed",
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
            # Every job that can be a misfire pins catch_up explicitly: no config read.
            if job.get("catch_up") is False:
                continue
            assert isinstance(job.get("catch_up"), bool)
        due.append(
            _occurrence(
                job, at=nxt, lateness_seconds=lateness_seconds, grace_seconds=grace_seconds
            )
        )
    due.sort(key=lambda o: (o["profile"], o["job_id"], o["due_ms"]))
    return due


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


def _orphans(jobs: list[dict[str, Any]], last_run: list[dict[str, Any]]) -> list[str]:
    """Pure orphan detection: sorted, unique ledger job ids with no job in the snapshot."""
    live = {job["id"] for job in jobs}
    return sorted({row["job_id"] for row in last_run if row["job_id"] not in live})


def _evaluate(
    jobs: list[dict[str, Any]],
    last_run: list[dict[str, Any]],
    now: datetime,
    grace_seconds: int,
    profile: str,
    in_flight: list[str],
) -> dict[str, Any]:
    """Mirror Rust ``evaluate_tick`` using only the pinned Python helpers."""
    facts = {"active_profile": profile, "completed": last_run, "in_flight": in_flight}
    by_id = {job["id"]: job for job in jobs}
    plans: list[dict[str, Any]] = []
    skipped: list[dict[str, Any]] = []
    for occurrence in _due_occurrences(jobs, now, grace_seconds):
        decision = _plan_decision(by_id[occurrence["job_id"]], occurrence, facts)
        if decision["deliver"]:
            plans.append(decision["plan"])
        else:
            skipped.append({"job_id": occurrence["job_id"], "reason": decision["reason"]})
    return {"plans": plans, "skipped": skipped, "orphans": _orphans(jobs, last_run)}


def _apply(
    last_run: list[dict[str, Any]], plans: list[dict[str, Any]], now_iso: str
) -> list[dict[str, Any]]:
    """Mirror Rust ``apply_tick``: immutable ledger transition, then deterministic sort."""
    next_run = [dict(row) for row in last_run]
    for plan in plans:
        instant = plan["scheduled_instant"]
        if instant is None:
            continue
        if any(
            row["job_id"] == plan["job_id"] and row.get("scheduled_instant") == instant
            for row in next_run
        ):
            continue
        next_run.append(
            _ledger_row(plan["job_id"], instant, finished_at=now_iso, claimed_at=now_iso)
        )
    next_run.sort(
        key=lambda row: (
            row["job_id"],
            row.get("scheduled_instant") or "",
            row.get("claimed_at") or "",
        )
    )
    return next_run


def _tick_case(
    name: str,
    jobs: list[dict[str, Any]],
    *,
    grace_seconds: int,
    profile: str = "default",
    last_run: list[dict[str, Any]] | None = None,
    in_flight: list[str] | None = None,
    with_after: bool = False,
) -> dict[str, Any]:
    last_run = last_run or []
    in_flight = in_flight or []
    now_iso = NOW.isoformat()
    expected = _evaluate(jobs, last_run, NOW, grace_seconds, profile, in_flight)
    next_last_run = _apply(last_run, expected["plans"], now_iso)
    case: dict[str, Any] = {
        "expected": expected,
        "grace_seconds": grace_seconds,
        "in_flight": in_flight,
        "jobs": jobs,
        "kind": "tick",
        "last_run": last_run,
        "name": name,
        "now": now_iso,
        "profile": profile,
        "next_last_run": next_last_run,
    }
    if with_after:
        # The immutable transition really dedups: re-evaluating consumes no plan and every
        # formerly planned occurrence now fails the duplicate gate.
        case["expected_after_apply"] = _evaluate(
            jobs, next_last_run, NOW, grace_seconds, profile, in_flight
        )
    return case


def build_cases() -> list[dict[str, Any]]:
    at = "2026-06-15T12:30:00+00:00"
    grace = _compute_grace_seconds({"kind": "interval", "minutes": 30}, None)
    assert grace == 900, grace

    cases: list[dict[str, Any]] = []

    # 1. one on-time interval job -> a single plan, empty ledger afterwards.
    cases.append(_tick_case("single_on_time", [_job("t1", next_run_at=at, catch_up=True)],
                            grace_seconds=grace))

    # 2. a future slot is not due.
    cases.append(_tick_case(
        "future_not_due", [_job("t2", next_run_at="2026-06-15T12:45:00+00:00", catch_up=True)],
        grace_seconds=grace,
    ))

    # 3. late but inside the grace window -> a "late" plan (610s < 900s, > 300s slack).
    cases.append(_tick_case(
        "late_in_grace", [_job("t3", next_run_at="2026-06-15T12:20:00+00:00", catch_up=True)],
        grace_seconds=grace,
    ))

    # 4. beyond grace with catch_up off -> filtered out before planning.
    cases.append(_tick_case(
        "catch_up_filtered",
        [_job("t4", next_run_at="2026-06-15T11:00:00+00:00", catch_up=False)],
        grace_seconds=grace,
    ))

    # 5. beyond grace with catch_up on -> a "catch_up" plan.
    cases.append(_tick_case(
        "catch_up_allowed",
        [_job("t5", next_run_at="2026-06-15T11:00:00+00:00", catch_up=True)],
        grace_seconds=grace,
    ))

    # 6. mixed set: runnable across two profiles, a future slot, a paused and a disabled job —
    #    the surviving plans must be sorted by (profile, job_id, due_ms).
    cases.append(_tick_case("mixed_deterministic_order", [
        _job("z-default", next_run_at=at, catch_up=True),                         # profile ""
        _job("a-coder", next_run_at="2026-06-15T12:29:50+00:00", profile="coder",  # profile coder
             catch_up=True),
        _job("b-future", next_run_at="2026-06-15T12:45:00+00:00", catch_up=True),
        _job("c-paused", next_run_at=at, paused_at="2026-06-15T12:00:00+00:00",
             catch_up=True),
        _job("d-disabled", next_run_at=at, enabled=False, catch_up=True),
    ], grace_seconds=grace, profile="all"))

    # 7. a due job whose occurrence belongs to another profile fails the scope gate.
    cases.append(_tick_case(
        "profile_scope_mismatch_skip",
        [_job("t7", next_run_at=at, profile="coder", catch_up=True)],
        grace_seconds=grace,
    ))

    # 8. a completed last-run row for the exact occurrence suppresses the plan.
    cases.append(_tick_case(
        "duplicate_occurrence_skip",
        [_job("t8", next_run_at=at, catch_up=True)],
        grace_seconds=grace,
        last_run=[_ledger_row("t8", at, finished_at="2026-06-15T12:30:40+00:00")],
    ))

    # 9. a live in-process run suppresses the plan.
    cases.append(_tick_case(
        "in_flight_skip",
        [_job("t9", next_run_at=at, catch_up=True)],
        grace_seconds=grace,
        in_flight=["t9"],
    ))

    # 10. last-run rows for jobs that no longer exist are reported as orphans; the live job still
    #     plans and its ledger row lands beside the orphans after the transition.
    cases.append(_tick_case("orphan_ledger_rows", [_job("t10", next_run_at=at, catch_up=True)],
                            grace_seconds=grace, last_run=[
                                _ledger_row("gone-2", "2026-06-15T11:00:00+00:00"),
                                _ledger_row("gone-1", "2026-06-15T10:00:00+00:00"),
                            ]))

    # 11. a naive next_run_at has no exact occurrence identity -> missing_occurrence_id skip.
    cases.append(_tick_case(
        "naive_missing_occurrence_id",
        [_job("t11", next_run_at="2026-06-15T12:29:40", catch_up=True)],
        grace_seconds=grace,
    ))

    # 12. the immutable ledger transition is idempotent: after apply, the same tick plans nothing
    #     and the formerly planned occurrence is a duplicate skip.
    cases.append(_tick_case(
        "apply_tick_dedupes",
        [_job("t12", next_run_at=at, catch_up=True)],
        grace_seconds=grace,
        with_after=True,
    ))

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
