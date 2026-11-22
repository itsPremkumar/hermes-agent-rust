"""Record deterministic iteration/turn budget decisions from the pinned Python sources.

F4 port of the CPU-bound, no-I/O decision layer around the agent's per-iteration budget.
The REAL Python helpers used here (with source citations):

* ``agent/iteration_budget.py`` — ``normalize_budget_warning_ratio`` (:14-22) and the
  ``IterationBudget`` class: ``consume`` (:34-40), ``refund`` (:42-46), ``used`` (:48-51),
  ``remaining`` (:53-56). These are imported directly and *executed* on injected state.
* ``agent/turn_iteration_prep.py`` — the one-iteration admission decision (:406-417),
  ``_maybe_inject_iteration_budget_warning`` (:41-99) and its kanban fallback (:58-64).
* ``agent/conversation_loop.py:1721`` — the ``while`` continuation predicate.
* ``agent/turn_truncation.py:641-649`` — the one-shot grace-call arming condition.
* ``agent/turn_finalizer.py:131-139`` — the typed ``max_iterations_reached(N/M)`` reason.

There is no Python helper literally named ``budget_verdict``, ``loop_continues``,
``arm_grace_call``, ``exhaustion_reason`` or ``budget_warning_needed``: each is the pure
decision slice of a real turn-loop function above, inlined here with the same rules rather
than inventing a new rule. Every input is a literal injected fact — no real user home,
config, network, clock, filesystem, lock, agent or LLM call. The Rust replay is
``rust/hermes_core/tests/iteration_budget_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_iteration_budget_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.iteration_budget import (  # noqa: E402 — real, side-effect-free pure source
    IterationBudget,
    normalize_budget_warning_ratio,
)

OUT = _REPO / "migration" / "fixtures" / "iteration_budget.json"

# sys.maxsize on the 64-bit hosts the fixtures are recorded on (turn_iteration_prep.py:70).
SYS_MAXSIZE = 2**63 - 1
# turn_iteration_prep.py:63-64.
KANBAN_FALLBACK_RATIO = 0.9
# turn_iteration_prep.py:41-45 (verbatim).
WARNING_TEMPLATE = (
    "[SYSTEM NOTICE — iteration budget checkpoint] You have used {used} of {maximum} "
    "iterations. Checkpoint durable progress now, then continue the task; do not stop "
    "solely because of this warning."
)
# turn_iteration_prep.py:79-84 (verbatim, including the leading space).
KANBAN_SUFFIX = (
    " While tools are still available, call kanban_complete only if all task "
    "requirements are verified, or kanban_request_review if it is ready for "
    "review; otherwise persist a kanban_comment handoff and continue. A diff or "
    "commit alone is not completion evidence."
)


# ---- inlined pure decision slices of real turn-loop functions ----------------


def _budget_at(max_total: int, used: int) -> IterationBudget:
    """Inject `used` into the real class, then exercise its real consume/remaining methods.

    Setting ``_used`` is deterministic fixture setup only — it avoids millions of
    ``consume()`` calls for the ``sys.maxsize`` case.
    """
    budget = IterationBudget(max_total)
    budget._used = used
    return budget


def budget_verdict(max_total: int, used: int, grace_call: bool) -> dict:
    """turn_iteration_prep.py:406-417 — one-iteration admission decision."""
    budget = _budget_at(max_total, used)
    if grace_call:
        # The flag is consumed by the next iteration; consume() is NOT called.
        return {"kind": "grace_allowed", "used": budget.used}
    if budget.consume():
        return {"kind": "allowed", "used": budget.used}
    return {"kind": "exhausted", "used": budget.used}


def loop_continues(api_call_count: int, max_iterations: int, remaining: int, grace_call: bool) -> bool:
    """conversation_loop.py:1721 — exact while predicate."""
    return (api_call_count < max_iterations and remaining > 0) or grace_call


def arm_grace_call(api_call_count: int, max_iterations: int, remaining: int) -> bool:
    """turn_truncation.py:646 — reasoning-only fallback grace arming."""
    return api_call_count >= max_iterations or remaining <= 0


def exhaustion_reason(api_call_count: int, max_iterations: int, remaining: int) -> str | None:
    """Typed exit reason (turn_finalizer.py:131-139, turn_iteration_prep.py:413)."""
    if api_call_count >= max_iterations:
        return f"max_iterations_reached({api_call_count}/{max_iterations})"
    if remaining <= 0:
        return "budget_exhausted"
    return None


def effective_warning_ratio(facts: dict) -> float | None:
    """The kanban-worker fallback of turn_iteration_prep.py:58-64."""
    ratio = facts["warning_ratio"]
    return KANBAN_FALLBACK_RATIO if ratio is None and facts["kanban_worker"] else ratio


def budget_warning_needed(facts: dict) -> bool:
    """Pure decision slice of _maybe_inject_iteration_budget_warning (:48-74)."""
    if facts["interrupt_requested"] or facts["warning_injected"]:
        return False
    ratio = effective_warning_ratio(facts)
    if ratio is None:
        return False
    maximum = facts["max_total"]
    if maximum <= 1 or maximum >= SYS_MAXSIZE:
        return False
    return not (facts["used"] < min(ratio * maximum, maximum - 1))


def warning_notice(facts: dict) -> str:
    """turn_iteration_prep.py:75-84 — the notice text, including the kanban suffix."""
    notice = WARNING_TEMPLATE.format(used=facts["used"], maximum=facts["max_total"])
    if facts["kanban_worker"]:
        notice += KANBAN_SUFFIX
    return notice


# ---- deterministic cases ---------------------------------------------------


def facts(
    max_total: int,
    used: int,
    *,
    grace_call: bool = False,
    api_call_count: int = 0,
    max_iterations: int = 10,
    warning_ratio: float | None = None,
    warning_injected: bool = False,
    kanban_worker: bool = False,
    interrupt_requested: bool = False,
) -> dict:
    return {
        "max_total": max_total,
        "used": used,
        "grace_call": grace_call,
        "api_call_count": api_call_count,
        "max_iterations": max_iterations,
        "warning_ratio": warning_ratio,
        "warning_injected": warning_injected,
        "kanban_worker": kanban_worker,
        "interrupt_requested": interrupt_requested,
    }


def case(name: str, ratio_values: list, budget_facts: dict) -> dict:
    normalized = [normalize_budget_warning_ratio(value) for value in ratio_values]
    # The real agent stores the normalized ratio (agent_init.py:1224); inject the first
    # valid one, or None when every probe is off.
    budget_facts["warning_ratio"] = next((value for value in normalized if value is not None), None)
    return {"name": name, "ratio_values": ratio_values, "facts": budget_facts}


CASES = [
    # 1. Unbounded-zero budget: consume refuses, remaining is zero, no warning (max <= 1).
    case("zero_budget_refused", [None, True], facts(0, 0)),
    # 2-5. consume / remaining / refund over injected counter state.
    case("consume_one_of_three", [0.5, "0.5", "inf", 1], facts(3, 0)),
    case("consume_last_unit", [0.25], facts(3, 2)),
    case("exhausted_at_cap", [0.9], facts(3, 3)),
    case("over_consumed_state", [0.5], facts(3, 5)),
    # 6-7. The one-shot grace call: admits without consuming, clears the flag.
    case("grace_at_exhaustion", [0.5], facts(3, 3, grace_call=True, api_call_count=3, max_iterations=3)),
    case("grace_with_budget_left", [0.5], facts(3, 1, grace_call=True, api_call_count=1)),
    # 8-10. refund never goes below zero.
    case("refund_from_zero", [None], facts(5, 0)),
    case("refund_from_one", [None], facts(5, 1)),
    case("refund_from_cap", [None], facts(5, 5)),
    # 11-14. The exact while predicate + grace override, and typed reasons.
    case("loop_within_both_limits", [None], facts(5, 2, api_call_count=2)),
    case("loop_api_call_limit", [None], facts(5, 2, api_call_count=5)),
    case("loop_budget_limit", [None], facts(5, 5, api_call_count=2)),
    case("loop_both_limits_grace_pending", [None], facts(5, 5, api_call_count=5, grace_call=True)),
    # 15-18. Grace arming and reason classification over the same predicates.
    case("arm_grace_neither", [None], facts(5, 2, api_call_count=1)),
    case("arm_grace_api_limit_only", [None], facts(5, 2, api_call_count=5)),
    case("arm_grace_budget_only", [None], facts(5, 5, api_call_count=1)),
    case("reason_both_limits", [None], facts(5, 5, api_call_count=7, max_iterations=6)),
    # 19-21. Warning threshold: below / at the boundary, and ratio normalization bounds.
    case("ratio_below_threshold", [0.5], facts(10, 4)),
    case("ratio_at_threshold", [0.5], facts(10, 5)),
    case("ratio_bounds_and_strings", [1, 0.999, 0.0001, "0,5"], facts(1000, 999)),
    # 22. Kanban worker gets the 0.9 fallback and the extra suffix.
    case("warning_kanban_fallback", [None], facts(10, 9, kanban_worker=True)),
    # 23-24. One-shot / interruption suppression.
    case("warning_interrupt_suppressed", [0.5], facts(10, 9, interrupt_requested=True)),
    case("warning_already_injected", [0.5], facts(10, 9, warning_injected=True)),
    # 25. sys.maxsize budget disables the warning even when fully used.
    case("warning_sys_maxsize_guard", [0.9], facts(SYS_MAXSIZE, SYS_MAXSIZE)),
]


def _expected(case: dict) -> dict:
    f = case["facts"]
    budget = _budget_at(f["max_total"], f["used"])
    remaining = budget.remaining
    allowed = budget.consume()
    used_after_consume = budget.used
    refunded = _budget_at(f["max_total"], f["used"])
    refunded.refund()
    needed = budget_warning_needed(f)
    return {
        "normalized_ratios": [
            normalize_budget_warning_ratio(value) for value in case["ratio_values"]
        ],
        "remaining": remaining,
        "consume": allowed,
        "used_after_consume": used_after_consume,
        "used_after_refund": refunded.used,
        "budget_verdict": budget_verdict(f["max_total"], f["used"], f["grace_call"]),
        "loop_continues": loop_continues(
            f["api_call_count"], f["max_iterations"], remaining, f["grace_call"]
        ),
        "arm_grace_call": arm_grace_call(f["api_call_count"], f["max_iterations"], remaining),
        "exhaustion_reason": exhaustion_reason(
            f["api_call_count"], f["max_iterations"], remaining
        ),
        "budget_warning_needed": needed,
        "warning_notice": warning_notice(f) if needed else None,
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
