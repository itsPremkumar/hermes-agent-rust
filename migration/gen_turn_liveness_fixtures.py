"""Record deterministic turn-liveness decisions from the pinned Python sources.

F4 port of the CPU-bound, no-I/O decision layer around the liveness watchdog. The REAL
Python helpers used here (with source citations):

* ``agent/turn_liveness.py`` — ``_resolve_finite_seconds`` (:44-57) and
  ``resolve_turn_liveness_settings`` (:60-87), imported directly and *executed* on injected
  config trees; the ``ActivitySnapshot`` NamedTuple (:31-38); ``_sample``'s idle formula
  (:150-157), ``_tick``'s classification (:123-148) and ``_surface_stall``'s per-generation
  rate limit (:208-211), inlined as pure slices because the real ones own clocks/locks.
* ``agent/session_activity.py`` — ``AwakeIdleMeter.measure``'s final clamp (:149), inlined;
  the clock-drift accumulation (:135-148) needs real clocks and is injected as a fact.
* ``agent/turn_facade_lease.py:76-84`` — the ``timeout_s is None`` opt-out (no watchdog
  constructed), inlined as the ``disabled`` outcome.

There is no Python helper literally named ``sample_activity``, ``awake_idle_seconds``,
``should_surface_stall`` or ``liveness_verdict``: each is a pure slice of a real function
above, inlined with the same rules rather than inventing a new rule. Every input is a
literal injected fact — no real user home, config file, network, clock, thread, event,
lock, agent or LLM call. The Rust replay is
``rust/hermes_core/tests/turn_liveness_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_turn_liveness_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.turn_liveness import (  # noqa: E402 — real, pinned source
    DEFAULT_TURN_LIVENESS_POLL_S,
    DEFAULT_TURN_LIVENESS_TIMEOUT_S,
    MIN_TURN_LIVENESS_POLL_S,
    ActivitySnapshot,
    _resolve_finite_seconds as real_resolve_finite_seconds,
    resolve_turn_liveness_settings as real_resolve_settings,
)

OUT = _REPO / "migration" / "fixtures" / "turn_liveness.json"

# turn_liveness.py:27-28 (verbatim).
CONFIG_TIMEOUT_KEY = "agent.turn_liveness.timeout_s"
CONFIG_POLL_KEY = "agent.turn_liveness.poll_s"


# ---- real helpers, exercised directly -------------------------------------


def finite_seconds(raw: object, default: float = DEFAULT_TURN_LIVENESS_TIMEOUT_S) -> float:
    """Call the real ``_resolve_finite_seconds`` (turn_liveness.py:44-57)."""
    return real_resolve_finite_seconds(raw, default=default, key=CONFIG_TIMEOUT_KEY)


# ---- inlined pure decision slices of real functions -----------------------


def sample_activity(generation: int, activity_ts: float | None, now: float) -> ActivitySnapshot:
    """Pure clock slice of ``_sample`` (turn_liveness.py:150-157)."""
    idle_seconds = 0.0 if activity_ts is None else max(0.0, now - activity_ts)
    return ActivitySnapshot(generation, activity_ts, idle_seconds)


def awake_idle_seconds(idle_seconds: float, asleep_credit_s: float) -> float:
    """Final clamp of ``AwakeIdleMeter.measure`` (session_activity.py:149)."""
    return max(0.0, idle_seconds - asleep_credit_s)


def should_surface_stall(generation: int, last_surfaced_generation: int | None) -> bool:
    """Rate limit of ``_surface_stall`` (turn_liveness.py:208-211)."""
    return last_surfaced_generation != generation


def liveness_verdict(facts: dict) -> str:
    """Pure classification of ``_tick`` (turn_liveness.py:123-148) + opt-out (:77)."""
    timeout_s = facts["timeout_s"]
    if timeout_s is None:
        return "disabled"
    if facts["stop_requested"]:
        return "stopped"
    if not facts["turn_active"]:
        return "inactive"
    snapshot = sample_activity(facts["generation"], facts["activity_ts"], facts["now"])
    awake = awake_idle_seconds(snapshot.idle_seconds, facts["asleep_credit_s"])
    if awake < timeout_s:
        return "continuing"
    return "aborted" if facts["commit_abort_succeeds"] else "vetoed"


def tick_continues(verdict: str) -> bool:
    """``_tick`` returns ``False`` when finished, ``None`` when still scheduled."""
    return verdict in ("continuing", "vetoed")


# ---- deterministic case construction -------------------------------------


_MISSING = object()


def section(timeout_s=_MISSING, poll_s=_MISSING) -> dict:
    """Build ``{"agent": {"turn_liveness": {...}}}`` with only the given keys."""
    body: dict = {}
    if timeout_s is not _MISSING:
        body["timeout_s"] = timeout_s
    if poll_s is not _MISSING:
        body["poll_s"] = poll_s
    return {"agent": {"turn_liveness": body}}


def probe(raw: object, default: float = DEFAULT_TURN_LIVENESS_TIMEOUT_S) -> dict:
    return {"raw": raw, "default": default}


def facts(
    timeout_s: float | None,
    poll_s: float,
    *,
    stop_requested: bool = False,
    turn_active: bool = True,
    now: float = 1000.0,
    activity_ts: float | None = None,
    generation: int = 1,
    asleep_credit_s: float = 0.0,
    commit_abort_succeeds: bool = True,
    last_surfaced_generation: int | None = None,
) -> dict:
    """All injected facts for one poll; settings come from the injected config."""
    return {
        "timeout_s": timeout_s,
        "poll_s": poll_s,
        "stop_requested": stop_requested,
        "turn_active": turn_active,
        "now": now,
        "activity_ts": activity_ts,
        "generation": generation,
        "asleep_credit_s": asleep_credit_s,
        "commit_abort_succeeds": commit_abort_succeeds,
        "last_surfaced_generation": last_surfaced_generation,
    }


def case(name: str, config: object, probes: tuple = (), **overrides: object) -> dict:
    """Resolve the injected config once so ``facts`` always matches ``config``."""
    timeout_s, poll_s = real_resolve_settings(config)
    return {
        "name": name,
        "config": config,
        "finite_probes": list(probes),
        "facts": facts(timeout_s, poll_s, **overrides),
    }


WIDE_PROBES = (
    probe(None),
    probe(True),
    probe(False, DEFAULT_TURN_LIVENESS_POLL_S),
    probe(45),
    probe("45"),
    probe(" 2.5 ", DEFAULT_TURN_LIVENESS_POLL_S),
    probe("oops"),
    probe("nan"),
    probe("inf", DEFAULT_TURN_LIVENESS_POLL_S),
    probe("-inf"),
    probe("1e3"),
)

CASES = [
    # 1-2. No config / empty section resolve to defaults; one case probes the scalar coercion
    # contract (typos, NaN, Inf, bools, numeric strings, whitespace).
    case("defaults_no_config", None, WIDE_PROBES),
    case("defaults_empty_section", section()),
    # 3-4. Explicit integers win; YAML-style numeric strings are coerced.
    case("explicit_numbers", section(30, 5)),
    case("numeric_strings", section("45", "2.5")),
    # 5. timeout_s <= 0 is the documented opt-out (no watchdog is constructed).
    case("timeout_zero_opt_out", section(0, 15)),
    # 6-9. Typos, NaN and Inf fall back to the default instead of disabling/freezing.
    case("typo_falls_back", section("oops", "typo")),
    case("nan_timeout_falls_back", section("nan")),
    case("inf_poll_falls_back", section(poll_s="inf")),
    case("inf_timeout_falls_back", section(timeout_s="inf")),
    # 10. A non-positive poll falls back to the default poll.
    case("zero_poll_falls_back", section(poll_s=0)),
    # 11-12. Non-dict sections do not raise and keep the defaults.
    case("malformed_agent_section", {"agent": "nonsense"}),
    case("malformed_liveness_section", {"agent": {"turn_liveness": "nonsense"}}),
    # 13. Python float() coerces bools: True -> 1.0 timeout, False -> 0.0 poll -> default.
    case("bool_coercion", section(True, False)),
    # 14. A small positive poll survives resolution but is clamped by the constructor.
    case("poll_below_min_clamped", section(60, 0.001)),
    # 15. Awake idle below timeout keeps polling.
    case(
        "fresh_turn_continues", section(60, 5),
        now=1000.0, activity_ts=997.0, asleep_credit_s=0.0,
    ),
    # 16. The comparison is strict: idle exactly at the timeout is a stall and aborts.
    case(
        "stall_at_exact_timeout_aborts", section(60, 5),
        now=1000.0, activity_ts=940.0,
    ),
    # 17. Host-sleep credit excuses otherwise stale wall-clock idle.
    case(
        "sleep_credit_excuses_idle", section(60, 5),
        now=1000.0, activity_ts=700.0, asleep_credit_s=290.0,
    ),
    # 18. No activity stamp means fresh (idle zero).
    case("no_activity_stamp_is_fresh", section(60, 5), activity_ts=None),
    # 19. A clock regression is clamped to zero idle (never negative).
    case("clock_regression_clamped", section(60, 5), now=100.0, activity_ts=500.0),
    # 20. Stop event finishes the watchdog before any staleness check.
    case(
        "stop_requested_finishes_watchdog", section(60, 5),
        stop_requested=True, now=1000.0, activity_ts=0.0,
    ),
    # 21. An inactive turn makes _sample() return None -> watchdog finished.
    case("turn_inactive_finishes_watchdog", section(60, 5), turn_active=False),
    # 22. A declined abort vetoes the stall; the watchdog keeps polling.
    case(
        "abort_declined_keeps_polling", section(60, 5),
        now=1000.0, activity_ts=880.0, commit_abort_succeeds=False,
    ),
    # 23-24. Stall surfaces are deduped per activity generation.
    case(
        "same_generation_no_resurface", section(60, 5),
        generation=1, last_surfaced_generation=1,
    ),
    case(
        "generation_changed_resurface", section(60, 5),
        generation=2, last_surfaced_generation=1,
    ),
]


def _expected(case: dict) -> dict:
    config = case["config"]
    resolved_timeout, resolved_poll = real_resolve_settings(config)
    f = case["facts"]
    snapshot = sample_activity(f["generation"], f["activity_ts"], f["now"])
    verdict = liveness_verdict(f)
    return {
        "finite_seconds": [
            finite_seconds(probe_row["raw"], probe_row["default"])
            for probe_row in case["finite_probes"]
        ],
        "resolved_settings": [resolved_timeout, resolved_poll],
        "effective_poll_s": max(MIN_TURN_LIVENESS_POLL_S, f["poll_s"]),
        "snapshot": {
            "generation": snapshot.generation,
            "activity_ts": snapshot.activity_ts,
            "idle_seconds": snapshot.idle_seconds,
        },
        "awake_idle_seconds": awake_idle_seconds(
            snapshot.idle_seconds, f["asleep_credit_s"]
        ),
        "should_surface_stall": should_surface_stall(
            f["generation"], f["last_surfaced_generation"]
        ),
        "verdict": verdict,
        "tick_continues": tick_continues(verdict),
    }


def main() -> None:
    cases = [{**case, "expected": _expected(case)} for case in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
