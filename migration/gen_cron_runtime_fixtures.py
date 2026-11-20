"""Record deterministic cron **runtime** results from the pinned Python source.

Three layers of `cron/jobs.py` (plus the pure tick decisions of `cron/scheduler*.py`) are
recorded against temp homes, never the user's real `~/.hermes/cron/jobs.json`:

* **document** — the exact byte format of `jobs.json` for representative job sets
  (create/update/pause/resume/trigger/mark-run/claim/remove sequences, concurrent-writer
  recovery, tolerant-load repairs) with every instant injected as a fixed clock value.
* **tick** — pure tick-selection outcomes for recorded clocks: due jobs, per-job grace
  windows, lateness classes, fast-forward/catch-up verdicts, one-shot retirement and the
  duplicate-delivery suppressions (completed-occurrence ledger, live run claim, in-flight
  registration).

No delivery and no spawning: each recorded "run" is ``create_execution`` +
``finish_execution`` + ``mark_job_run`` against the temp store. Cross-process flock behavior
is NOT recorded (host/OS specific; the Rust port keeps it documented-semantic).
``croniter``'s own error text is recorded for documentation, but the Rust side only asserts
that the refusal happened — Hermes-authored messages must match exactly (``error_stable``).

The Rust replay lives in `rust/hermes_core/tests/cron_store_parity.rs` (documents) and
`rust/hermes_backend/tests/cron_runtime_parity.rs` (ticks).

Run with the pinned test python:
  <test python> migration/gen_cron_runtime_fixtures.py
"""

from __future__ import annotations

import contextlib
import json
import sqlite3
import sys
import tempfile
import types
from datetime import UTC, datetime
from zoneinfo import ZoneInfo
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from cron import executions as _executions  # noqa: E402
from cron import jobs as _jobs  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "cron_runtime.json"

MACHINE_ID = "fixture-host:1"

# Refusal messages that embed third-party (croniter / isoformat parser / json decoder) text.
# The Rust port refuses the same inputs but cannot reproduce that embedded text byte-for-byte.
UNSTABLE_PREFIXES = (
    "Invalid cron expression",   # "…: <croniter message>"
    "Invalid timestamp",         # "…: <datetime.fromisoformat message>"
    "Cron database corrupted",   # "…: <json decoder message>"
)


class _StubUuid:
    """Deterministic stand-in for the ``uuid`` module namespace inside cron.jobs/executions."""

    def __init__(self) -> None:
        self._n = 0

    def uuid4(self) -> types.SimpleNamespace:
        self._n += 1
        # ``uuid.uuid4().hex[:12]`` takes the FIRST 12 hex digits, so the counter must be
        # left-aligned inside those digits (right-padding the tail is an opaque token detail).
        return types.SimpleNamespace(hex=f"{self._n:012x}".ljust(32, "0"))


class _Clock:
    """One mutable injected instant per scenario (no wall-clock reads)."""

    def __init__(self) -> None:
        self.now = datetime(2026, 6, 15, 12, 0, 0, tzinfo=UTC)

    def set(self, iso: str) -> None:
        self.now = datetime.fromisoformat(iso)

    def __call__(self) -> datetime:
        return self.now


@contextlib.contextmanager
def _passthrough_fence(job_id: str):
    """Admission-only stand-in for the per-job fire fence (the flock itself is not under test)."""
    yield True


@contextlib.contextmanager
def fixture_env(clock: _Clock, stub_uuid: _StubUuid):
    """Deterministic clock, ids, machine id, profile zone and executions ledger in a temp home."""
    with tempfile.TemporaryDirectory(prefix="hermes_cron_runtime_") as td:
        tmp = Path(td) / "home"
        tmp.mkdir()
        ledger_file = tmp / "cron" / "executions.db"
        with (
            patch.object(_jobs, "_hermes_now", clock),
            patch.object(_jobs, "get_timezone", lambda: ZoneInfo("UTC")),
            patch.object(_jobs, "_machine_id", lambda: MACHINE_ID),
            patch.object(_jobs, "uuid", stub_uuid),
            patch.object(_jobs, "_fire_job_lock", _passthrough_fence),
            patch.object(_executions, "_hermes_now", clock),
            patch.object(_executions, "uuid", stub_uuid),
            patch.object(_executions, "EXECUTIONS_FILE", ledger_file),
            _jobs.use_cron_store(tmp),
        ):
            yield tmp


