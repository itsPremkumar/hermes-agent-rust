"""Record deterministic cron timezone / DST results from pinned Python helpers.

Pure calculations only, driven by **injected offset facts** — no timezone
database, no clock, no config, no scheduler tick. The Python oracle is a small
PEP 495 `tzinfo` built solely from ``(utc_ms, offset_after)`` transitions; it
reproduces the fold/gap handling of `cron.jobs.compute_next_run` and the
strictly-after guard there. The misfire verdicts come straight from the pinned
`cron.jobs._classify_dispatch_lateness`.

The Rust replay is `rust/hermes_backend/tests/cron_timezone_parity.rs`.

Run with the pinned test python:
  <test python> migration/gen_cron_timezone_fixtures.py
"""

from __future__ import annotations

import calendar
import json
import sys
from datetime import UTC, datetime, timedelta, tzinfo
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from cron.jobs import _classify_dispatch_lateness  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "cron_timezone.json"

# Injected transition facts (modern US rules), as literal wall/UTC instants.
# Spring 2026: 2026-03-08 07:00 UTC, EST(UTC-5) -> EDT(UTC-4).
# Fall 2026:   2026-11-01 06:00 UTC, EDT(UTC-4) -> EST(UTC-5).
SPRING_T = calendar.timegm(datetime(2026, 3, 8, 7, 0, 0).timetuple()) * 1000
FALL_T = calendar.timegm(datetime(2026, 11, 1, 6, 0, 0).timetuple()) * 1000
EST = -5 * 3600
EDT = -4 * 3600
IST = 5 * 3600 + 30 * 60


def naive_ms(wall_iso: str) -> int:
    """Wall-clock fields as-if-UTC milliseconds (never uses the host timezone)."""
    naive = datetime.fromisoformat(wall_iso)
    return calendar.timegm(naive.timetuple()) * 1000 + naive.microsecond // 1000


def ms(dt: datetime) -> int:
    return int(round(dt.timestamp() * 1000))


class InjectedZone(tzinfo):
    """A pure PEP 495 `tzinfo` defined ONLY by injected offset facts.

    ``base_offset`` is the offset before the first transition;
    ``transitions`` is an ascending sequence of ``(utc_ms, offset_after_seconds)``.
    """

    def __init__(self, base_offset: int, transitions: tuple[tuple[int, int], ...]) -> None:
        self.base_offset = int(base_offset)
        self.transitions = tuple(sorted(transitions))

    def _offset_at_utc(self, utc_ms: int) -> int:
        offset = self.base_offset
        for at, after in self.transitions:
            if at <= utc_ms:
                offset = after
            else:
                break
        return offset

    def _before_of(self, index: int) -> int:
        return self.transitions[index - 1][1] if index > 0 else self.base_offset

    def utcoffset(self, dt: datetime | None) -> timedelta:
        if dt is None:
            return timedelta(seconds=self.base_offset)
        fold = dt.fold or 0
        wall_ms = calendar.timegm(dt.replace(tzinfo=None).timetuple()) * 1000
        valid: list[int] = []
        for offset in [self.base_offset, *(after for _, after in self.transitions)]:
            if offset in valid:
                continue
            utc_ms = wall_ms - offset * 1000
            if self._offset_at_utc(utc_ms) == offset:
                valid.append(offset)
        if len(valid) == 1:
            return timedelta(seconds=valid[0])
        if len(valid) == 2:
            # Ambiguous fall-back: fold 0 is the earlier instant = larger offset.
            return timedelta(seconds=(max(valid) if fold == 0 else min(valid)))
        # Nonexistent spring-forward wall time: fold 0 uses the pre-transition offset.
        for index, (at, after) in enumerate(self.transitions):
            before = self._before_of(index)
            if after > before and at + before * 1000 <= wall_ms < at + after * 1000:
                return timedelta(seconds=(before if fold == 0 else after))
        return timedelta(seconds=self.base_offset)

    def dst(self, dt: datetime | None) -> timedelta:
        # Keep the PEP 495 invariant utcoffset() - dst() == constant base offset.
        return self.utcoffset(dt) - timedelta(seconds=self.base_offset)

    def tzname(self, dt: datetime | None) -> str:
        return "INJECTED"


def py_local_to_utc_ms(
    local_wall_ms: int, before: int, after: int, transition_ms: int
) -> int:
    """Fold-0 resolution of a wall clock across one injected transition."""
    zone = InjectedZone(before, ((transition_ms, after),))
    wall = datetime.fromtimestamp(local_wall_ms / 1000, tz=UTC).replace(tzinfo=None)
    return ms(wall.replace(tzinfo=zone, fold=0))


def py_utc_to_local_ms(utc_ms: int, offset_seconds: int) -> int:
    """Attach a fixed offset; exactly the wall-clock shift `astimezone` performs."""
    return utc_ms + offset_seconds * 1000


