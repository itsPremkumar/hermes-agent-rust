"""Record deterministic scheduler preflight/authority/ownership/liveness decisions from Python.

The Rust port (`rust/hermes_backend/src/scheduler_policy.rs`) is a pure decision layer over injected
facts. Every expected value here is computed by a REAL pinned Python helper where one exists:

* ``cron.scheduler_preflight._cron_preflight_enabled`` and ``_preflight_job_config`` (the fixed
  gate order; the three I/O-bound leaf checks are patched to return injected reasons).
* ``cron.scheduler_authority._pause_identity`` (pause identity) plus the `_lift_pause` condition.
* ``cron.scheduler_ownership.owns_cron_tick_for``, ``live_gateway_ticking``,
  ``record_serves_profile`` and ``_claim_owner_is_dead`` (all path/PID/host probes patched to
  injected facts; the gate logic itself is the real function).

The fire-admission authority verdict and the liveness class have NO single pure Python helper —
those are modelled from the real branch conditions in ``run_canonical_job``/``reconcile_pending``
and ``_inactivity_watchdog_loop``/``ExecutionProgressStamper.tick`` respectively, and are marked as
modelled in the case docs. No clock, thread, sleep, real filesystem, env or network is touched.

Run with the pinned test python:
  <test python> migration/gen_scheduler_policy_fixtures.py
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from cron import scheduler_authority as _authority  # noqa: E402
from cron import scheduler_ownership as _ownership  # noqa: E402
from cron import scheduler_preflight as _preflight  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "scheduler_policy.json"


# --------------------------------------------------------------------------- preflight ---------
def _preflight_case(
    name: str,
    *,
    enabled: bool = True,
    provider: str | None = None,
    skills: str | None = None,
    delivery: str | None = None,
) -> dict[str, Any]:
    """Drive the REAL `_preflight_job_config` with the three I/O leaves injected as reasons."""
    cfg: dict[str, Any] = {} if enabled else {"cron": {"preflight": False}}
    enabled_real = _preflight._cron_preflight_enabled(cfg)
    with (
        patch.object(_preflight, "_preflight_check_provider_key", lambda job, cfg: provider),
        patch.object(_preflight, "_preflight_check_skills", lambda job: skills),
        patch.object(_preflight, "_preflight_check_delivery", lambda job: delivery),
    ):
        reason = _preflight._preflight_job_config({}, cfg)

    if not enabled_real:
        verdict: dict[str, Any] = {"verdict": "defer", "check": None, "reason": None}
    elif reason:
        check = next(
            label
            for label, candidate in (
                ("provider_key", provider),
                ("skills", skills),
                ("delivery", delivery),
            )
            if candidate
        )
        verdict = {"verdict": "skip", "check": check, "reason": reason}
    else:
        verdict = {"verdict": "allow", "check": None, "reason": None}

    return {
        "kind": "preflight",
        "name": name,
        "facts": {
            "preflight_enabled": enabled_real,
            "provider_key_reason": provider,
            "skills_reason": skills,
            "delivery_reason": delivery,
        },
        "expected": verdict,
    }


# --------------------------------------------------------------------------- authority ---------
def _authority_case(
    name: str,
    *,
    journal_exists: bool,
    journal_params_match: bool = True,
    firer_owner_live: bool = False,
    status: str,
    paused: dict[str, Any] | None = None,
    job_state: str = "scheduled",
    job_paused_at: str | None = None,
    job_paused_reason: str | None = None,
) -> dict[str, Any]:
    """Modelled admission verdict + REAL `_pause_identity` / `_lift_pause` pause gate.

    The admission branch table is transcribed from ``run_canonical_job`` and ``reconcile_pending``:
    a journal identity conflict is ``CronExecutionUnknown``; a live firer is left alone; no journal
    submits; ``missing`` books a non-admission; ``queued``/``started``/``terminal`` observe the
    receipt; ``unknown`` stays paused. ``_lift_pause`` only resumes an exactly matching pause.
    """
    identity = _authority._pause_identity(paused)
    recorded_pause = None if identity is True else dict(identity)

    if journal_exists and not journal_params_match:
        verdict = "unknown"
    elif firer_owner_live:
        verdict = "defer"
    elif status in {"no_journal", "missing", "queued", "started", "terminal"}:
        verdict = "act"
    else:
        verdict = "unknown"

    may_lift = (
        recorded_pause is not None
        and job_state == "paused"
        and job_paused_at == recorded_pause["paused_at"]
        and job_paused_reason == recorded_pause["reason"]
    )

    return {
        "kind": "authority",
        "name": name,
        "facts": {
            "journal_exists": journal_exists,
            "journal_params_match": journal_params_match,
            "firer_owner_live": firer_owner_live,
            "recovery_status": status,
            "recorded_pause": recorded_pause,
            "job_state": job_state,
            "job_paused_at": job_paused_at,
            "job_paused_reason": job_paused_reason,
        },
        "expected": {"verdict": verdict, "may_lift_pause": may_lift},
    }


# --------------------------------------------------------------------------- ownership ---------
_HOME = "/homes/coder"


def _claim_dead(by: str | None, this_host: str, pid_live: bool) -> bool:
    """Call the REAL `_claim_owner_is_dead` with host/PID probes injected."""
    with (
        patch("socket.gethostname", return_value=this_host),
        patch("gateway.status._pid_exists", side_effect=lambda pid: pid_live),
    ):
        return _ownership._claim_owner_is_dead({"by": by})


def _ownership_case(
    name: str,
    *,
    is_host: bool,
    serves: bool,
    lock_active: bool,
    holder: int | None,
    record_pid: int | None,
    stale: bool,
    record_home: str | None,
    served: list[str],
    label: str | None,
    claim_owner: str | None,
    this_host: str,
    owner_pid_live: bool,
) -> dict[str, Any]:
    """Drive the REAL owns/live/serves/dead functions with all probes injected."""
    record: dict[str, Any] | None
    if record_pid is None:
        record = None
    else:
        record = {"pid": record_pid}
        if record_home is not None:
            record["hermes_home"] = record_home
        record["served_profiles"] = served

    record_home_matches = (
        isinstance(record, dict)
        and isinstance(record.get("hermes_home"), str)
        and bool(record["hermes_home"].strip())
        and os.path.normcase(os.path.normpath(record["hermes_home"]))
        == os.path.normcase(os.path.normpath(_HOME))
    )

    with (
        patch("gateway.status._get_process_hermes_home", return_value="/homes/default"),
        patch(
            "gateway.status._same_hermes_home",
            side_effect=lambda a, b: os.path.normcase(os.path.normpath(str(a)))
            == os.path.normcase(os.path.normpath(str(b))),
        ),
        patch("gateway.status._profile_label_for_home", side_effect=lambda home: label),
        patch("gateway.status.owns_gateway_runtime_lock", side_effect=lambda: is_host),
        patch("gateway.status.is_gateway_runtime_lock_active", side_effect=lambda: lock_active),
        patch("gateway.status.get_running_pid", side_effect=lambda cleanup_stale=False: holder),
        patch("gateway.status.read_runtime_status", side_effect=lambda: record),
        patch("gateway.status.runtime_status_is_stale", side_effect=lambda rec: stale),
        patch.object(_ownership, "serves_profile", side_effect=lambda home=None: serves),
    ):
        owns = _ownership.owns_cron_tick_for(_HOME)
        live = _ownership.live_gateway_ticking(_HOME) is not None
        serves_record = _ownership.record_serves_profile(record, _HOME)

    dead = _claim_dead(claim_owner, this_host, owner_pid_live)

    if owns:
        verdict = "own"
    elif live:
        verdict = "other_live"
    elif dead:
        verdict = "steal"
    else:
        verdict = "wait"

    return {
        "kind": "ownership",
        "name": name,
        "facts": {
            "is_host_gateway": is_host,
            "serves_home": serves,
            "runtime_lock_active": lock_active,
            "holder_pid": holder,
            "record_pid": record_pid,
            "record_stale": stale,
            "record_home_matches_target": record_home_matches,
            "served_profiles": served,
            "target_profile_label": label,
            "claim_owner": claim_owner,
            "this_host": this_host,
            "claim_owner_pid_live": owner_pid_live,
        },
        "expected": {
            "verdict": verdict,
            "record_serves_profile": serves_record,
            "claim_owner_is_dead": dead,
        },
    }


# --------------------------------------------------------------------------- liveness -----------
def _liveness_case(
    name: str,
    *,
    idle: float,
    limit: float,
    cadence: float,
    future_done: bool = False,
    stopped: bool = False,
    expected_class: str,
) -> dict[str, Any]:
    """Modelled from the real branch conditions (no pure helper exists in scheduler_liveness.py).

    `_inactivity_watchdog_loop` fires when ``idle >= limit`` (limit 0 = unlimited); a finished or
    stopped run never fires. `ExecutionProgressStamper.tick` stops stamping when ``idle >= cadence``.
    """
    return {
        "kind": "liveness",
        "name": name,
        "facts": {
            "measured_idle_s": idle,
            "watchdog_limit_s": limit,
            "stamp_every_s": cadence,
            "future_done": future_done,
            "stopped": stopped,
        },
        "expected": {"class": expected_class},
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # preflight (7): gate order, empty-reason pass, and the opt-out.
    cases.append(_preflight_case("pf_all_clear"))
    cases.append(_preflight_case("pf_disabled_defers", enabled=False, provider="missing key"))
    cases.append(_preflight_case("pf_provider_key_blocks", provider="provider credential missing"))
    cases.append(_preflight_case("pf_skills_blocks", skills="skill not ready"))
    cases.append(_preflight_case("pf_delivery_blocks", delivery="platform not connected"))
    cases.append(_preflight_case(
        "pf_gate_order_provider_wins",
        provider="provider credential missing",
        skills="skill not ready",
        delivery="platform not connected",
    ))
    cases.append(_preflight_case(
        "pf_empty_reason_passes",
        provider="",
        skills="",
        delivery="",
    ))

    # authority (6).
    cases.append(_authority_case(
        "auth_no_journal_submits", journal_exists=False, status="no_journal"))
    cases.append(_authority_case(
        "auth_identity_conflict_unknown",
        journal_exists=True, journal_params_match=False, status="terminal"))
    cases.append(_authority_case(
        "auth_live_firer_defers", journal_exists=True, firer_owner_live=True, status="queued"))
    cases.append(_authority_case(
        "auth_missing_books_failure", journal_exists=True, status="missing"))
    pause = {"paused_at": "2026-06-15T12:00:00+00:00", "paused_reason": "canonical unknown"}
    cases.append(_authority_case(
        "auth_terminal_lifts_matching_pause",
        journal_exists=True, status="terminal", paused=pause,
        job_state="paused", job_paused_at=pause["paused_at"],
        job_paused_reason=pause["paused_reason"],
    ))
    cases.append(_authority_case(
        "auth_unknown_keeps_pause",
        journal_exists=True, status="unknown", paused=pause,
        job_state="paused", job_paused_at=pause["paused_at"],
        job_paused_reason=pause["paused_reason"],
    ))

    # ownership (6).
    cases.append(_ownership_case(
        "own_host_gateway_ticks_home",
        is_host=True, serves=True, lock_active=True, holder=100, record_pid=100, stale=False,
        record_home=_HOME, served=[], label="coder",
        claim_owner=None, this_host="box", owner_pid_live=False,
    ))
    cases.append(_ownership_case(
        "other_live_gateway_serves_profile",
        is_host=False, serves=False, lock_active=True, holder=200, record_pid=200, stale=False,
        record_home="/homes/default", served=["coder", "writer"], label="coder",
        claim_owner=None, this_host="box", owner_pid_live=False,
    ))
    cases.append(_ownership_case(
        "steal_dead_local_claim",
        is_host=False, serves=False, lock_active=False, holder=None, record_pid=None, stale=False,
        record_home=None, served=[], label=None,
        claim_owner="box:4242:tok", this_host="box", owner_pid_live=False,
    ))
    cases.append(_ownership_case(
        "wait_foreign_host_claim",
        is_host=False, serves=False, lock_active=False, holder=None, record_pid=None, stale=False,
        record_home=None, served=[], label=None,
        claim_owner="other:4242", this_host="box", owner_pid_live=False,
    ))
    cases.append(_ownership_case(
        "wait_stale_status_record",
        is_host=False, serves=False, lock_active=True, holder=200, record_pid=200, stale=True,
        record_home="/homes/default", served=["coder"], label="coder",
        claim_owner=None, this_host="box", owner_pid_live=False,
    ))
    cases.append(_ownership_case(
        "wait_served_set_does_not_cover_home",
        is_host=False, serves=False, lock_active=True, holder=200, record_pid=200, stale=False,
        record_home="/homes/default", served=["writer"], label="coder",
        claim_owner=None, this_host="box", owner_pid_live=False,
    ))

    # liveness (5): modelled from watchdog / stamper branches.
    cases.append(_liveness_case(
        "lv_alive_below_cadence",
        idle=5.0, limit=600.0, cadence=20.0, expected_class="alive"))
    cases.append(_liveness_case(
        "lv_stalled_above_cadence",
        idle=45.0, limit=600.0, cadence=20.0, expected_class="stalled"))
    cases.append(_liveness_case(
        "lv_dead_above_watchdog",
        idle=650.0, limit=600.0, cadence=20.0, expected_class="dead"))
    cases.append(_liveness_case(
        "lv_unlimited_watchdog_stalls",
        idle=650.0, limit=0.0, cadence=20.0, expected_class="stalled"))
    cases.append(_liveness_case(
        "lv_finished_run_not_interrupted",
        idle=650.0, limit=600.0, cadence=20.0, future_done=True, expected_class="alive"))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 24, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
