"""Record deterministic cron **quota-hold** decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/quota_hold.rs`) is a pure decision core over injected
facts: no clock, env, filesystem, network, DB, threads or sends. Every expected value here is
computed by a real pinned helper from ``cron/quota_hold.py`` and its immediate pure dependencies:

* ``cron.quota_hold.plan_hold`` — the park / coalesce / recover / clear decision itself.
* ``cron.quota_hold.hold_active`` — an expired marker is inert.
* ``cron.quota_hold.is_recovery_fire`` — the off-lattice recovery fingerprint.
* ``cron.quota_hold.clear_state`` — the release path (``cron.jobs.mark_job_run`` and
  ``cron.job_definition.merge_job_definition`` both call it).
* ``cron.quota_hold.hold_seconds_from_failure`` — the hint is read only from a rate-limited
  ``AuthError`` in the cause chain, never from arbitrary text.
* ``cron.jobs._schedule_cadence_seconds`` / ``compute_next_run`` — cadence and the first legal
  occurrence after the window. Both are pinned to a fixed ``_hermes_now``; ``compute_next_run``
  is called with the job's pinned ``timezone`` so a zone owns the whole path. Rust receives the
  resulting instant as an injected fact, so it never opens a tz DB.

Run with the pinned test python:
  <test python> migration/gen_quota_hold_fixtures.py
"""

from __future__ import annotations

import json
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from cron import jobs as jobs_mod  # noqa: E402
from cron import quota_hold as qh  # noqa: E402
from cron.jobs import _schedule_cadence_seconds, compute_next_run  # noqa: E402
from hermes_cli.auth import CODEX_RATE_LIMITED_CODE, AuthError  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "quota_hold.json"

NOW = datetime.fromisoformat("2026-09-18T12:01:00+00:00")
_EPOCH = datetime(1970, 1, 1, tzinfo=UTC)
# Sentinel: patch ``jobs.compute_next_run`` to return None (malformed expr / croniter missing).
_NO_SLOT = object()