def py_advance_past_dst(scheduled_ms: int, transitions: list[dict[str, Any]]) -> int:
    """`compute_next_run`'s strictly-after fold guard, with the base at the transition.

    A fold-0 candidate in the first occurrence of a repeated fall-back hour is
    advanced by the gap to the second (post-transition) occurrence.
    """
    base = transitions[0]["offset_before_seconds"] if transitions else 0
    injected = tuple((t["at_utc_ms"], t["offset_after_seconds"]) for t in transitions)
    zone = InjectedZone(base, injected)
    for t in transitions:
        before, after = t["offset_before_seconds"], t["offset_after_seconds"]
        if after >= before:
            continue
        gap = (before - after) * 1000
        at = t["at_utc_ms"]
        if at - gap <= scheduled_ms < at:
            wall_ms = scheduled_ms + before * 1000
            wall = datetime.fromtimestamp(wall_ms / 1000, tz=UTC).replace(tzinfo=None)
            return ms(wall.replace(tzinfo=zone, fold=1))
    return scheduled_ms


def py_classify_misfire(scheduled_ms: int, now_ms: int, grace_ms: int) -> str:
    """Verdict from the pinned pure helper (seconds in, Python label out)."""
    lateness = (now_ms - scheduled_ms) / 1000
    return _classify_dispatch_lateness(lateness, grace_ms // 1000)


def _compact(payload: Any) -> str:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def _transition(at: int, before: int, after: int) -> dict[str, Any]:
    return {
        "at_utc_ms": at,
        "offset_before_seconds": before,
        "offset_after_seconds": after,
    }


def main() -> None:
    cases: list[dict[str, Any]] = []

    # --- local_to_utc: fold/gap resolution, driven by injected offsets --------
    local_cases = [
        ("spring_normal_before", "2026-03-08T01:30:00", EST, EDT, SPRING_T),
        ("spring_gap_fold0", "2026-03-08T02:30:00", EST, EDT, SPRING_T),
        ("spring_normal_after", "2026-03-08T03:30:00", EST, EDT, SPRING_T),
        ("fall_overlap_fold0", "2026-11-01T01:30:00", EDT, EST, FALL_T),
        ("fall_normal_before", "2026-11-01T00:30:00", EDT, EST, FALL_T),
        ("fall_normal_after", "2026-11-01T02:30:00", EDT, EST, FALL_T),
        ("fixed_offset", "2026-06-15T12:00:00", IST, IST, SPRING_T),
    ]
    for name, wall_iso, before, after, at in local_cases:
        wall_ms = naive_ms(wall_iso)
        cases.append(
            {
                "name": name,
                "kind": "local_to_utc",
                "local_wall_ms": wall_ms,
                "offset_before_seconds": before,
                "offset_after_seconds": after,
                "transition_utc_ms": at,
                "expected": _compact(py_local_to_utc_ms(wall_ms, before, after, at)),
            }
        )

    # --- utc_to_local: pure offset attachment --------------------------------
    utc_cases = [
        ("utc_identity", SPRING_T, 0),
        ("utc_positive_offset", SPRING_T, IST),
        ("utc_dst_offset", FALL_T, EDT),
    ]
    for name, utc_ms, offset in utc_cases:
        cases.append(
            {
                "name": name,
                "kind": "utc_to_local",
                "utc_ms": utc_ms,
                "offset_seconds": offset,
                "expected": _compact(py_utc_to_local_ms(utc_ms, offset)),
            }
        )

    # --- advance_past_dst: strictly-after fold guard -------------------------
    fall = [_transition(FALL_T, EDT, EST)]
    spring = [_transition(SPRING_T, EST, EDT)]
    scheduled_fold0 = FALL_T - 1800_000  # 05:30 UTC = 01:30 EDT (first occurrence)
    advance_cases = [
        ("fall_repeat_hour", scheduled_fold0, fall),
        ("fall_before_overlap", FALL_T - 5400_000, fall),
        ("spring_gap_unchanged", SPRING_T + 1800_000, spring),
    ]
    for name, scheduled, transitions in advance_cases:
        cases.append(
            {
                "name": name,
                "kind": "advance_past_dst",
                "scheduled_ms": scheduled,
                "transitions": transitions,
                "expected": _compact(py_advance_past_dst(scheduled, transitions)),
            }
        )

    # --- classify_misfire: pinned _classify_dispatch_lateness ----------------
    now_ms = 1_800_000_000_000  # fixed instant, injected
    misfire_cases = [
        ("on_time_within_slack", 60_000, 120_000),
        ("late_within_grace", 360_000, 600_000),
        ("misfire_beyond_grace", 900_000, 600_000),
        ("at_slack_boundary", 300_000, 600_000),
    ]
    for name, lateness_ms, grace_ms in misfire_cases:
        scheduled = now_ms - lateness_ms
        cases.append(
            {
                "name": name,
                "kind": "classify_misfire",
                "scheduled_ms": scheduled,
                "now_ms": now_ms,
                "grace_ms": grace_ms,
                "expected": _compact(py_classify_misfire(scheduled, now_ms, grace_ms)),
            }
        )

    assert len(cases) == 17, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
