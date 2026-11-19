"""Record deterministic cron **model** results from the pinned Python source.

Pure calculations only: `croniter`'s next-run lattice (as consumed by
`cron.jobs.compute_next_run`), the catch-up window from `cron.jobs._compute_grace_seconds`,
the lateness verdict from `cron.jobs._classify_dispatch_lateness`, the due-scan gates from
`cron.jobs` / `cron.missed_runs`, and the schedule-knob validation from `cron.jobs_time` /
`cron.jobs_invariants`. No scheduler tick, timer, DB, config write or user state is touched;
every instant is injected as a fixed epoch millisecond value.

The Rust replay is `rust/hermes_core/tests/cron_model_parity.rs`.

Run with the pinned test python:
  <test python> migration/gen_cron_model_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from datetime import UTC, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from croniter import croniter  # noqa: E402
from zoneinfo import ZoneInfo  # noqa: E402

from cron.jobs import (  # noqa: E402
    _classify_dispatch_lateness,
    _compute_grace_seconds,
    _elapsed_seconds,
    _ensure_aware,
    _instant_after,
    is_job_runnable,
    is_terminal_job,
    parse_schedule,
)
from cron.jobs_invariants import validate_schedule_knobs  # noqa: E402
from cron.jobs_time import normalize_grace_minutes, normalize_timezone  # noqa: E402
from cron.missed_runs import job_catches_up  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "cron_model.json"

_OFFSET_RE = re.compile(r"^[+-]\d{2}(?::\d{2})?$")


def py_zone(name: str) -> Any:
    """The Python counterpart of Rust's resolved timezone: IANA name or explicit offset."""
    if _OFFSET_RE.match(name):
        sign = 1 if name[0] == "+" else -1
        parts = name[1:].split(":")
        hours = int(parts[0])
        minutes = int(parts[1]) if len(parts) == 2 else 0
        return timezone(sign * timedelta(hours=hours, minutes=minutes))
    return ZoneInfo(name)


def ms(dt: datetime) -> int:
    return int(round(dt.timestamp() * 1000))


def wall_ms(wall_iso: str, zone_name: str) -> int:
    """An injected base instant from a wall-clock string in ``zone_name``."""
    return ms(datetime.fromisoformat(wall_iso).replace(tzinfo=py_zone(zone_name)))


def py_next_run(expr: str, after_ms: int, zone_name: str) -> int:
    """The exact cron branch of `cron.jobs.compute_next_run` with an injected base.

    Renders the base as the zone's naive wall clock for croniter, then resolves the candidate
    wall clock back to an instant trying both DST folds and taking the earliest one strictly
    after the base. This is the production algorithm verbatim; only `_hermes_now()` is replaced
    by the injected ``after_ms``.
    """
    zone = py_zone(zone_name)
    base = datetime.fromtimestamp(after_ms / 1000, tz=UTC).astimezone(zone)
    base_wall = base.replace(tzinfo=None)
    base_ts = base.timestamp()
    it = croniter(expr, base_wall)
    next_wall = it.get_next(datetime)
    for _ in range(2):
        for fold in (0, 1):
            candidate = next_wall.replace(tzinfo=zone, fold=fold)
            if candidate.timestamp() > base_ts:
                return ms(candidate)
        next_wall = it.get_next(datetime)
    return ms(next_wall.replace(tzinfo=zone))


