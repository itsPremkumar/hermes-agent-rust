"""Record deterministic post-exhaustion auto-recovery ladder decisions from the pinned Python.

F4-Loop / Loop-B port of the CPU-bound, no-I/O decision layer of the bounded wait-and-retry
ladder that runs after retries + fallback are exhausted. The REAL Python helpers used here
(with source citations) are imported and *executed* on injected facts:

* ``agent/turn_recovery_autorecover.py`` — ``auto_recovery_cycles`` (:39-41),
  ``ladder_wait_seconds`` (:44-51), ``ladder_eligible`` (:54-61), ``ladder_notice`` (:64-67)
  and the pure decision core of ``auto_recover_after_exhaustion`` (:70-112).
* ``agent/error_classifier.py`` — ``TRANSIENT_REASONS`` (:73) / ``FailoverReason`` (:35-69).
* ``agent/retry_utils.py`` — the deterministic base of ``jittered_backoff`` (:121-134) and
  ``provider_retry_after_seconds`` (:185-195), reached through the real ``ladder_wait_seconds``.

There is no Python helper literally named ``auto_recover_decision``, ``ladder_exhausted``,
``ladder_base_delay`` or ``is_transient_reason``: each is the pure slice of a real function
above, inlined here with the same rules rather than inventing a new rule. Every input is a
literal injected fact — no real user home, config, network, filesystem, lock, agent or LLM
call. The only clock/random reads in ``jittered_backoff`` (a time-seeded jitter) are patched
to constants so the recorded wait is the deterministic schedule base or the Retry-After
value; the Rust replay is ``rust/hermes_core/tests/autorecover_ladder_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_autorecover_ladder_fixtures.py
"""

from __future__ import annotations

import json
import random
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.error_classifier import TRANSIENT_REASONS, FailoverReason  # noqa: E402 — real source
from agent.turn_recovery_autorecover import (  # noqa: E402 — real, side-effect-free pure source
    auto_recovery_cycles,
    ladder_eligible,
    ladder_notice,
    ladder_wait_seconds,
)

OUT = _REPO / "migration" / "fixtures" / "autorecover_ladder.json"

# turn_recovery_autorecover.py:23-26 (verbatim constants).
LADDER_BASE_DELAY_S = 15.0
LADDER_CAP_S = 60.0
RETRY_AFTER_CAP_S = 120.0


# ---- injected-fact adapters over the REAL helpers --------------------------


def _agent(facts: dict) -> SimpleNamespace:
    """Minimal stand-in carrying only the attributes the real helpers read."""
    agent = SimpleNamespace()
    agent._auto_recovery_cycles = facts.get("configured_cycles", 0)
    agent._current_streamed_assistant_text = ""
    agent.platform = facts.get("platform", "")
    # ladder_eligible (:61) asks the agent whether answer text followed the think block.
    agent._has_content_after_think_block = lambda _text: facts.get("streamed_has_content", False)
    return agent


def _classified(facts: dict) -> SimpleNamespace:
    return SimpleNamespace(reason=FailoverReason(facts["classified_reason"]))


def real_wait(cycle: int, retry_after: float | None) -> float:
    """The REAL ``ladder_wait_seconds`` (:44-51) over an injected provider error.

    ``provider_retry_after_seconds`` reads ``error.response.headers`` then
    ``error.body["retry_after"]``; both are supplied literally. The only non-pure term in
    ``jittered_backoff`` is its uniform jitter (time/counter seeded), so it is neutralised:
    no real clock is read and the result is the deterministic base or the Retry-After value.
    """
    body = {} if retry_after is None else {"retry_after": retry_after}
    api_error = SimpleNamespace(response=SimpleNamespace(headers=None), body=body)
    with patch.object(random.Random, "uniform", return_value=0.0), patch(
        "agent.retry_utils.time.time_ns", return_value=0
    ):
        return ladder_wait_seconds(cycle, api_error)


# ---- inlined pure decision slices of real functions ------------------------