def _compact(payload: Any) -> str:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def _read_jobs_file() -> str:
    path = _jobs._current_cron_store().jobs_file
    if not path.exists():
        return ""
    return path.read_text(encoding="utf-8")


def _completed_ledger_rows() -> list[dict[str, Any]]:
    """Every completed execution row the duplicate-delivery gate can see right now."""
    path = _executions.EXECUTIONS_FILE
    if path is None or not path.exists():
        return []
    conn = sqlite3.connect(path)
    try:
        rows = conn.execute(
            "SELECT job_id, scheduled_instant, status, finished_at, claimed_at "
            "FROM executions WHERE status='completed'"
        ).fetchall()
    finally:
        conn.close()
    return [
        {
            "claimed_at": row[4],
            "finished_at": row[3],
            "job_id": row[0],
            "scheduled_instant": row[1],
            "status": row[2],
        }
        for row in rows
    ]


def _error_stable(message: str, type_name: str) -> bool:
    if UNSTABLE_PREFIXES and message.startswith(UNSTABLE_PREFIXES):
        return False
    return type_name == "ValueError"


def _plan_view(job: dict[str, Any], now: datetime) -> dict[str, Any]:
    """The delivery plan the scan produced for one due job (pure fields only)."""
    next_run = job["next_run_at"]
    lateness = max(0.0, _jobs._elapsed_seconds(now, _jobs._ensure_aware(
        datetime.fromisoformat(next_run))))
    grace = _jobs._compute_grace_seconds(job.get("schedule") or {}, job.get("grace_minutes"))
    return {
        "job_id": job["id"],
        "lateness": _jobs._classify_dispatch_lateness(lateness, grace),
        "manual": job.get("manual_run_at") == next_run,
        "name": job.get("name"),
        "scheduled_instant": job.get("_scheduled_instant"),
    }


# --- document scenarios ---------------------------------------------------------------------


def _apply_op(op: dict[str, Any]) -> dict[str, Any]:
    """Run one recorded store operation against the live (patched) cron store."""
    kind = op["op"]
    try:
        if kind == "create":
            record = _jobs.create_job(**op["args"])
            return {"record": _compact(_jobs._normalize_job_record(record))}
        if kind == "update":
            record = _jobs.update_job(op["id"], dict(op["updates"]))
            if record is None:
                return {"missing": True}
            return {"record": _compact(_jobs._normalize_job_record(record))}
        if kind == "pause":
            record = _jobs.pause_job(op["id"], op.get("reason"))
            return {
                "record": None if record is None
                else _compact(_jobs._normalize_job_record(record)),
            }
        if kind == "resume":
            record = _jobs.resume_job(op["id"])
            return {
                "record": None if record is None
                else _compact(_jobs._normalize_job_record(record)),
            }
        if kind == "trigger":
            record = _jobs.trigger_job(op["id"])
            return {
                "record": None if record is None
                else _compact(_jobs._normalize_job_record(record)),
            }
        if kind == "mark_run":
            ok = _jobs.mark_job_run(
                op["id"], op["success"], error=op.get("error"),
                delivery_error=op.get("delivery_error"), status=op.get("status"))
            return {"ok": ok}
        if kind == "claim_dispatch":
            return {"ok": _jobs.claim_dispatch(op["id"])}
        if kind == "claim_fire":
            claimed = _jobs.claim_job_for_fire(op["id"], return_job=True)
            if not claimed:
                return {"ok": False}
            return {
                "record": _compact(_jobs._normalize_job_record(claimed)),
                "scheduled_instant": claimed.get("_scheduled_instant"),
            }
        if kind == "remove":
            return {"ok": _jobs.remove_job(op["id"])}
        if kind == "advance":
            return {"advanced": _jobs.advance_next_runs(op["ids"])}
        if kind == "external_write":
            path = _jobs._current_cron_store().jobs_file
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(op["text"], encoding="utf-8", newline="")
            return {}
        if kind == "write_output":
            written = _jobs.save_job_output(op["id"], op["text"])
            store = _jobs._current_cron_store()
            return {"path": str(written.relative_to(store.cron_dir.parent))}
        raise AssertionError(f"unknown op {kind}")
    except Exception as exc:  # noqa: BLE001 - the recorded refusal IS the fixture
        return {
            "error": str(exc),
            "error_stable": _error_stable(str(exc), type(exc).__name__),
            "error_type": type(exc).__name__,
        }


