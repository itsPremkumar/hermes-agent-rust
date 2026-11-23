"""Record deterministic F8 session-retention **pure decisions** from the pinned Python.

The root-level ``session_retention.py`` verbs are side-effectful (hook dispatch,
filesystem, store reads/writes, VACUUM), so this generator records the *pure decision
cores* over injected facts, exactly as written at the cited source lines:

* ``_seconds_since`` (lines 162-167) — the ONE genuinely pure helper in the module.
  It is imported and CALLED here for every age case (not re-implemented).
* ``emit_session_deleted`` lines 32, 43-45 — id filter/dedupe/sort and payload primary.
* ``archive_sessions`` line 121 — the ``archived`` tri-state / lineage-tips rewrite.
* ``run_auto_archive`` lines 133-140 — the ``last_auto_archive`` interval gate.
* ``run_auto_prune_and_vacuum`` lines 182-190, 200-224, 228-248 — the retention bound,
  lock/interval gates, VACUUM due check and holder/freelist branches. Its result-dict
  booleans are reproduced as the ``prune`` verdict record below.

``AUTO_VACUUM_MIN_FREELIST_RATIO`` (line 24) is read from the real module. No clock,
env, fs, DB, socket, thread, plugin dispatch or network read; every fact is injected.
The Rust replay lives in ``rust/hermes_backend/src/session_retention.rs`` and is
exercised by ``rust/hermes_backend/tests/session_retention_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from session_retention import AUTO_VACUUM_MIN_FREELIST_RATIO, _seconds_since

_OUT = Path(__file__).resolve().parent / "fixtures" / "session_retention.json"

_KINDS = (
    "seconds_since",
    "normalize_ids",
    "primary",
    "prune",
    "archive_throttle",
    "archive_criteria",
)
_VACUUM_DECISIONS = ("not_attempted", "blocked", "run", "low_ratio")


def _raw_secs(raw):
    """The parsed stamp handed to Rust: `_seconds_since`'s own `if raw` / float guard.

    Python's falsy values (``None``, ``0``, ``""``) and corrupt truthy values both
    collapse to ``None`` — exactly the cases where `_seconds_since` returns ``None``.
    """
    try:
        return float(raw) if raw else None
    except (TypeError, ValueError):
        return None


def _seconds_since_expected(f: dict):
    """The REAL pinned helper decides the expectation; parity with the parsed fact
    handed to Rust is asserted so the mirror cannot drift from the source."""
    now, raw = f["now"], f["raw"]
    expected = _seconds_since(now, raw)
    canonical = None if f["raw_secs"] is None else now - f["raw_secs"]
    assert expected == canonical, (f, expected, canonical)
    return expected


def _normalize_ids_expected(f: dict) -> list[str]:
    """`emit_session_deleted` line 32: `sorted({sid for sid in (ids or ())
    if isinstance(sid, str) and sid})`."""
    return sorted({sid for sid in (f["ids"] or ()) if isinstance(sid, str) and sid})


def _primary_expected(f: dict):
    """`emit_session_deleted` line 43: `primary if primary in ids else ids[0]`."""
    ids, primary = f["ids"], f["primary"]
    return primary if primary in ids else ids[0]


def _prune_expected(f: dict) -> dict:
    """Mirror of `run_auto_prune_and_vacuum`'s decision layers.

    Ages come from the REAL `_seconds_since`. The early returns at lines 182-204
    record `skipped=True`; only a surviving pass reaches the VACUUM branch (220-248).
    """
    skipped = {
        "skipped": True,
        "retention_valid": False,
        "throttle_elapsed": False,
        "vacuum_due": False,
        "vacuum": "not_attempted",
        "holders": f["vacuum_holders"],
    }
    days = f["retention_days"]
    if days is None or days < 0:  # lines 182-190
        return skipped
    if f["has_admin"] and not f["lock_acquired"]:  # lines 194-198
        return {**skipped, "retention_valid": True}

    since_prune = _seconds_since(f["now"], f["last_auto_prune"])
    throttle_elapsed = since_prune is None or since_prune >= f["min_interval_hours"] * 3600
    if not throttle_elapsed:  # lines 201-204
        return {**skipped, "retention_valid": True}

    since_vacuum = _seconds_since(f["now"], f["last_vacuum"])
    vacuum_due = since_vacuum is None or since_vacuum >= f["min_vacuum_interval_days"] * 86400

    if not f["has_admin"] or not f["vacuum"] or f["pruned"] <= 0 or not vacuum_due:
        vacuum = "not_attempted"
    elif f["vacuum_holders"] > 0:
        vacuum = "blocked"
    elif f["freelist_ratio"] is None or f["freelist_ratio"] > f["min_vacuum_freelist_ratio"]:
        vacuum = "run"
    else:
        vacuum = "low_ratio"
    return {
        "skipped": False,
        "retention_valid": True,
        "throttle_elapsed": True,
        "vacuum_due": vacuum_due,
        "vacuum": vacuum,
        "holders": f["vacuum_holders"],
    }


def _archive_throttle_expected(f: dict) -> bool:
    """`run_auto_archive` lines 133-140: `if last and now - last < hours * 3600:
    skipped`. Python parses `last = float(meta or 0.0)` with corrupt values -> 0.0."""
    last, now = f["last"], f["now"]
    return not last or now - last >= f["min_interval_hours"] * 3600


def _archive_criteria_expected(f: dict) -> dict:
    """`archive_sessions` line 121: `archived=False if criteria.archived is None else
    criteria.archived, lineage_tips_only=True`."""
    archived = f["archived"]
    return {
        "archived": False if archived is None else archived,
        "lineage_tips_only": True,
    }


_RECOMPUTE = {
    "seconds_since": _seconds_since_expected,
    "normalize_ids": _normalize_ids_expected,
    "primary": _primary_expected,
    "prune": _prune_expected,
    "archive_throttle": _archive_throttle_expected,
    "archive_criteria": _archive_criteria_expected,
}


def _prune_facts(**overrides) -> dict:
    """A complete injected-fact bundle for the prune verdict; cases override a few."""
    base = {
        "now": 1_000_000.0,
        "retention_days": 30.0,
        "has_admin": False,
        "lock_acquired": False,
        "last_auto_prune": None,
        "min_interval_hours": 24.0,
        "last_vacuum": None,
        "min_vacuum_interval_days": 30.0,
        "vacuum": False,
        "pruned": 0,
        "freelist_ratio": None,
        "min_vacuum_freelist_ratio": AUTO_VACUUM_MIN_FREELIST_RATIO,
        "vacuum_holders": 0,
    }
    base.update(overrides)
    return base


def _seconds_case(name: str, now: float, raw) -> dict:
    return {
        "kind": "seconds_since",
        "name": name,
        "input": {"now": now, "raw": raw, "raw_secs": _raw_secs(raw)},
        "expected": _seconds_since_expected({"now": now, "raw": raw, "raw_secs": _raw_secs(raw)}),
    }


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        cases.append(
            {"kind": kind, "name": name, "input": facts, "expected": _RECOMPUTE[kind](facts)}
        )

    # ── seconds_since: the real pure helper (5) ─────────────────────────────────────
    cases.append(_seconds_case("ss_unset", 1_000_000.0, None))
    cases.append(_seconds_case("ss_zero_falsy", 1_000_000.0, 0))
    cases.append(_seconds_case("ss_corrupt", 1_000_000.0, "not-a-number"))
    cases.append(_seconds_case("ss_numeric_string", 100.0, "250.0"))
    cases.append(_seconds_case("ss_int", 1_000.0, 40))

    # ── emit_session_deleted id decisions (5) ──────────────────────────────────────
    add("normalize_ids", "ni_mixed", {"ids": ["b", "a", "b", "", 7, None, "a", "c"]})
    add("normalize_ids", "ni_all_invalid", {"ids": ["", None, 5]})
    add("normalize_ids", "ni_single", {"ids": ["solo"]})
    add("primary", "pr_primary_present", {"ids": ["a", "b"], "primary": "b"})
    add("primary", "pr_primary_absent", {"ids": ["a", "b"], "primary": "z"})

    # ── run_auto_prune_and_vacuum verdict (10) ─────────────────────────────────────
    add("prune", "pv_retention_none", _prune_facts(retention_days=None))
    add("prune", "pv_retention_negative", _prune_facts(retention_days=-1.0))
    add("prune", "pv_retention_zero", _prune_facts(retention_days=0.0))
    add("prune", "pv_lock_busy", _prune_facts(has_admin=True, lock_acquired=False))
    add(
        "prune",
        "pv_throttle_active",
        _prune_facts(last_auto_prune=1_000_000.0 - 100.0),
    )
    add(
        "prune",
        "pv_vacuum_not_due",
        _prune_facts(
            has_admin=True,
            lock_acquired=True,
            vacuum=True,
            pruned=5,
            last_vacuum=1_000_000.0 - 86_400.0,
        ),
    )
    add(
        "prune",
        "pv_vacuum_blocked",
        _prune_facts(
            has_admin=True, lock_acquired=True, vacuum=True, pruned=5, vacuum_holders=2
        ),
    )
    add(
        "prune",
        "pv_vacuum_run_ratio",
        _prune_facts(
            has_admin=True, lock_acquired=True, vacuum=True, pruned=5, freelist_ratio=0.5
        ),
    )
    add(
        "prune",
        "pv_vacuum_run_unknown_ratio",
        _prune_facts(has_admin=True, lock_acquired=True, vacuum=True, pruned=5),
    )
    add(
        "prune",
        "pv_vacuum_low_ratio",
        _prune_facts(
            has_admin=True, lock_acquired=True, vacuum=True, pruned=5, freelist_ratio=0.1
        ),
    )

    # ── run_auto_archive interval gate (3) ─────────────────────────────────────────
    add(
        "archive_throttle",
        "at_never_ran",
        {"last": 0.0, "now": 1_000_000.0, "min_interval_hours": 24.0},
    )
    add(
        "archive_throttle",
        "at_within_interval",
        {"last": 999_900.0, "now": 1_000_000.0, "min_interval_hours": 24.0},
    )
    add(
        "archive_throttle",
        "at_at_boundary",
        {"last": 1_000_000.0 - 86_400.0, "now": 1_000_000.0, "min_interval_hours": 24.0},
    )

    # ── archive_sessions criteria rewrite (2) ──────────────────────────────────────
    add("archive_criteria", "ac_unset", {"archived": None})
    add("archive_criteria", "ac_explicit_true", {"archived": True})

    return cases


def _build() -> dict:
    return {
        "schema": {
            "kinds": list(_KINDS),
            "vacuum_decisions": list(_VACUUM_DECISIONS),
            "note": (
                "Pure retention/expiry/pruning decisions mirrored from the pinned "
                "session_retention.py over injected facts; ages use the real "
                "_seconds_since. No clock/env/fs/DB/socket/thread/plugin dispatch."
            ),
        },
        "cases": _cases(),
    }


def main() -> None:
    _OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