def _epoch_ms(value: str | datetime | None) -> int | None:
    """Whole-second instants only: exact integer epoch ms, no float rounding."""
    if value is None:
        return None
    parsed = value if isinstance(value, datetime) else datetime.fromisoformat(value)
    if parsed.tzinfo is None:  # Rust parse_iso treats a naive wall clock as UTC
        parsed = parsed.replace(tzinfo=UTC)
    delta = parsed.astimezone(UTC) - _EPOCH
    return int(delta // timedelta(milliseconds=1))


def _hint(seconds: int | None) -> float | None:
    """The real ``hold_seconds_from_failure`` extraction through a wrapped cause chain; ``None``
    models a run that reached the model (no rate-limited AuthError anywhere in the chain)."""
    if seconds is None:
        return qh.hold_seconds_from_failure(RuntimeError("model said no"))
    cause = AuthError(
        f"Codex provider quota exhausted (429); retry after {seconds}s.",
        provider="openai-codex",
        code=CODEX_RATE_LIMITED_CODE,
    )
    try:
        raise RuntimeError("provider resolve failed") from cause
    except RuntimeError as wrapped:
        return qh.hold_seconds_from_failure(wrapped)


def _job(
    schedule: dict[str, Any],
    *,
    next_run_at: str | None,
    state: str = "scheduled",
    marker: str | None = None,
    fingerprint: str | None = None,
    queued: bool = False,
    timezone: str | None = None,
) -> dict[str, Any]:
    job: dict[str, Any] = {
        "id": "q1",
        "name": "quota job",
        "schedule": schedule,
        "state": state,
        "next_run_at": next_run_at,
    }
    if marker is not None:
        job[qh.STATE_KEY] = marker
    if fingerprint is not None:
        job[qh.SCHEDULE_EXPR_KEY] = fingerprint
    if timezone is not None:
        job["timezone"] = timezone
    if queued:
        # ``extra_fire.queued``: the run-now stamp equals next_run_at AND the saved slot exists.
        job["manual_run_at"] = next_run_at
        job["manual_run_restore_at"] = "2026-09-25T12:00:00+00:00"
    return job


def _facts_of(
    job: dict[str, Any], hold_seconds: float, *, recover_consumed_fire: bool,
    coalesced_override: Any = None,
) -> dict[str, Any]:
    """Every fact Rust reads, recorded from pinned helpers (no tz DB / clock on the Rust side)."""
    schedule = job.get("schedule") or {}
    kind = schedule.get("kind")
    if kind == "interval":
        cadence = _schedule_cadence_seconds(schedule)
    elif kind == "cron":
        cadence = _schedule_cadence_seconds(schedule)
    else:
        cadence = None
    if coalesced_override is _NO_SLOT:
        coalesced = None
    else:
        window_end = qh._window_end(hold_seconds)
        coalesced = compute_next_run(
            schedule, window_end.isoformat(), timezone=job.get("timezone")
        )
    return {
        "now_ms": _epoch_ms(NOW),
        "hold_seconds": int(hold_seconds),
        "kind": kind if kind in {"cron", "interval"} else "other",
        "paused": job.get("state") == "paused",
        "natural_next_ms": _epoch_ms(job.get("next_run_at")),
        "cadence_seconds": int(cadence) if cadence else None,
        "hold_until_ms": _epoch_ms(job.get(qh.STATE_KEY)),
        "expr_fingerprint": job.get(qh.SCHEDULE_EXPR_KEY),
        "expr": schedule.get("expr"),
        "extra_fire_queued": _queued(job),
        "recover_consumed_fire": recover_consumed_fire,
        "coalesced_next_ms": _epoch_ms(coalesced),
        "terminal": False,
        "schedule_changed": False,
    }


def _queued(job: dict[str, Any]) -> bool:
    from cron.extra_fire import queued

    return queued(job)


def _plan_case(
    name: str,
    job: dict[str, Any],
    hold_seconds: float,
    *,
    recover_consumed_fire: bool = False,
    coalesced_override: Any = None,
) -> dict[str, Any]:
    """Call the real pinned ``plan_hold`` and classify its observable outcome."""
    facts = _facts_of(
        job, hold_seconds,
        recover_consumed_fire=recover_consumed_fire,
        coalesced_override=coalesced_override,
    )
    window_ms = _epoch_ms(qh._window_end(hold_seconds))
    active_before = qh.hold_active(job, NOW)
    recovery_before = bool(job.get("next_run_at")) and qh.is_recovery_fire(
        job, job["next_run_at"]
    )

    if coalesced_override is _NO_SLOT:
        # Model a compute_next_run refusal (malformed expr / croniter unavailable): the Python
        # helper falls back to ``or window_end.isoformat()``.
        with patch.object(jobs_mod, "compute_next_run", return_value=None):
            parked = qh.plan_hold(
                job, hold_seconds, recover_consumed_fire=recover_consumed_fire
            )
    else:
        parked = qh.plan_hold(job, hold_seconds, recover_consumed_fire=recover_consumed_fire)

    next_at = job.get("next_run_at")
    parked_ms = _epoch_ms(next_at)
    recovery_after = bool(next_at) and qh.is_recovery_fire(job, next_at)
    active_after = qh.hold_active(job, NOW)

    schedule = job.get("schedule") or {}
    eligible = schedule.get("kind") in {"cron", "interval"} and job.get("state") != "paused"
    if not parked:
        verdict = "ineligible" if not eligible else "no_hold"
    elif recovery_after:
        verdict = "recovery_fire"
    elif schedule.get("kind") == "cron" and not _queued(job):
        # The coalesce branch; with no first legal slot Python falls back to the window
        # boundary, but it is still the coalesce branch (no recovery fingerprint).
        verdict = "coalesced"
    else:
        verdict = "boundary_park"

    # Invariants Rust must also satisfy: the marker is the parked instant, and only a recovery
    # fire carries the schedule-expression fingerprint.
    if parked:
        assert job.get(qh.STATE_KEY) == next_at, name
        assert (job.get(qh.SCHEDULE_EXPR_KEY) is not None) == recovery_after, name
    else:
        assert qh.STATE_KEY not in job, name
        assert qh.SCHEDULE_EXPR_KEY not in job, name

    return {
        "kind": "plan",
        "name": name,
        "facts": facts,
        "expected": {
            "verdict": verdict,
            "parked": parked,
            "parked_ms": parked_ms if parked else None,
            "window_end_ms": window_ms,
            "recovery": recovery_after,
            "recovery_before": recovery_before,
            "hold_active_before": active_before,
            "hold_active_after": active_after,
        },
    }


def _hold_case(name: str, marker: str | None) -> dict[str, Any]:
    job = {} if marker is None else {qh.STATE_KEY: marker}
    expected = qh.hold_active(job, NOW)
    return {
        "kind": "hold",
        "name": name,
        "facts": {
            "now_ms": _epoch_ms(NOW),
            "hold_until_ms": _epoch_ms(marker),
        },
        "expected": {"active": expected},
    }


def _release_case(
    name: str,
    *,
    marker: str | None,
    hint_seconds: int | None,
    terminal: bool = False,
    schedule_changed: bool = False,
) -> dict[str, Any]:
    """Mirror ``cron.jobs.mark_job_run``'s quota branch plus the schedule-edit clear, executing
    the real ``cron.quota_hold.clear_state`` / ``hold_active`` for the expected outcome."""
    hint = _hint(hint_seconds)
    release = schedule_changed or terminal or not hint
    job = {} if marker is None else {qh.STATE_KEY: marker, qh.SCHEDULE_EXPR_KEY: "0 12 * * 5"}
    active_before = qh.hold_active(job, NOW)
    if release:
        qh.clear_state(job)
    active_after = qh.hold_active(job, NOW)

    if release:
        verdict = "released"
    elif marker is None:
        verdict = "no_hold_marker"
    elif active_after:
        verdict = "hold_kept"
    else:
        verdict = "expired"

    if release:
        assert qh.STATE_KEY not in job and qh.SCHEDULE_EXPR_KEY not in job, name
    return {
        "kind": "release",
        "name": name,
        "facts": {
            "now_ms": _epoch_ms(NOW),
            "hold_until_ms": _epoch_ms(marker),
            "hold_seconds": int(hint) if hint else 0,
            "terminal": terminal,
            "schedule_changed": schedule_changed,
        },
        "expected": {
            "verdict": verdict,
            "active_before": active_before,
            "active_after": active_after,
        },
    }


WEEKLY = {"kind": "cron", "expr": "0 12 * * 5"}
HOURLY = {"kind": "cron", "expr": "0 * * * *"}
DAILY = {"kind": "cron", "expr": "0 9 * * *"}
INTERVAL = {"kind": "interval", "minutes": 30}
FUTURE_MARKER = "2026-09-18T13:01:00+00:00"
PAST_MARKER = "2026-09-18T11:01:00+00:00"


def build_cases() -> list[dict[str, Any]]:
    """Pin both module clocks for the whole recording so a fixture never depends on wall time."""
    with patch.object(qh, "_hermes_now", lambda: NOW), patch.object(
        jobs_mod, "_hermes_now", lambda: NOW
    ):
        return _build_cases()


def _build_cases() -> list[dict[str, Any]]:
    # Verify the hint extraction against the real helper before recording any plan case.
    assert _hint(7200) == 7200.0
    assert _hint(None) is None

    cases: list[dict[str, Any]] = []

    # --- plan cases (13) --------------------------------------------------------------------
    cases.append(_plan_case(
        "interval_blocked_coalesces_to_boundary",
        _job(INTERVAL, next_run_at="2026-09-18T12:10:00+00:00"),
        7200,
    ))
    cases.append(_plan_case(
        "cron_blocked_weekly_pinned_zone_first_legal_slot",
        _job(WEEKLY, next_run_at="2026-09-18T12:00:00+00:00", timezone="America/Toronto"),
        20 * 60 * 60,
    ))
    cases.append(_plan_case(
        "cron_blocked_queued_run_now_waits_at_boundary",
        _job(WEEKLY, next_run_at="2026-09-18T12:00:00+00:00", queued=True, timezone="UTC"),
        20 * 60 * 60,
    ))
    cases.append(_plan_case(
        "cron_not_blocked_no_recovery_clears_marker",
        _job(WEEKLY, next_run_at="2026-09-25T12:01:00+00:00", marker=PAST_MARKER,
             fingerprint="0 12 * * 5", timezone="UTC"),
        3600,
    ))
    cases.append(_plan_case(
        "cron_sparse_recovers_consumed_fire_at_window_end",
        _job(WEEKLY, next_run_at="2026-09-25T12:01:00+00:00", timezone="UTC"),
        20 * 60 * 60,
        recover_consumed_fire=True,
    ))
    cases.append(_plan_case(
        "cron_dense_skips_near_duplicate_recovery",
        _job(HOURLY, next_run_at="2026-09-18T13:00:00+00:00", timezone="UTC"),
        57 * 60 - qh.HOLD_SLACK_SECONDS,
        recover_consumed_fire=True,
    ))
    cases.append(_plan_case(
        "cron_recovery_fire_failing_again_is_not_reparked",
        _job(WEEKLY, next_run_at="2026-09-25T12:01:00+00:00", marker=FUTURE_MARKER,
             fingerprint="0 12 * * 5", timezone="UTC"),
        20 * 60 * 60,
        recover_consumed_fire=True,
    ))
    cases.append(_plan_case(
        "paused_cron_is_ineligible",
        _job(WEEKLY, next_run_at="2026-09-18T12:00:00+00:00", state="paused", timezone="UTC"),
        7200,
    ))
    cases.append(_plan_case(
        "one_shot_is_ineligible",
        _job({"kind": "once", "run_at": "2026-09-18T12:00:00+00:00"},
             next_run_at="2026-09-18T12:00:00+00:00"),
        3600,
    ))
    cases.append(_plan_case(
        "interval_not_blocked_keeps_natural_schedule",
        _job(INTERVAL, next_run_at="2026-09-18T14:00:00+00:00"),
        3600,
    ))
    cases.append(_plan_case(
        "cron_blocked_with_existing_marker_recoalesces",
        _job(WEEKLY, next_run_at="2026-09-18T12:00:00+00:00", marker=FUTURE_MARKER,
             fingerprint="0 12 * * 5", timezone="UTC"),
        20 * 60 * 60,
    ))
    cases.append(_plan_case(
        "cron_blocked_without_first_legal_slot_uses_boundary",
        _job(WEEKLY, next_run_at="2026-09-18T12:00:00+00:00", timezone="UTC"),
        20 * 60 * 60,
        coalesced_override=_NO_SLOT,
    ))
    cases.append(_plan_case(
        "cron_blocked_daily_pinned_kolkata_slot",
        _job(DAILY, next_run_at="2026-09-18T09:00:00+00:00", timezone="Asia/Kolkata"),
        6 * 60 * 60,
    ))

    # --- hold-active cases (4) --------------------------------------------------------------
    cases.append(_hold_case("active_marker_in_future", FUTURE_MARKER))
    cases.append(_hold_case("expired_marker_is_inert", PAST_MARKER))
    cases.append(_hold_case("absent_marker_is_inert", None))
    cases.append(_hold_case("marker_exactly_now_is_inert", NOW.isoformat()))

    # --- release cases (7) ------------------------------------------------------------------
    cases.append(_release_case(
        "model_reached_releases_hold", marker=FUTURE_MARKER, hint_seconds=None
    ))
    cases.append(_release_case(
        "schedule_edit_releases_hold", marker=FUTURE_MARKER, hint_seconds=7200,
        schedule_changed=True,
    ))
    cases.append(_release_case(
        "terminal_job_releases_hold", marker=FUTURE_MARKER, hint_seconds=7200, terminal=True,
    ))
    cases.append(_release_case(
        "zero_hint_releases_hold", marker=FUTURE_MARKER, hint_seconds=0
    ))
    cases.append(_release_case(
        "active_hold_stays_kept", marker=FUTURE_MARKER, hint_seconds=7200
    ))
    cases.append(_release_case(
        "expired_marker_reports_expired", marker=PAST_MARKER, hint_seconds=7200
    ))
    cases.append(_release_case(
        "no_marker_reports_absent", marker=None, hint_seconds=7200
    ))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 24, len(cases)
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {"plan": 13, "hold": 4, "release": 7}, counts
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
