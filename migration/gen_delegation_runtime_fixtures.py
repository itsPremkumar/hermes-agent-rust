"""Record deterministic delegation async-lifecycle **pure state-machine** outputs.

This module is the pinned Python reference for the F4 delegation runtime port. It contains
only pure helpers: every external fact (the clock, the child set, capacity, task completions)
is an injected argument; nothing spawns a child process, reads an env var, opens a socket or
touches the user's ``~/.hermes``. No hermes module needs to be imported, so recording has no
side effects at all.

The helpers are faithful, input-injected mirrors of these pinned Python facts:

* ``tools/delegate_tool_dispatch.py::_units_of`` — a background call is partitioned into
  completion units; tasks sharing a non-empty ``group`` join into ONE unit, ungrouped tasks
  each report alone, and first-appearance order is preserved. With
  ``delegation.independent_completions`` off the whole call is one unit.
* ``tools/async_delegation.py::_dispatch_admitted`` — capacity is the count of DISTINCT
  active ``slot_key``s; a unit whose slot is already active is admitted even when the pool is
  full (units of one call queue behind the first unit's slot); at capacity a NEW slot is
  rejected, never queued. Active slots are reported sorted for determinism.
* ``tools/process_registry.py`` — ``HEARTBEAT_MIN_SECONDS = 60`` floors the interval; a due
  tick re-anchors ``last`` and fires only when there is new output (a quiet tick is skipped).
* ``tools/AGENTS.md`` § Delegation — stop fan-out: a turn stop reaches only attached
  ``_active_children``; detached background units survive it on purpose. Only an explicit
  ``/stop`` (or session close/reset) ends them.

Run with the pinned test python:
    <test python> migration/gen_delegation_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "delegation_runtime.json"

# tools/process_registry.py::HEARTBEAT_MIN_SECONDS (60s), expressed in ms for the port.
HEARTBEAT_MIN_MS = 60_000

# A grouped unit reports once with the worst status of its members (a failed/interrupted
# child must not be hidden behind a completed sibling). Deterministic precedence.
_STATUS_PRECEDENCE = ("interrupted", "failed", "completed")


def _merge_status(statuses: list[str]) -> str:
    for status in _STATUS_PRECEDENCE:
        if status in statuses:
            return status
    return statuses[0] if statuses else "completed"


def _merge_summary(summaries: list[str]) -> str:
    return "\n".join(summary for summary in summaries if summary)


def _units_of(facts: list[dict], independent_completions: bool) -> list[dict]:
    """Partition completion facts into units, mirroring ``_units_of``.

    Each fact is ``{call_id, task_index, group, status, summary}``. Group keys are scoped by
    call id so two calls using the same ``group`` label do not merge. Members are ordered by
    task_index before status/summary aggregation, so the result is deterministic regardless
    of input order.
    """
    members: dict[tuple, list[dict]] = {}
    for fact in facts:
        group = fact["group"]
        if independent_completions:
            key = (
                ("g", fact["call_id"], str(group))
                if group not in (None, "")
                else ("i", fact["call_id"], fact["task_index"])
            )
        else:
            key = ("c", fact["call_id"], "")
        members.setdefault(key, []).append(fact)

    units: list[dict] = []
    for key, bucket in members.items():
        ordered = sorted(bucket, key=lambda item: item["task_index"])
        units.append(
            {
                "call_id": ordered[0]["call_id"],
                "group": key[1] if key[0] == "g" else None,
                "status": _merge_status([item["status"] for item in ordered]),
                "summary": _merge_summary([item["summary"] for item in ordered]),
                "task_indexes": [item["task_index"] for item in ordered],
            }
        )
    return units


def _slot_allocator(max_concurrent: int, ops: list[dict]) -> dict:
    """Replay slot acquire/release operations against ``max_concurrent`` capacity."""
    active: set[str] = set()
    decisions: list[dict] = []
    for op in ops:
        slot = op["slot"]
        if op["op"] == "acquire":
            if slot in active:
                decision = "shared"
            elif len(active) < max_concurrent:
                active.add(slot)
                decision = "accepted"
            else:
                decision = "rejected"
        else:
            decision = "released" if slot in active else "absent"
            active.discard(slot)
        decisions.append(
            {"unit": op.get("unit"), "slot": slot, "decision": decision, "active": sorted(active)}
        )
    return {"active": sorted(active), "decisions": decisions}


def _heartbeat_state(
    last_ms: int = 0,
    total_output: int = 0,
    total_at_last: int = 0,
    seq: int = 0,
    status: str = "active",
) -> dict:
    return {
        "last_ms": last_ms,
        "total_output": total_output,
        "total_at_last": total_at_last,
        "seq": seq,
        "status": status,
    }


def _heartbeat_tick(state: dict, now_ms: int, interval_ms: int) -> dict:
    """Pure due/emit decision. Returns the new state plus ``fired`` and ``seq``.

    The interval is floored at ``HEARTBEAT_MIN_MS``. A due, active state re-anchors ``last``
    (even on a quiet tick); ``seq`` advances and ``fired`` is true only when new output exists.
    """
    effective = max(int(interval_ms), HEARTBEAT_MIN_MS)
    if state["status"] != "active" or now_ms - state["last_ms"] < effective:
        return {"state": dict(state), "fired": False, "seq": state["seq"]}

    delta = state["total_output"] - state["total_at_last"]
    new_state = {
        "last_ms": now_ms,
        "total_output": state["total_output"],
        "total_at_last": state["total_output"],
        "seq": state["seq"] + (1 if delta > 0 else 0),
        "status": state["status"],
    }
    return {"state": new_state, "fired": delta > 0, "seq": new_state["seq"]}


def _run_heartbeat(initial: dict, interval_ms: int, ticks: list[dict]) -> list[dict]:
    state = dict(initial)
    results: list[dict] = []
    for tick in ticks:
        state["total_output"] = tick["total_output"]
        if "status" in tick:
            state["status"] = tick["status"]
        outcome = _heartbeat_tick(state, tick["now_ms"], interval_ms)
        state = outcome["state"]
        results.append(
            {
                "now_ms": tick["now_ms"],
                "fired": outcome["fired"],
                "seq": outcome["seq"],
                "state": dict(state),
            }
        )
    return results


def _stop_fanout(children: list[dict], explicit_stop: bool) -> dict:
    """A turn stop touches only attached children; explicit /stop ends detached units too."""
    stopped: list[str] = []
    survived: list[str] = []
    for child in children:
        if child["detached"] and not explicit_stop:
            survived.append(child["id"])
        else:
            stopped.append(child["id"])
    return {
        "stopped": stopped,
        "survived": survived,
        "ended_background": explicit_stop and any(child["detached"] for child in children),
    }


def _fact(call_id: str, index: int, group: str | None, status: str, summary: str) -> dict:
    return {
        "call_id": call_id,
        "task_index": index,
        "group": group,
        "status": status,
        "summary": summary,
    }


def _child(child_id: str, detached: bool) -> dict:
    return {"id": child_id, "detached": detached}


def _cases() -> list[dict]:
    """The 18 deterministic replay cases, computed from the helpers above."""
    cases: list[dict] = []

    def units_of_case(name: str, facts: list[dict], independent: bool) -> None:
        cases.append(
            {
                "kind": "units_of",
                "name": name,
                "input": {"facts": facts, "independent_completions": independent},
                "expected": _units_of(facts, independent),
            }
        )

    def slot_case(name: str, max_concurrent: int, ops: list[dict]) -> None:
        cases.append(
            {
                "kind": "slot",
                "name": name,
                "input": {"max_concurrent": max_concurrent, "ops": ops},
                "expected": _slot_allocator(max_concurrent, ops),
            }
        )

    def hb_case(name: str, initial: dict, interval_ms: int, ticks: list[dict]) -> None:
        cases.append(
            {
                "kind": "heartbeat",
                "name": name,
                "input": {"initial": initial, "interval_ms": interval_ms, "ticks": ticks},
                "expected": _run_heartbeat(initial, interval_ms, ticks),
            }
        )

    def stop_case(name: str, children: list[dict], explicit: bool) -> None:
        cases.append(
            {
                "kind": "stop",
                "name": name,
                "input": {"children": children, "explicit_stop": explicit},
                "expected": _stop_fanout(children, explicit),
            }
        )

    # ── units_of (7) ──────────────────────────────────────────────────────────
    units_of_case(
        "units_off_single_call",
        [
            _fact("c1", 0, None, "completed", "alpha"),
            _fact("c1", 1, None, "completed", "beta"),
            _fact("c1", 2, None, "completed", "gamma"),
        ],
        False,
    )
    units_of_case(
        "units_off_two_calls",
        [
            _fact("c1", 0, "g1", "completed", "a"),
            _fact("c1", 1, None, "completed", "b"),
            _fact("c2", 0, None, "completed", "c"),
        ],
        False,
    )
    units_of_case(
        "units_on_ungrouped_each_alone",
        [
            _fact("c1", 0, None, "completed", "a"),
            _fact("c1", 1, None, "failed", "b"),
            _fact("c1", 2, None, "completed", "c"),
        ],
        True,
    )
    units_of_case(
        "units_on_shared_group_joins",
        [
            _fact("c1", 0, "g1", "completed", "a"),
            _fact("c1", 1, None, "completed", "b"),
            _fact("c1", 2, "g1", "completed", "c"),
        ],
        True,
    )
    units_of_case(
        "units_on_multi_group_first_appearance",
        [
            _fact("c1", 0, "g1", "completed", "a"),
            _fact("c1", 1, "g2", "completed", "b"),
            _fact("c1", 2, "g1", "completed", "c"),
        ],
        True,
    )
    units_of_case(
        "units_on_group_scoped_per_call",
        [
            _fact("c1", 0, "g1", "completed", "a"),
            _fact("c2", 0, "g1", "completed", "b"),
        ],
        True,
    )
    units_of_case(
        "units_on_status_merge_worst_wins",
        [
            _fact("c1", 0, "g1", "completed", "first"),
            _fact("c1", 1, "g1", "failed", "second"),
            _fact("c1", 2, "g1", "completed", "third"),
        ],
        True,
    )

    # ── slot allocator (5) ────────────────────────────────────────────────────
    slot_case(
        "slot_within_capacity",
        2,
        [
            {"op": "acquire", "unit": "u1", "slot": "s1"},
            {"op": "acquire", "unit": "u2", "slot": "s2"},
        ],
    )
    slot_case(
        "slot_over_capacity_rejected",
        1,
        [
            {"op": "acquire", "unit": "u1", "slot": "s1"},
            {"op": "acquire", "unit": "u2", "slot": "s2"},
        ],
    )
    slot_case(
        "slot_shared_when_full",
        1,
        [
            {"op": "acquire", "unit": "u1", "slot": "s1"},
            {"op": "acquire", "unit": "u2", "slot": "s1"},
            {"op": "acquire", "unit": "u3", "slot": "s2"},
        ],
    )
    slot_case(
        "slot_release_then_reacquire",
        1,
        [
            {"op": "acquire", "unit": "u1", "slot": "s1"},
            {"op": "release", "unit": "u1", "slot": "s1"},
            {"op": "acquire", "unit": "u2", "slot": "s2"},
        ],
    )
    slot_case(
        "slot_release_absent",
        2,
        [{"op": "release", "unit": "u1", "slot": "s9"}],
    )

    # ── heartbeat (3) ─────────────────────────────────────────────────────────
    hb_case(
        "hb_floor_quiet_tick_skip",
        _heartbeat_state(last_ms=0, seq=0),
        10,  # below the 60s floor
        [
            {"now_ms": 59_000, "total_output": 5},  # not due (floor to 60s)
            {"now_ms": 60_000, "total_output": 8},  # due, new output -> fire
            {"now_ms": 120_000, "total_output": 8},  # due, no new output -> skipped
        ],
    )
    hb_case(
        "hb_exact_boundary_fires",
        _heartbeat_state(last_ms=0, seq=4),
        60_000,
        [{"now_ms": 60_000, "total_output": 3}],
    )
    hb_case(
        "hb_paused_never_fires",
        _heartbeat_state(last_ms=0, status="paused"),
        60_000,
        [{"now_ms": 600_000, "total_output": 99}],
    )

    # ── stop fan-out (3) ──────────────────────────────────────────────────────
    stop_case(
        "stop_turn_reaches_only_active",
        [_child("a", False), _child("bg", True)],
        False,
    )
    stop_case(
        "stop_explicit_ends_background",
        [_child("a", False), _child("bg", True)],
        True,
    )
    stop_case(
        "stop_turn_all_detached_survive",
        [_child("bg1", True), _child("bg2", True)],
        False,
    )

    return cases


def _build() -> dict:
    return {
        "schema": {
            "heartbeat_min_ms": HEARTBEAT_MIN_MS,
            "status_precedence": list(_STATUS_PRECEDENCE),
            "note": "All facts injected; no clock/env/process reads. Pure Python mirrors.",
        },
        "cases": _cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
