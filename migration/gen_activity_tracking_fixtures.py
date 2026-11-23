"""Record deterministic activity/inactivity decisions from the pinned Python sources.

F4 port of the CPU-bound, no-I/O activity-tracking decision layer. The REAL Python
helpers used here (with source citations):

* ``agent/session_activity.py`` — ``bound_activity_description`` (:60-63),
  ``normalize_activity_provenance`` (:66-73), ``is_terminal_compression_provenance``
  (:55-57), ``build_activity_snapshot`` (:97-118) and the constants
  ``ACTIVITY_DESCRIPTION_MAX`` (:15), ``SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS``
  (:21), ``ActivityProvenance`` (:24-34). These are imported directly and *executed*
  on injected literals; ``build_activity_snapshot`` is pure once ``now`` is injected.
* ``agent/activity_tracking.py`` — ``ActivityTrackingMixin._touch_activity`` (:41-89),
  ``_persist_session_activity_if_due`` (:91-130) and
  ``_reset_activity_labels_after_turn`` (:132-154). Their pure decision slices are
  inlined below with the same rules: generation bump, description/provenance binding,
  terminal-compression persist bypass, the 60 s heartbeat cadence (including the
  ``0.0`` never-persisted sentinel) and the post-turn label reset. The real methods own
  clocks, locks, DB writes, environment reads and callbacks, so only their value
  decisions are reproduced — no API is invented.

There is no Python helper literally named ``persist_due``, ``activity_verdict``,
``touch_outcome`` or ``labels_after_turn``: each is an inlined pure slice of a real
method above. Every input is a literal injected fact — no real user home, config file,
network, clock, monotonic clock, thread, event, lock, DB, agent or LLM call. The Rust
replay is ``rust/hermes_core/tests/activity_tracking_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_activity_tracking_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.session_activity import (  # noqa: E402 — real, pinned source
    ACTIVITY_DESCRIPTION_MAX,
    SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS,
    ActivityProvenance,
    bound_activity_description as real_bound_description,
    build_activity_snapshot as real_build_snapshot,
    is_terminal_compression_provenance as real_is_terminal,
    normalize_activity_provenance as real_normalize,
)

OUT = _REPO / "migration" / "fixtures" / "activity_tracking.json"

_ELLIPSIS = "\u2026"
VERDICTS = {"no_session", "rate_limited", "persist", "force_persist"}


# ---- inlined pure decision slices of real methods --------------------------


def persist_due(last_mono: float, now_mono: float) -> bool:
    """Cadence decision of ``_persist_session_activity_if_due`` (:110-115).

    ``0.0`` is the never-persisted/reset sentinel and always writes through. A clock
    regression (negative delta) is inside the window, so it is rate-limited.
    """
    return not (
        bool(last_mono)
        and (now_mono - last_mono) < SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS
    )


def activity_verdict(f: dict) -> str:
    """Compose the real heartbeat decisions (:99-116 and :83-89)."""
    if not f["session_id_present"] or not f["session_db_present"]:
        return "no_session"
    if f["force_persist"] or real_is_terminal(f["provenance"]):
        return "force_persist"
    return "persist" if persist_due(f["last_persist_mono"], f["now_mono"]) else "rate_limited"


def writes_durable(verdict: str) -> bool:
    return verdict in ("persist", "force_persist")


def resets_window(verdict: str) -> bool:
    return verdict == "force_persist"


def touch_outcome(f: dict) -> dict:
    """Pure write slice of ``_touch_activity`` (:63-73, :83-89)."""
    return {
        "generation": f["generation"] + 1,
        "activity_ts": f["now"],
        "description": real_bound_description(f["description"]),
        "provenance": real_normalize(f["provenance"]).value,
        "abort_claim_cleared": True,  # :73 sets _turn_liveness_abort_claim = None
        "verdict": activity_verdict(f),
    }


def labels_after_turn(f: dict) -> dict:
    """Pure label slice of ``_reset_activity_labels_after_turn`` (:140-151)."""
    return {
        "description": "",
        "provenance": ActivityProvenance.UNKNOWN.value,
        "activity_ts_kept": True,  # :135-136 keeps _last_activity_ts
        "durable_clear_needed": bool(f["session_id_present"] and f["session_db_present"]),
    }


# ---- deterministic case construction --------------------------------------


def facts(
    generation: int = 1,
    *,
    description: str | None = "working",
    provenance: str | None = None,
    force_persist: bool = False,
    session_id_present: bool = True,
    session_db_present: bool = True,
    last_persist_mono: float = 0.0,
    now_mono: float = 1000.0,
    now: float = 1000.0,
    last_activity_at: float | None = 997.0,
) -> dict:
    return {
        "generation": generation,
        "description": description,
        "provenance": provenance,
        "force_persist": force_persist,
        "session_id_present": session_id_present,
        "session_db_present": session_db_present,
        "last_persist_mono": last_persist_mono,
        "now_mono": now_mono,
        "now": now,
        "last_activity_at": last_activity_at,
    }


CASES = [
    # 1-2. Eligibility wins over every other decision (:99-100).
    {"name": "no_session_id", "facts": facts(session_id_present=False, last_persist_mono=940.0, now_mono=1000.0)},
    {"name": "no_session_db", "facts": facts(session_db_present=False, force_persist=True)},
    # 3. Never-persisted sentinel 0.0 writes through even with a tiny absolute clock.
    {"name": "never_persisted_sentinel", "facts": facts(last_persist_mono=0.0, now_mono=5.0)},
    # 4-6. The 60 s strict-`<` cadence boundary.
    {"name": "inside_cadence_rate_limited", "facts": facts(last_persist_mono=9940.0, now_mono=9990.0)},
    {"name": "exact_cadence_writes", "facts": facts(last_persist_mono=9940.0, now_mono=10000.0)},
    {"name": "past_cadence_writes", "facts": facts(last_persist_mono=9940.0, now_mono=10001.5)},
    # 7. A monotonic-clock regression is still inside the window.
    {"name": "mono_clock_regression_rate_limited", "facts": facts(last_persist_mono=1200.0, now_mono=1000.0)},
    # 8. Explicit force_persist bypasses a hot window and resets it.
    {"name": "force_persist_bypasses_window", "facts": facts(force_persist=True, last_persist_mono=999.0, now_mono=1000.0)},
    # 9-11. Every terminal compression provenance bypasses the window.
    {"name": "terminal_compression_timeout", "facts": facts(provenance="agent.compression_timeout", last_persist_mono=999.0, now_mono=1000.0)},
    {"name": "terminal_compression_cooldown", "facts": facts(provenance="agent.compression_cooldown", last_persist_mono=999.0, now_mono=1000.0)},
    {"name": "terminal_compression_turnhold", "facts": facts(provenance="agent.compression_turnhold", last_persist_mono=999.0, now_mono=1000.0)},
    # 12. The ordinary compression heartbeat is NOT terminal: it stays rate-limited.
    {"name": "non_terminal_compression_rate_limited", "facts": facts(provenance="agent.compression", last_persist_mono=999.0, now_mono=1000.0)},
    # 13-15. Provenance normalization: unset / bogus -> unknown; whitespace trims to a known value.
    {"name": "provenance_unset_is_unknown", "facts": facts(provenance=None)},
    {"name": "provenance_bogus_is_unknown", "facts": facts(provenance="not.a.provenance")},
    {"name": "provenance_whitespace_normalized", "facts": facts(provenance="  agent.compression  ")},
    # 16-18. Description binding: 121 chars truncate, 120 are unchanged, whitespace strips.
    {"name": "description_truncated", "facts": facts(description="x" * 121)},
    {"name": "description_at_limit", "facts": facts(description="x" * ACTIVITY_DESCRIPTION_MAX)},
    {"name": "description_stripped", "facts": facts(description="   padded label   ")},
    # 19. Unicode truncation counts code points, not UTF-8 bytes.
    {"name": "description_unicode_truncated", "facts": facts(description="\u00e9" * 121)},
    # 20-21. Snapshot idle derivation with and without a last-activity stamp.
    {"name": "snapshot_with_activity", "facts": facts(now=1000.0, last_activity_at=997.0)},
    {"name": "snapshot_without_activity", "facts": facts(now=1000.0, last_activity_at=None, description=None)},
    # 22. A clock regression in the snapshot is reported as a negative delta (no clamp there).
    {"name": "snapshot_clock_regression", "facts": facts(now=100.0, last_activity_at=997.5)},
    # 23-24. Post-turn label reset with and without a durable store.
    {"name": "labels_reset_with_session", "facts": facts(session_id_present=True, session_db_present=True)},
    {"name": "labels_reset_without_session", "facts": facts(session_id_present=False, session_db_present=True)},
]


def _expected(f: dict) -> dict:
    verdict = activity_verdict(f)
    return {
        "bound_description": real_bound_description(f["description"]),
        "normalized_provenance": real_normalize(f["provenance"]).value,
        "terminal_compression": real_is_terminal(f["provenance"]),
        "next_generation": f["generation"] + 1,
        "touch": touch_outcome(f),
        "verdict": verdict,
        "writes_durable": writes_durable(verdict),
        "resets_window": resets_window(verdict),
        "snapshot": real_build_snapshot(
            last_activity_at=f["last_activity_at"],
            last_activity_description=f["description"],
            last_activity_provenance=f["provenance"],
            now=f["now"],
        ),
        "labels_after_turn": labels_after_turn(f),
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