def _run_document_scenario(name: str, ops: list[dict[str, Any]]) -> dict[str, Any]:
    clock = _Clock()
    stub_uuid = _StubUuid()
    files: list[str] = []
    returns: list[dict[str, Any]] = []
    recorded_ops: list[dict[str, Any]] = []
    with fixture_env(clock, stub_uuid):
        for op in ops:
            recorded = {**op, "uuid_counter": stub_uuid._n}
            clock.set(op["at"])
            result = _apply_op(recorded)
            returns.append({"op": op["op"], **result})
            recorded_ops.append(recorded)
            files.append(_read_jobs_file())
    return {
        "files": files,
        "kind": "document",
        "name": name,
        "ops": recorded_ops,
        "returns": returns,
    }


# Hand-built stores for the repair scenarios (create_job's exact template and field order).


def _job_dict(job_id: str | None, prompt: str, schedule: dict[str, Any], **overrides: Any) -> dict[str, Any]:
    now = "2026-06-15T12:00:00+00:00"
    record: dict[str, Any] = {
        "id": job_id,
        "name": prompt[:50],
        "prompt": prompt,
        "skills": [],
        "skill": None,
        "model": None,
        "provider": None,
        "base_url": None,
        "script": None,
        "no_agent": False,
        "monitor_script": None,
        "monitor_url": None,
        "monitor_state": None,
        "context_from": None,
        "schedule": schedule,
        "schedule_display": schedule.get("display", str(schedule)),
        "repeat": {"times": None, "completed": 0},
        "enabled": True,
        "state": "scheduled",
        "paused_at": None,
        "paused_reason": None,
        "created_at": now,
        "next_run_at": overrides.pop("next_run_at", None),
        "last_run_at": None,
        "last_status": None,
        "last_error": None,
        "last_delivery_error": None,
        "last_delivery_unverified": None,
        "last_failure": None,
        "failure_streak": 0,
        "deliver": "local",
        "origin": None,
        "enabled_toolsets": None,
        "workdir": None,
    }
    record.update(overrides)
    return record


def _interval_schedule(minutes: int) -> dict[str, Any]:
    return {"kind": "interval", "minutes": minutes, "display": f"every {minutes}m"}


def _external_two_job_file() -> str:
    """A jobs.json a 'concurrent writer' produced: the original job plus a new one."""
    keeper = _job_dict("000000000001", "Interval job", _interval_schedule(30),
                       next_run_at="2026-06-15T12:30:00+00:00")
    newcomer = _job_dict("ext-42", "Written by another process",
                         _interval_schedule(60), next_run_at="2026-06-15T13:00:00+00:00")
    payload = {"jobs": [keeper, newcomer], "updated_at": "2026-06-15T12:05:00+00:00"}
    return json.dumps(payload, indent=2, ensure_ascii=False)


def _bare_list_file() -> str:
    return json.dumps([_job_dict("000000000001", "Interval job", _interval_schedule(30))],
                      indent=2, ensure_ascii=False)


def _id_keyed_map_file() -> str:
    """The id-keyed shape external tools write: the record dicts carry no inline id."""
    first = _job_dict(None, "Interval job", _interval_schedule(30))
    del first["id"]
    second = _job_dict(None, "Mapped job", _interval_schedule(15))
    payload = {
        "jobs": {"000000000001": first, "ext-7": second},
        "updated_at": "2026-06-15T12:03:00+00:00",
    }
    return json.dumps(payload, indent=2, ensure_ascii=False)


