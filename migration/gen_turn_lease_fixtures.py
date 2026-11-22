"""Record deterministic session turn-lease **pure decisions** from the pinned Python.

The plan names ``agent/turn_lease.py``; that module does not exist. The real sources of
the session turn lease are:

* ``persistence/sqlite/authority/coordination.py`` — ``try_acquire_turn_lease`` /
  ``refresh_turn_lease`` / ``release_turn_lease`` / ``turn_lease_expires_at`` and the
  ``_claim_lease_row`` single-transaction claim (DELETE stale, INSERT OR IGNORE, confirm
  owner). The ``stale`` predicate is ``float(e) <= now or holder_process_is_dead(h)``.
* ``persistence/authority/coordination.py`` — ``TURN_LEASE_SWEEP_GRACE_SECONDS`` and the
  ``acquire_turn_lease_waiting`` deadline arithmetic (imported constants below).
* ``agent/turn_facade_lease.py`` — ``admit_durable_turn_lease`` (empty id/holder fails
  closed), the ``DurableTurnLease`` refresh authority math, and the TTL / wait / patience /
  margin constants (imported directly below).
* ``process_identity.py::holder_process_is_dead`` — reads the process table / environment,
  so its result is injected as ``row_owner_dead`` instead of being recomputed here.

The genuinely pure helpers and constants are imported from the pinned modules. The three
decision mirrors below follow the cited source lines verbatim, with every external fact
supplied by the case's ``input``. No clock, env var, DB, file, socket or network read.

Run with the pinned test python:
    <test python> migration/gen_turn_lease_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "turn_lease.json"

# Real constants from the pinned Python production modules (no clock/DB/env read at import).
from agent.turn_facade_lease import (  # noqa: E402
    LEASE_TTL_SECONDS,
    LEASE_WAIT_SECONDS,
    _REFRESH_EXPIRY_MARGIN_S as REFRESH_EXPIRY_MARGIN_S,
    _REFRESH_WRITE_PATIENCE_S as REFRESH_WRITE_PATIENCE_S,
)
from persistence.authority.coordination import (  # noqa: E402
    TURN_LEASE_SWEEP_GRACE_SECONDS,
)

_TTL_FLOOR_S = 0.1
_VERDICTS = ("acquire", "renew", "release", "stale", "conflict")
_OPERATIONS = ("acquire", "renew", "release")


def _lease_timeout_ms(config: dict) -> int:
    """`max(0.1, float(ttl_seconds))` from `try_acquire_turn_lease` /
    `refresh_turn_lease` (sqlite/authority/coordination.py), in whole milliseconds."""
    return int(max(_TTL_FLOOR_S, float(config["ttl_seconds"])) * 1000.0)


def _is_lease_expired(f: dict) -> bool:
    """The `stale(holder, expires_at)` predicate passed to `_claim_lease_row`:
    `float(e) <= now or holder_process_is_dead(h)` (coordination.py:273). A missing row
    has nothing to reclaim. `holder_process_is_dead` is injected as `row_owner_dead`."""
    if f["expiry_ms"] is None:
        return False
    return f["expiry_ms"] <= f["now_ms"] or f["row_owner_dead"]


def _lease_verdict(f: dict) -> str:
    """The three turn-lease verbs of `CoordinationRepository`, in source order:
    empty id/holder fails closed; `_claim_lease_row` reclaim + INSERT OR IGNORE + owner
    confirmation; holder-qualified UPDATE (`rowcount > 0`); holder-qualified DELETE."""
    if not f["lease_id"] or not f["owner"]:
        return "conflict"
    op = f["operation"]
    if op == "acquire":
        if f["expiry_ms"] is None:
            return "acquire"  # INSERT OR IGNORE inserts ours; owner read confirms it
        if _is_lease_expired(f):
            return "stale"  # stale row is deleted, then ours is inserted
        if f["row_owner"] == f["owner"]:
            return "acquire"  # our own live row: INSERT OR IGNORE no-ops
        return "conflict"  # another live holder owns the row
    if op == "renew":
        return "renew" if f["row_owner"] == f["owner"] else "conflict"
    if op == "release":
        return "release"
    raise AssertionError(f"unknown lease operation {op}")


def _facts(**overrides) -> dict:
    """A complete injected-fact bundle; cases override only what they exercise."""
    base = {
        "operation": "acquire",
        "lease_id": "sess-conversation-root",
        "owner": "pid=101:turn=t-1",
        "expiry_ms": None,
        "now_ms": 1_000_000,
        "row_owner": None,
        "row_owner_dead": False,
        "config_timeout_ms": _lease_timeout_ms({"ttl_seconds": LEASE_TTL_SECONDS}),
    }
    base.update(overrides)
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict, expected) -> None:
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── TTL clamp (4) ─────────────────────────────────────────────────────────
    for name, ttl in (
        ("timeout_default_ttl", 300.0),
        ("timeout_short_ttl", 60.0),
        ("timeout_floor_from_zero", 0.0),
        ("timeout_floor_from_negative", -5.0),
    ):
        config = {"ttl_seconds": ttl}
        add("timeout", name, config, _lease_timeout_ms(config))

    # ── stale predicate (5) ───────────────────────────────────────────────────
    for name, facts in (
        ("expired_before_now", _facts(expiry_ms=999_000)),
        ("expired_at_boundary", _facts(expiry_ms=1_000_000)),
        ("expired_after_now", _facts(expiry_ms=1_000_001)),
        ("expired_no_row", _facts()),
        ("expired_dead_holder", _facts(expiry_ms=2_000_000, row_owner_dead=True)),
    ):
        add("expired", name, facts, _is_lease_expired(facts))

    # ── acquire verdicts (7) ──────────────────────────────────────────────────
    acquire_cases = (
        ("acquire_empty_lease_id", _facts(lease_id="")),
        ("acquire_empty_owner", _facts(owner="")),
        ("acquire_no_row", _facts()),
        (
            "acquire_other_live_holder",
            _facts(expiry_ms=2_000_000, row_owner="pid=202:turn=t-0"),
        ),
        (
            "acquire_other_expired_row",
            _facts(expiry_ms=999_000, row_owner="pid=202:turn=t-0"),
        ),
        (
            "acquire_other_dead_holder",
            _facts(expiry_ms=2_000_000, row_owner="pid=202:turn=t-0", row_owner_dead=True),
        ),
        (
            "acquire_same_holder_live",
            _facts(expiry_ms=2_000_000, row_owner="pid=101:turn=t-1"),
        ),
    )
    for name, facts in acquire_cases:
        add("verdict", name, facts, _lease_verdict(facts))

    # ── renew verdicts (5) ────────────────────────────────────────────────────
    renew_cases = (
        (
            "renew_own_row",
            _facts(operation="renew", expiry_ms=2_000_000, row_owner="pid=101:turn=t-1"),
        ),
        (
            "renew_own_expired_row",
            _facts(operation="renew", expiry_ms=999_000, row_owner="pid=101:turn=t-1"),
        ),
        (
            "renew_other_holder",
            _facts(operation="renew", expiry_ms=2_000_000, row_owner="pid=202:turn=t-0"),
        ),
        ("renew_no_row", _facts(operation="renew")),
        ("renew_empty_owner", _facts(operation="renew", owner="")),
    )
    for name, facts in renew_cases:
        add("verdict", name, facts, _lease_verdict(facts))

    # ── release verdicts (3) ──────────────────────────────────────────────────
    release_cases = (
        (
            "release_own_row",
            _facts(operation="release", expiry_ms=2_000_000, row_owner="pid=101:turn=t-1"),
        ),
        ("release_no_row", _facts(operation="release")),
        ("release_empty_lease_id", _facts(operation="release", lease_id="")),
    )
    for name, facts in release_cases:
        add("verdict", name, facts, _lease_verdict(facts))

    return cases


def _build() -> dict:
    return {
        "schema": {
            "constants_seconds": {
                "lease_ttl": LEASE_TTL_SECONDS,
                "lease_wait": LEASE_WAIT_SECONDS,
                "refresh_write_patience": REFRESH_WRITE_PATIENCE_S,
                "refresh_expiry_margin": REFRESH_EXPIRY_MARGIN_S,
                "turn_lease_sweep_grace": TURN_LEASE_SWEEP_GRACE_SECONDS,
                "ttl_floor": _TTL_FLOOR_S,
            },
            "verdicts": list(_VERDICTS),
            "operations": list(_OPERATIONS),
            "note": (
                "All facts injected (now_ms, row expiry/owner, PID liveness, TTL). "
                "Pure mirrors of pinned Python; no clock/env/DB/fs read."
            ),
        },
        "cases": _cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
