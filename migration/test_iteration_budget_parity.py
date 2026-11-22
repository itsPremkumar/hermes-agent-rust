"""Python-side freshness guard for the native iteration-budget fixtures.

Re-runs the pinned helpers over each recorded literal case and checks the ratio
normalization, consume/refund/remaining, admission verdict, loop predicate, grace arming,
typed exhaustion reason and warning decision still match
``migration/fixtures/iteration_budget.json``. The Rust replay is
``rust/hermes_core/tests/iteration_budget_parity.rs``.

``normalize_budget_warning_ratio`` and ``IterationBudget`` are imported from the REAL
``agent/iteration_budget.py``; the turn-loop decision slices are inlined in the generator
with source line citations because the real ones are bound to agents and locks. A change to
either the real source or the inlined rules fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config,
network, clock or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.iteration_budget import (  # noqa: E402 — the real, pinned source
    IterationBudget,
    normalize_budget_warning_ratio as real_normalize_budget_warning_ratio,
)
from gen_iteration_budget_fixtures import (  # noqa: E402
    CASES,
    KANBAN_FALLBACK_RATIO,
    KANBAN_SUFFIX,
    SYS_MAXSIZE,
    WARNING_TEMPLATE,
    _budget_at,
    _expected,
    arm_grace_call,
    budget_verdict,
    budget_warning_needed,
    effective_warning_ratio,
    exhaustion_reason,
    loop_continues,
    normalize_budget_warning_ratio,
    warning_notice,
)

FIXTURE = _HERE / "fixtures" / "iteration_budget.json"


def test_iteration_budget_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["ratio_values"] == source["ratio_values"], name
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source), name

        f = case["facts"]
        budget = _budget_at(f["max_total"], f["used"])
        remaining = budget.remaining
        recomputed = {
            "normalized_ratios": [
                real_normalize_budget_warning_ratio(value) for value in case["ratio_values"]
            ],
            "remaining": remaining,
            "consume": budget.consume(),
            "used_after_consume": budget.used,
            "used_after_refund": _refunded_used(f["max_total"], f["used"]),
            "budget_verdict": budget_verdict(f["max_total"], f["used"], f["grace_call"]),
            "loop_continues": loop_continues(
                f["api_call_count"], f["max_iterations"], remaining, f["grace_call"]
            ),
            "arm_grace_call": arm_grace_call(
                f["api_call_count"], f["max_iterations"], remaining
            ),
            "exhaustion_reason": exhaustion_reason(
                f["api_call_count"], f["max_iterations"], remaining
            ),
        }
        needed = budget_warning_needed(f)
        recomputed["budget_warning_needed"] = needed
        recomputed["warning_notice"] = warning_notice(f) if needed else None

        assert case["expected"] == recomputed, name


def _refunded_used(max_total: int, used: int) -> int:
    budget = IterationBudget(max_total)
    budget._used = used
    budget.refund()
    return budget.used


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert isinstance(case["ratio_values"], list), case["name"]
        assert set(case["facts"]) == {
            "max_total",
            "used",
            "grace_call",
            "api_call_count",
            "max_iterations",
            "warning_ratio",
            "warning_injected",
            "kanban_worker",
            "interrupt_requested",
        }, case["name"]
        for key in ("max_total", "used", "api_call_count", "max_iterations"):
            assert isinstance(case["facts"][key], int) and case["facts"][key] >= 0, case["name"]
        for key in ("grace_call", "warning_injected", "kanban_worker", "interrupt_requested"):
            assert isinstance(case["facts"][key], bool), case["name"]
        assert set(case["expected"]) == {
            "normalized_ratios",
            "remaining",
            "consume",
            "used_after_consume",
            "used_after_refund",
            "budget_verdict",
            "loop_continues",
            "arm_grace_call",
            "exhaustion_reason",
            "budget_warning_needed",
            "warning_notice",
        }, case["name"]
        # The injected warning_ratio is the first normalized probe, as agent_init.py stores it.
        ratios = case["expected"]["normalized_ratios"]
        assert case["facts"]["warning_ratio"] == next(
            (value for value in ratios if value is not None), None
        ), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The inlined helpers keep the real Python source behaviour (no invented API)."""
    # Real normalize_budget_warning_ratio (agent/iteration_budget.py:14-22).
    assert normalize_budget_warning_ratio is real_normalize_budget_warning_ratio
    assert normalize_budget_warning_ratio(None) is None
    assert normalize_budget_warning_ratio(True) is None
    assert normalize_budget_warning_ratio(0) is None
    assert normalize_budget_warning_ratio(1) is None
    assert normalize_budget_warning_ratio(0.5) == 0.5
    assert normalize_budget_warning_ratio("0.5") == 0.5
    assert normalize_budget_warning_ratio("nan") is None
    assert normalize_budget_warning_ratio("inf") is None

    # Real IterationBudget state machine (:29-56).
    budget = IterationBudget(2)
    assert budget.used == 0 and budget.remaining == 2
    assert budget.consume() is True and budget.used == 1
    assert budget.consume() is True and budget.used == 2
    assert budget.consume() is False and budget.remaining == 0
    budget.refund()
    assert budget.used == 1 and budget.remaining == 1

    # Admission decision (turn_iteration_prep.py:406-417).
    assert budget_verdict(2, 2, False) == {"kind": "exhausted", "used": 2}
    assert budget_verdict(2, 2, True) == {"kind": "grace_allowed", "used": 2}
    assert budget_verdict(2, 1, False) == {"kind": "allowed", "used": 2}

    # Exact while predicate (conversation_loop.py:1721) and grace arming (turn_truncation.py:646).
    assert loop_continues(2, 5, 3, False) is True
    assert loop_continues(5, 5, 3, False) is False
    assert loop_continues(2, 5, 0, False) is False
    assert loop_continues(5, 5, 0, True) is True
    assert arm_grace_call(1, 5, 2) is False
    assert arm_grace_call(5, 5, 2) is True
    assert arm_grace_call(1, 5, 0) is True

    # Typed reasons (turn_iteration_prep.py:413, turn_finalizer.py:131-139).
    assert exhaustion_reason(2, 5, 3) is None
    assert exhaustion_reason(2, 5, 0) == "budget_exhausted"
    assert exhaustion_reason(5, 5, 3) == "max_iterations_reached(5/5)"

    # Warning decision (turn_iteration_prep.py:41-99).
    assert SYS_MAXSIZE == 2**63 - 1
    assert KANBAN_FALLBACK_RATIO == 0.9
    assert WARNING_TEMPLATE.format(used=1, maximum=2).startswith(
        "[SYSTEM NOTICE — iteration budget checkpoint] You have used 1 of 2 iterations."
    )
    assert KANBAN_SUFFIX.startswith(" While tools are still available,")
    assert effective_warning_ratio({"warning_ratio": None, "kanban_worker": True}) == 0.9
    assert effective_warning_ratio({"warning_ratio": 0.5, "kanban_worker": True}) == 0.5
    assert budget_warning_needed(
        {
            "max_total": 10,
            "used": 5,
            "grace_call": False,
            "api_call_count": 0,
            "max_iterations": 10,
            "warning_ratio": 0.5,
            "warning_injected": False,
            "kanban_worker": False,
            "interrupt_requested": False,
        }
    ) is True