def py_classify_lateness(lateness_ms: int, grace_ms: int) -> str:
    return _classify_dispatch_lateness(lateness_ms / 1000, grace_ms // 1000)


def py_misfire(grace_minutes: int) -> list[dict[str, Any]]:
    grace_ms = int(_compute_grace_seconds(
        {"kind": "interval", "minutes": grace_minutes}, grace_minutes) * 1000)
    delays = [0, 120_000, 300_000, 360_000, 600_000]
    return [
        {
            "lateness_ms": delay,
            "class": py_classify_lateness(delay, grace_ms),
            "misfired": py_classify_lateness(delay, grace_ms) == "catch_up",
        }
        for delay in delays
    ]


def py_due_jobs(
    now_ms: int, grace_ms: int, jobs: list[dict[str, Any]] | None = None
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    now = datetime.fromtimestamp(now_ms / 1000, tz=UTC)
    specs = [
        ("on_time", "scheduled", True, -60_000, True, None, "cron"),
        ("late", "scheduled", True, -360_000, True, None, "cron"),
        ("misfire_catchup", "scheduled", True, -900_000, True, None, "cron"),
        ("misfire_skip", "scheduled", True, -900_000, False, None, "cron"),
        ("future", "scheduled", True, 60_000, True, None, "cron"),
        ("disabled", "scheduled", False, -60_000, True, None, "cron"),
        ("terminal", "completed", True, -60_000, True, None, "once"),
        ("paused", "paused", True, -60_000, True, None, "cron"),
        ("missing_next", "scheduled", True, None, True, None, "cron"),
    ]
    if jobs is None:
        jobs = []
        for job_id, state, enabled, offset_ms, catch_up, grace_minutes, kind in specs:
            next_ms = None if offset_ms is None else now_ms + offset_ms
            jobs.append(
                {
                    "id": job_id,
                    "profile": "default",
                    "schedule": "0 9 * * *",
                    "schedule_kind": kind,
                    "enabled": enabled,
                    "state": state,
                    "paused_at": None,
                    "catch_up": catch_up,
                    "grace_minutes": grace_minutes,
                    "next_run_ms": next_ms,
                }
            )

    due: list[dict[str, Any]] = []
    for job in jobs:
        if not is_job_runnable(job) or is_terminal_job(job):
            continue
        if not job["next_run_ms"]:
            continue
        next_dt = _ensure_aware(datetime.fromtimestamp(job["next_run_ms"] / 1000, tz=UTC))
        if _instant_after(next_dt, now):
            continue
        lateness = max(0.0, _elapsed_seconds(now, next_dt))
        kind = py_classify_lateness(int(lateness * 1000), grace_ms)
        if kind == "catch_up" and not job_catches_up(job):
            continue
        due.append(
            {
                "id": job["id"],
                "profile": job["profile"],
                "scheduled_ms": job["next_run_ms"],
                "lateness_ms": int(lateness * 1000),
                "lateness": kind,
            }
        )
    due.sort(key=lambda item: (item["profile"], item["id"], item["scheduled_ms"]))
    return jobs, due


def py_grace_policy() -> list[dict[str, Any]]:
    samples: list[tuple[dict[str, Any], int | None]] = [
        ({"kind": "interval", "minutes": 5}, None),
        ({"kind": "interval", "minutes": 60}, None),
        ({"kind": "interval", "minutes": 1440}, None),
        ({"kind": "unknown"}, None),
        ({"kind": "interval", "minutes": 60}, 0),
        ({"kind": "interval", "minutes": 60}, 30),
    ]
    return [
        {
            "schedule": schedule,
            "grace_minutes": minutes,
            "grace_ms": int(_compute_grace_seconds(schedule, minutes) * 1000),
        }
        for schedule, minutes in samples
    ]


def py_validation(job: dict[str, Any]) -> bool:
    """Model validation composed from the pure Python create-door checks."""
    if not str(job.get("id") or "").strip():
        return False
    schedule = str(job.get("schedule") or "").strip()
    if not schedule:
        return False
    try:
        if len(schedule.split()) == 5:
            parse_schedule(schedule)
        validate_schedule_knobs(
            {"kind": job["schedule_kind"]}, job.get("timezone"), job.get("grace_minutes")
        )
        normalize_timezone(job.get("timezone"))
        normalize_grace_minutes(job.get("grace_minutes"))
    except (ValueError, TypeError):
        return False
    return True


def py_validation_cases() -> list[dict[str, Any]]:
    base = {
        "id": "job1",
        "schedule": "0 9 * * *",
        "schedule_kind": "cron",
        "timezone": "UTC",
        "grace_minutes": None,
    }
    variants: list[dict[str, Any]] = [
        {},
        {"id": ""},
        {"schedule": ""},
        {"schedule": "0 99 * * *"},
        {"timezone": "Mars/Olympus_Mons"},
        {"grace_minutes": 1500},
        {"grace_minutes": 0},
        {"schedule_kind": "interval", "grace_minutes": 5},
    ]
    cases = []
    for variant in variants:
        job = {**base, **variant}
        cases.append({**job, "valid": py_validation(job)})
    return cases


def py_timezone_probes() -> list[dict[str, Any]]:
    instants = [
        ("2026-01-15T12:00:00", "UTC"),
        ("2026-07-01T12:00:00", "+05:30"),
        ("2026-07-01T12:00:00", "Asia/Kolkata"),
        ("2026-01-15T12:00:00", "America/New_York"),
        ("2026-07-01T12:00:00", "America/New_York"),
        ("2026-01-15T12:00:00", "Europe/Berlin"),
        ("2026-07-01T12:00:00", "Europe/Berlin"),
        ("2026-07-01T12:00:00", "America/Los_Angeles"),
    ]
    probes = []
    for wall_iso, zone_name in instants:
        epoch_ms = wall_ms(wall_iso, "UTC")
        aware = datetime.fromtimestamp(epoch_ms / 1000, tz=UTC).astimezone(py_zone(zone_name))
        probes.append(
            {
                "epoch_ms": epoch_ms,
                "timezone": zone_name,
                "offset_seconds": int(aware.utcoffset().total_seconds()),
            }
        )
    return probes


def _compact(payload: Any) -> str:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def main() -> None:
    cases: list[dict[str, Any]] = []

    next_run_inputs = [
        ("daily_utc", "0 9 * * *", "2026-03-01T08:00:00", "UTC"),
        ("quarter_hour_step", "*/15 * * * *", "2026-03-01T08:07:00", "UTC"),
        ("strictly_after", "0 9 * * *", "2026-03-01T09:00:00", "UTC"),
        ("weekday_range_offset", "0 4 * * 1-5", "2026-03-01T12:00:00", "+05:30"),
        ("weekday_list", "0 9 * * 0,6", "2026-03-01T10:00:00", "UTC"),
        ("step_range", "1-50/15 * * * *", "2026-03-01T00:01:00", "UTC"),
        ("dst_spring_forward", "30 2 * * *", "2026-03-08T01:30:00", "America/New_York"),
        ("dst_fall_back", "30 1 * * *", "2026-11-01T01:15:00", "America/New_York"),
    ]
    for name, expr, after_wall, zone_name in next_run_inputs:
        after_ms = wall_ms(after_wall, zone_name)
        cases.append(
            {
                "name": name,
                "kind": "next_run",
                "expr": expr,
                "timezone": zone_name,
                "after_ms": after_ms,
                "expected": _compact(py_next_run(expr, after_ms, zone_name)),
            }
        )

    cases.append(
        {
            "name": "misfire_classification",
            "kind": "misfire",
            "grace_minutes": 5,
            "now_ms": wall_ms("2026-06-15T12:00:00", "UTC"),
            "expected": _compact(py_misfire(5)),
        }
    )

    now_ms = wall_ms("2026-06-15T12:00:00", "UTC")
    grace_ms = int(_compute_grace_seconds({"kind": "interval", "minutes": 10}, 10) * 1000)
    jobs, due = py_due_jobs(now_ms, grace_ms)
    cases.append(
        {
            "name": "due_selection",
            "kind": "classify_due",
            "now_ms": now_ms,
            "grace_ms": grace_ms,
            "jobs": jobs,
            "expected": _compact(due),
        }
    )

    grace_samples = py_grace_policy()
    cases.append(
        {
            "name": "grace_policy",
            "kind": "grace",
            "samples": grace_samples,
            "expected": _compact(grace_samples),
        }
    )

    cases.append(
        {
            "name": "timezone_and_validation",
            "kind": "helpers",
            "timezone_probes": py_timezone_probes(),
            "validation": py_validation_cases(),
            "expected": _compact(
                {
                    "offsets": [p["offset_seconds"] for p in py_timezone_probes()],
                    "valid": [c["valid"] for c in py_validation_cases()],
                }
            ),
        }
    )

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