def auto_recover_decision(facts: dict) -> dict:
    """Pure decision core of ``auto_recover_after_exhaustion`` (:80-112).

    Emit/wait/log/sleep side effects are replaced by the injected ``interrupted`` and
    ``redirect_pending`` outcomes of ``interruptible_backoff_sleep`` and the redirect flag.
    """
    agent = _agent(facts)
    classified = _classified(facts)
    total = auto_recovery_cycles(agent)
    used = facts["cycles_used"]
    if not ladder_eligible(agent, classified) or used >= total:
        return {
            "verdict": "not_applicable",
            "cycle": None,
            "wait_seconds": None,
            "wait_source": None,
            "notice": None,
        }
    cycle = used + 1
    wait = real_wait(cycle, facts["retry_after"])
    source = "retry_after" if facts["retry_after"] is not None else "schedule"
    notice = ladder_notice(agent, wait_s=wait, cycle=cycle, total=total)
    # turn_recovery_autorecover.py:108-112 — an interrupt outranks a pending redirect.
    if facts["interrupted"]:
        verdict = "return"
    elif facts["redirect_pending"]:
        verdict = "break"
    else:
        verdict = "continue"
    return {
        "verdict": verdict,
        "cycle": cycle,
        "wait_seconds": wait,
        "wait_source": source,
        "notice": notice,
    }


def _expected(facts: dict) -> dict:
    agent = _agent(facts)
    classified = _classified(facts)
    total = auto_recovery_cycles(agent)
    return {
        "auto_recovery_cycles": total,
        "is_transient_reason": classified.reason in TRANSIENT_REASONS,
        "ladder_eligible": ladder_eligible(agent, classified),
        "ladder_exhausted": facts["cycles_used"] >= total,
        **auto_recover_decision(facts),
    }


# ---- deterministic cases ---------------------------------------------------


def facts(
    configured_cycles: int,
    cycles_used: int,
    classified_reason: str,
    *,
    streamed_has_content: bool = False,
    retry_after: float | None = None,
    platform: str = "cli",
    interrupted: bool = False,
    redirect_pending: bool = False,
) -> dict:
    return {
        "configured_cycles": configured_cycles,
        "cycles_used": cycles_used,
        "classified_reason": classified_reason,
        "streamed_has_content": streamed_has_content,
        "retry_after": retry_after,
        "platform": platform,
        "interrupted": interrupted,
        "redirect_pending": redirect_pending,
    }


def case(name: str, configured: int, used: int, reason: str, **kw) -> dict:
    return {"name": name, "facts": facts(configured, used, reason, **kw)}


CASES = [
    # 1-2. Cycle configuration is clamped to >= 0; 0 disables the ladder.
    case("cycles_zero_disabled", 0, 0, "timeout"),
    case("cycles_negative_clamped", -3, 0, "timeout"),
    # 3-6. Only transient transport verdicts may engage the ladder.
    case("non_transient_auth", 5, 0, "auth"),
    case("non_transient_format_error", 5, 0, "format_error"),
    case("non_transient_content_policy", 5, 0, "content_policy_blocked"),
    case("non_transient_unknown", 5, 0, "unknown"),
    # 7. A transient verdict is still ineligible once answer text reached the user.
    case("transient_but_streamed_content", 5, 0, "timeout", streamed_has_content=True),
    # 8-12. The jitter-free 15/30/60/60/60 s schedule (cycles 1..5).
    case("timeout_cycle_1_schedule", 5, 0, "timeout"),
    case("server_error_cycle_2_schedule", 5, 1, "server_error"),
    case("overloaded_cycle_3_cap", 5, 2, "overloaded"),
    case("timeout_cycle_4_cap", 5, 3, "timeout"),
    case("timeout_cycle_5_last", 5, 4, "timeout"),
    # 13-14. Exhaustion: used >= total ends the ladder with no verdict.
    case("exhausted_at_total", 5, 5, "timeout"),
    case("exhausted_over_total", 5, 7, "timeout"),
    # 15-17. A provider Retry-After wins over the schedule, capped at 120 s.
    case("retry_after_below_base", 5, 0, "timeout", retry_after=8.0),
    case("retry_after_capped_at_120", 5, 1, "server_error", retry_after=200.0),
    case("retry_after_exactly_cap", 5, 2, "overloaded", retry_after=120.0),
    # 18-20. Interrupt / redirect outcomes of the wait; interrupt outranks redirect.
    case("interrupted_returns", 5, 1, "timeout", interrupted=True),
    case("redirect_breaks", 5, 1, "timeout", redirect_pending=True),
    case("interrupt_wins_over_redirect", 5, 1, "timeout", interrupted=True, redirect_pending=True),
    # 21-24. Stop-hint copy is selected by the (lowercased) platform.
    case("notice_platform_cli_upper", 5, 0, "timeout", platform="CLI"),
    case("notice_platform_api_server", 5, 0, "timeout", platform="api_server"),
    case("notice_platform_cron_no_hint", 5, 0, "timeout", platform="cron"),
    case("notice_platform_unknown_default", 5, 0, "timeout", platform="telegram"),
]


def main() -> None:
    cases = [{**source, "expected": _expected(source["facts"])} for source in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