def _junk_entries_file() -> str:
    good = _job_dict("000000000001", "Interval job", _interval_schedule(30),
                     next_run_at="2026-06-15T12:30:00+00:00")
    payload = {"jobs": [good, "junk-string", 17, None], "updated_at": "2026-06-15T12:05:00+00:00"}
    return json.dumps(payload, indent=2, ensure_ascii=False)


def _bad_repeat_file() -> str:
    good = _job_dict("000000000001", "Interval job", _interval_schedule(30),
                     next_run_at="2026-06-15T12:30:00+00:00")
    good["repeat"] = {"times": 3, "completed": "2"}
    payload = {"jobs": [good], "updated_at": "2026-06-15T12:07:00+00:00"}
    return json.dumps(payload, indent=2, ensure_ascii=False)


def _interval_args(**extra: Any) -> dict[str, Any]:
    return {"prompt": "Interval job", "schedule": "every 30m", **extra}


def _document_scenarios() -> list[dict[str, Any]]:
    scenarios: list[dict[str, Any]] = []
    t_create = "2026-06-15T12:00:00+00:00"

    # 1. A cron job with the full default template plus every optional key (pinned zone,
    #    explicit model/provider, origin delivery, empty toolset allowlist, catch-up opt-out).
    scenarios.append(_run_document_scenario("create_cron_full", [
        {
            "args": {
                "prompt": "Morning brief", "schedule": "0 9 * * *", "name": "brief",
                "model": "gpt-5", "provider": "openai", "deliver": "origin",
                "origin": {"platform": "telegram", "chat_id": "42"},
                "timezone": "Asia/Kolkata", "attach_to_session": True,
                "enabled_toolsets": [], "catch_up": False,
            },
            "at": t_create,
            "op": "create",
        },
    ]))

    # 2. Interval job created, then one successful run: run-history fields land and the
    #    schedule advances from the run instant.
    scenarios.append(_run_document_scenario("interval_mark_run", [
        {"args": _interval_args(), "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:35:00+00:00", "id": "000000000001", "op": "mark_run",
         "success": True},
    ]))

    # 3. One-shot created inside its grace window, dispatch-claimed, run once, completed.
    scenarios.append(_run_document_scenario("once_complete", [
        {"args": {"prompt": "Reminder", "schedule": "in 30m"}, "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:30:10+00:00", "id": "000000000001", "op": "claim_dispatch"},
        {"at": "2026-06-15T12:31:00+00:00", "id": "000000000001", "op": "mark_run",
         "success": True},
    ]))

    # 4. Update/pause/resume lifecycle: schedule kind change, zone pin and clear, disable /
    #    enable, terminal transition, terminal-activation refusal.
    scenarios.append(_run_document_scenario("update_lifecycle", [
        {"args": {"prompt": "Daily", "schedule": "0 9 * * *"}, "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:05:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["schedule", "every 2h"], ["prompt", "Hourly roll-up"]]},
        {"at": "2026-06-15T12:06:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["timezone", "Asia/Kolkata"]]},
        {"at": "2026-06-15T12:07:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["timezone", ""]]},
        {"at": "2026-06-15T12:10:00+00:00", "id": "000000000001", "op": "pause",
         "reason": "hold for review"},
        {"at": "2026-06-15T12:12:00+00:00", "id": "000000000001", "op": "resume"},
        {"at": "2026-06-15T12:15:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["enabled", False]]},
        {"at": "2026-06-15T12:16:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["enabled", True]]},
        {"at": "2026-06-15T12:20:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["state", "completed"], ["enabled", False], ["next_run_at", None]]},
        {"at": "2026-06-15T12:21:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["enabled", True]]},
    ]))

    # 5. Failure streaks: consecutive failures count, a success resets the streak but keeps
    #    the sticky last_failure stamp.
    scenarios.append(_run_document_scenario("fail_streak", [
        {"args": _interval_args(), "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:31:00+00:00", "error": "provider 500", "id": "000000000001",
         "op": "mark_run", "success": False},
        {"at": "2026-06-15T13:01:00+00:00", "error": "provider 502", "id": "000000000001",
         "op": "mark_run", "success": False},
        {"at": "2026-06-15T13:31:00+00:00", "id": "000000000001", "op": "mark_run",
         "success": True},
    ]))

    # 6. Exact Hermes-authored refusal messages (bad fields, empty payload, immutable id,
    #    unknown refs). croniter/parser texts are recorded verbatim but only as refusals.
    scenarios.append(_run_document_scenario("refusals", [
        {"args": {"prompt": "x", "schedule": "0 99 * * *"}, "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "30x"}, "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "2026-13-40T99:00:00"}, "at": t_create,
         "op": "create"},
        {"args": {"prompt": "x", "schedule": "not a schedule"}, "at": t_create, "op": "create"},
        {"args": {"prompt": "", "schedule": "every 30m"}, "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m", "grace_minutes": 2000},
         "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m", "repeat": "abc"},
         "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m", "paused": True,
                  "paused_reason": "hold"}, "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m",
                  "paused_reason": "hold without paused"}, "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m", "timezone": "Mars/Olympus"},
         "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m", "enabled_toolsets": "web"},
         "at": t_create, "op": "create"},
        {"args": {"prompt": "x", "schedule": "every 30m", "catch_up": "yes"},
         "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:05:00+00:00", "id": "missing-id", "op": "update",
         "updates": [["prompt", "nope"]]},
        {"at": "2026-06-15T12:06:00+00:00", "id": "missing-id", "op": "remove"},
    ]))

    # 7. Past one-shots: create/refuse, terminal transition, resume and update refusals.
    scenarios.append(_run_document_scenario("past_oneshot_refusals", [
        {"args": {"prompt": "old", "schedule": "2026-06-01T09:00:00+00:00"},
         "at": t_create, "op": "create"},
        {"args": {"prompt": "fresh", "schedule": "2026-06-15T11:59:30+00:00"},
         "at": t_create, "op": "create"},
        {"args": {"prompt": "catch", "schedule": "2026-06-01T09:00:00+00:00",
                  "catch_up": True}, "at": t_create, "op": "create"},
        {"at": t_create, "id": "000000000002", "op": "update",
         "updates": [["schedule", "2026-06-01T09:00:00+00:00"]]},
        {"at": t_create, "id": "000000000002", "op": "update",
         "updates": [["state", "completed"], ["enabled", False], ["next_run_at", None]]},
        {"at": t_create, "id": "000000000002", "op": "resume"},
    ]))

    # 8. A concurrent writer's create survives the shrink-merge (stamp mismatch), and an
    #    intentional remove does not resurrect it.
    scenarios.append(_run_document_scenario("concurrent_recovery", [
        {"args": _interval_args(), "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:05:00+00:00", "op": "external_write",
         "text": _external_two_job_file()},
        {"at": "2026-06-15T12:06:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["prompt", "kept after merge"]]},
        {"at": "2026-06-15T12:07:00+00:00", "id": "ext-42", "op": "remove"},
    ]))

    # 9. Tolerant load repairs: bare list, id-keyed map, junk entries, bad repeat counters,
    #    corrupt JSON. Each repair is persisted by the next load; the corrupt store refuses.
    scenarios.append(_run_document_scenario("load_repairs", [
        {"args": _interval_args(), "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:01:00+00:00", "op": "external_write",
         "text": _bare_list_file()},
        {"at": "2026-06-15T12:02:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["prompt", "after bare list"]]},
        {"at": "2026-06-15T12:03:00+00:00", "op": "external_write",
         "text": _id_keyed_map_file()},
        {"at": "2026-06-15T12:04:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["prompt", "after id map"]]},
        {"at": "2026-06-15T12:05:00+00:00", "op": "external_write",
         "text": _junk_entries_file()},
        {"at": "2026-06-15T12:06:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["prompt", "after junk"]]},
        {"at": "2026-06-15T12:07:00+00:00", "op": "external_write",
         "text": _bad_repeat_file()},
        {"at": "2026-06-15T12:08:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["prompt", "after repeat repair"]]},
        {"at": "2026-06-15T12:09:00+00:00", "op": "external_write",
         "text": "{ this is not json"},
        {"at": "2026-06-15T12:10:00+00:00", "id": "000000000001", "op": "update",
         "updates": [["prompt", "unreachable"]]},
    ]))

    # 10. Fire-claim flow: claim advances the schedule and stamps the claim, a second claim
    #     loses, the run outcome clears the claim.
    scenarios.append(_run_document_scenario("claim_flow", [
        {"args": _interval_args(), "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:30:10+00:00", "id": "000000000001", "op": "claim_fire"},
        {"at": "2026-06-15T12:31:00+00:00", "id": "000000000001", "op": "claim_fire"},
        {"at": "2026-06-15T12:35:00+00:00", "id": "000000000001", "op": "mark_run",
         "success": True},
    ]))

    # 11. Run output files: timestamped name under cron/output/<id>/, removal cleans up.
    scenarios.append(_run_document_scenario("output_files", [
        {"args": _interval_args(), "at": t_create, "op": "create"},
        {"at": "2026-06-15T12:31:00+00:00", "id": "000000000001", "op": "write_output",
         "text": "run one"},
        {"at": "2026-06-15T13:01:00+00:00", "id": "000000000001", "op": "write_output",
         "text": "run two"},
        {"at": "2026-06-15T13:05:00+00:00", "id": "000000000001", "op": "remove"},
    ]))

    return scenarios


# --- tick scenarios -------------------------------------------------------------------------

_DEFAULT_LEDGER_ROW = {
    "at": "2026-06-15T12:00:40+00:00",
    "claimed_at": "2026-06-15T12:00:00+00:00",
    "finished_at": "2026-06-15T12:00:40+00:00",
    "job_id": "000000000002",
    "scheduled_instant": "2026-06-15T12:00:00+00:00",
    "status": "completed",
}


def _run_tick_scenario(
    name: str, specs: list[dict[str, Any]], ticks: list[dict[str, Any]]
) -> dict[str, Any]:
    clock = _Clock()
    stub_uuid = _StubUuid()
    with fixture_env(clock, stub_uuid):
        # Seed the store through the real create_job, then pin ``next_run_at`` and extra
        # fields exactly so every later tick sees a controlled due state.
        for spec in specs:
            clock.set(spec["created_at"])
            record = _jobs.create_job(**spec["args"])
            if "next_run_at" in spec:
                record["next_run_at"] = spec["next_run_at"]
            for key, value in spec.get("fields", {}).items():
                record[key] = value
            jobs = _jobs.load_jobs()
            for i, job in enumerate(jobs):
                if job["id"] == record["id"]:
                    jobs[i] = record
            _jobs.save_jobs(jobs, replace=True)
            for row in spec.get("seed_ledger", []):
                clock.set(row["at"])
                execution = _executions.create_execution(
                    row["job_id"], source="builtin",
                    scheduled_instant=row["scheduled_instant"])
                _executions.finish_execution(execution["id"], success=True)
        initial_file = _read_jobs_file()
        recorded_ticks: list[dict[str, Any]] = []
        for tick in ticks:
            clock.set(tick["now"])
            for job_id in tick.get("register", []):
                _scheduler_module().try_register_running_job(job_id, owner=object())
            for job_id in tick.get("release", []):
                _scheduler_module().release_running_job(job_id)
            ledger = _completed_ledger_rows()
            plans = _jobs.get_due_jobs()
            plan_views = [_plan_view(job, clock.now) for job in plans]
            # The dispatch layer (cron.scheduler._submit_with_guard) drops jobs already
            # registered in this process's running set; the scan itself does not.
            registered = set(tick.get("register", []))
            skipped = [
                {"job_id": plan["job_id"], "reason": "in_flight"}
                for plan in plan_views if plan["job_id"] in registered
            ]
            dispatched = [plan for plan in plan_views if plan["job_id"] not in registered]
            if tick.get("advance"):
                _jobs.advance_next_runs([job["id"] for job in plans])
            for run in tick.get("runs", []):
                execution = _executions.create_execution(
                    run["id"], source="builtin",
                    scheduled_instant=run.get("scheduled_instant"))
                _executions.finish_execution(execution["id"], success=run.get("success", True))
                _jobs.mark_job_run(
                    run["id"], run.get("success", True), error=run.get("error"),
                    delivery_error=run.get("delivery_error"), status=run.get("status"))
            for job_id in tick.get("register", []):
                if not any(run["id"] == job_id for run in tick.get("runs", [])):
                    continue  # a held registration: no run finished, the lease stays
                _scheduler_module().release_running_job(job_id)
            recorded_ticks.append({
                "advance": tick.get("advance", False),
                "file": _read_jobs_file(),
                "in_flight": tick.get("register", []),
                "ledger": ledger,
                "now": tick["now"],
                "plans": plan_views,
                "runs": tick.get("runs", []),
                "skipped": skipped,
                "dispatched": dispatched,
            })
    return {"initial_file": initial_file, "kind": "tick", "name": name, "ticks": recorded_ticks}


def _scheduler_module():
    from cron import scheduler

    return scheduler


def _tick_scenarios() -> list[dict[str, Any]]:
    scenarios: list[dict[str, Any]] = []

    # T1. Interval mix: on-time fires, a completed-occurrence suppression, a grace_minutes=0
    #     job and a half-paused self-disable.
    specs_t1 = [
        {"args": _interval_args(), "created_at": "2026-06-15T12:00:00+00:00",
         "next_run_at": "2026-06-15T12:30:00+00:00"},
        {"args": _interval_args(name="Ledger completed"),
         "created_at": "2026-06-15T12:00:00+00:00",
         "next_run_at": "2026-06-15T12:00:00+00:00",
         "seed_ledger": [_DEFAULT_LEDGER_ROW]},
        {"args": {"prompt": "No catch up", "schedule": "*/30 * * * *",
                  "grace_minutes": 0},
         "created_at": "2026-06-15T12:00:00+00:00",
         "next_run_at": "2026-06-15T12:30:00+00:00"},
        {"args": _interval_args(name="Half paused"),
         "created_at": "2026-06-15T12:00:00+00:00",
         "next_run_at": "2026-06-15T12:30:00+00:00",
         "fields": {"paused_at": "2026-06-15T11:00:00+00:00"}},
    ]
    ticks_t1 = [
        {"advance": True,
         "ledger": [],
         "now": "2026-06-15T12:30:10+00:00",
         "runs": [{"id": "000000000001", "scheduled_instant": "2026-06-15T12:30:00+00:00",
                   "success": True}]},
        {"advance": True, "ledger": [], "now": "2026-06-15T13:02:00+00:00", "runs": []},
        {"advance": True, "ledger": [], "now": "2026-06-15T13:05:00+00:00", "runs": []},
    ]
    scenarios.append(_run_tick_scenario("interval_due_mix", specs_t1, ticks_t1))

    # T2. One-shot lifecycle: on-time run, past-grace retire (catch-up off), past-grace late
    #     fire (catch-up on), a live run_claim skip and a ledger-completed suppression.
    specs_t2 = [
        {"args": {"prompt": "On time", "schedule": "2026-06-15T12:30:00+00:00"},
         "created_at": "2026-06-15T12:00:00+00:00",
         "next_run_at": "2026-06-15T12:30:00+00:00"},
        {"args": {"prompt": "Stale reminder", "schedule": "2026-06-15T11:00:00+00:00"},
         "created_at": "2026-06-15T08:00:00+00:00",
         "next_run_at": "2026-06-15T11:00:00+00:00"},
        {"args": {"prompt": "Catch up reminder", "schedule": "2026-06-15T11:00:00+00:00",
                  "catch_up": True},
         "created_at": "2026-06-15T08:00:00+00:00",
         "next_run_at": "2026-06-15T11:00:00+00:00"},
        {"args": {"prompt": "Claimed elsewhere", "schedule": "2026-06-15T12:30:00+00:00"},
         "created_at": "2026-06-15T12:00:00+00:00",
         "fields": {"run_claim": {"at": "2026-06-15T12:25:00+00:00", "by": MACHINE_ID}},
         "next_run_at": "2026-06-15T12:30:00+00:00"},
        {"args": {"prompt": "Completed already", "schedule": "2026-06-15T12:00:00+00:00"},
         "created_at": "2026-06-15T11:00:00+00:00",
         "next_run_at": "2026-06-15T12:00:00+00:00",
         "seed_ledger": [{
             "at": "2026-06-15T12:00:30+00:00",
             "job_id": "000000000005",
             "scheduled_instant": "2026-06-15T12:00:00+00:00",
         }]},
    ]
    ticks_t2 = [
        {"advance": False, "ledger": [], "now": "2026-06-15T12:30:10+00:00",
         "runs": [
             {"id": "000000000001", "scheduled_instant": "2026-06-15T12:30:00+00:00",
              "success": True},
             {"id": "000000000003", "scheduled_instant": "2026-06-15T11:00:00+00:00",
              "success": True},
         ]},
        {"advance": False, "ledger": [], "now": "2026-06-15T12:35:00+00:00", "runs": []},
        {"advance": False, "ledger": [], "now": "2026-06-15T13:00:00+00:00", "runs": []},
    ]
    scenarios.append(_run_tick_scenario("oneshot_lifecycle", specs_t2, ticks_t2))

    # T3. Fast-forward: a job overdue past its grace collapses its backlog; catch-up off
    #     skips the fire but still re-anchors.
    specs_t3 = [
        {"args": _interval_args(), "created_at": "2026-06-15T09:00:00+00:00",
         "next_run_at": "2026-06-15T10:00:00+00:00"},
        {"args": _interval_args(name="Catch up off", catch_up=False),
         "created_at": "2026-06-15T09:00:00+00:00",
         "next_run_at": "2026-06-15T10:00:00+00:00"},
    ]
    ticks_t3 = [
        {"advance": True, "ledger": [], "now": "2026-06-15T12:35:00+00:00",
         "runs": [{"id": "000000000001", "scheduled_instant": "2026-06-15T10:00:00+00:00",
                   "success": True}]},
        {"advance": False, "ledger": [], "now": "2026-06-15T13:05:00+00:00", "runs": []},
    ]
    scenarios.append(_run_tick_scenario("fast_forward", specs_t3, ticks_t3))

    # T4. Pending-slot restore: a tick that advanced but died before the claim has its slot
    #     restored once as the due instant.
    specs_t4 = [
        {"args": _interval_args(), "created_at": "2026-06-15T11:00:00+00:00",
         "next_run_at": "2026-06-15T12:00:00+00:00"},
    ]
    ticks_t4 = [
        {"advance": True, "ledger": [], "now": "2026-06-15T12:00:10+00:00", "runs": []},
        {"advance": True, "ledger": [], "now": "2026-06-15T12:02:00+00:00",
         "runs": [{"id": "000000000001", "scheduled_instant": "2026-06-15T12:00:00+00:00",
                   "success": True}]},
        {"advance": False, "ledger": [], "now": "2026-06-15T12:33:00+00:00", "runs": []},
    ]
    scenarios.append(_run_tick_scenario("pending_slot_restore", specs_t4, ticks_t4))

    # T5. In-flight suppression: a registered job's dispatch is skipped while its lease is
    #     held; after release the next tick dispatches normally.
    specs_t5 = [
        {"args": _interval_args(), "created_at": "2026-06-15T11:30:00+00:00",
         "next_run_at": "2026-06-15T12:00:00+00:00"},
    ]
    ticks_t5 = [
        {"advance": True, "ledger": [], "now": "2026-06-15T12:00:10+00:00",
         "register": ["000000000001"], "runs": []},
        {"advance": True, "ledger": [], "now": "2026-06-15T12:32:00+00:00",
         "release": ["000000000001"], "runs": []},
        {"advance": True, "ledger": [], "now": "2026-06-15T13:02:00+00:00",
         "runs": [{"id": "000000000001", "scheduled_instant": "2026-06-15T12:00:00+00:00",
                   "success": True}]},
    ]
    scenarios.append(_run_tick_scenario("in_flight_suppression", specs_t5, ticks_t5))

    return scenarios


def main() -> None:
    cases: list[dict[str, Any]] = []
    cases.extend(_document_scenarios())
    cases.extend(_tick_scenarios())
    assert len(cases) == 16, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
