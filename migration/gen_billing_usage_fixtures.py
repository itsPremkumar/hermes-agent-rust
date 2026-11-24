"""Record F3 billing-usage pure-helper fixtures from the pinned Python.

Source of truth (imported, never re-implemented here):
  * agent/billing_usage.py -- `_finite`, `_fmt_usd`, `format_renews`, the
    `UsageBar.pct_used` / `fill_fraction` properties, `UsageModel.has_topup`,
    `usage_model_from_account`, `usage_model_wire`, `usage_model_from_wire`.
  * agent/usage_gauges.py -- `WindowGauge`, used only to inject a real
    usage-window fact so `credits_tracker._window_seed_fields` is exercised
    without a clock/env/network read.

Only deterministic, side-effect-free cases are recorded. The two impure inputs
of the Python fold (the portal fetch and the window-seed lookup) are injected as
`logged_in` / `window_plan` booleans. No credentials, no network, no clock and
no env reads: every value below is a literal. Regenerate with:
  <__HERMES_TEST_PYTHON> migration/gen_billing_usage_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace as NS

from agent import billing_usage as bu
from agent.usage_gauges import WindowGauge

OUT = Path(__file__).resolve().parent / "fixtures" / "billing_usage.json"


# ---------------------------------------------------------------------------
# Injected-account adapter (the Rust side receives the same plain facts)
# ---------------------------------------------------------------------------

def _account(facts: dict):
    """Build the account shape `usage_model_from_account` reads, from plain facts."""
    window = None
    if facts["window_plan"]:
        # parse_gauges() short-circuits on a tuple of WindowGauge, so no clock
        # read (no `time.time()` in _plausible_reset_ms) and no network happen.
        window = NS(
            gauges=(WindowGauge(id="day", scope="all", label="Today", used_bp=5000),),
            auto_top_up_enabled=None,
            keep_going_on_credits=None,
            paused_reason=None,
        )
    return NS(
        logged_in=facts["logged_in"],
        paid_service_access_info=NS(
            subscription_credits_remaining=facts["subscription_credits_remaining"],
            purchased_credits_remaining=facts["purchased_credits_remaining"],
            total_usable_credits=facts["total_usable_credits"],
        ),
        subscription=NS(
            plan=facts["plan_name"],
            current_period_end=facts["renews_at"],
            monthly_credits=facts["monthly_credits"],
        ),
        paid_service_access=facts["paid_service_access"],
        usage_window=window,
    )


def _bar(bar) -> dict | None:
    return None if bar is None else {
        "kind": bar.kind,
        "remaining_usd": bar.remaining_usd,
        "total_usd": bar.total_usd,
        "spent_usd": bar.spent_usd,
        "pct_used": bar.pct_used,
        "fill_fraction": bar.fill_fraction,
    }


def _project(model) -> dict:
    """Wire-facing projection of a UsageModel, including its `has_topup` property."""
    return {
        "available": model.available,
        "status": model.status,
        "plan_name": model.plan_name,
        "renews_at": model.renews_at,
        "renews_display": model.renews_display,
        "subscription_remaining_usd": model.subscription_remaining_usd,
        "topup_remaining_usd": model.topup_remaining_usd,
        "total_spendable_usd": model.total_spendable_usd,
        "plan_bar": _bar(model.plan_bar),
        "topup_bar": _bar(model.topup_bar),
        "has_topup": model.has_topup,
    }


# ---------------------------------------------------------------------------
# Case groups
# ---------------------------------------------------------------------------

def _finite_cases() -> list[dict]:
    values = [
        ("none", None),
        ("bool_rejected", True),
        ("string_rejected", "12.5"),
        ("float", 14.5),
    ]
    return [
        {"name": name, "value": value, "expected": bu._finite(value)}
        for name, value in values
    ]


def _fmt_cases() -> list[dict]:
    values = [("none", None), ("grouped", 1234.5), ("negative", -2.5)]
    return [
        {"name": name, "value": value, "expected": bu._fmt_usd(value)}
        for name, value in values
    ]


def _renews_cases() -> list[dict]:
    values = [
        ("none", None),
        ("iso_date", "2026-07-24"),
        ("z_timestamp", "2026-07-24T12:34:56Z"),
        ("short_date", "2026-7-4"),
        ("compact_date", "20260724"),
        ("invalid_date", "2026-13-45"),
    ]
    return [
        {"name": name, "value": value, "expected": bu.format_renews(value)}
        for name, value in values
    ]


def _bar_cases() -> list[dict]:
    specs = [
        ("plan_partial", "plan", 14.0, 20.0, 6.0),
        ("plan_round_half_even", "plan", 2.5, 20.0, 17.5),  # 87.5 -> round 88
        ("topup", "topup", 12.0, 12.0, 0.0),
    ]
    cases = []
    for name, kind, remaining, total, spent in specs:
        bar = bu.UsageBar(kind=kind, remaining_usd=remaining, total_usd=total, spent_usd=spent)
        cases.append({
            "name": name,
            "kind": kind,
            "remaining_usd": remaining,
            "total_usd": total,
            "spent_usd": spent,
            "expected": _bar(bar),
        })
    return cases


def _model_cases() -> list[dict]:
    specs = [
        # name, logged_in, window_plan, sub_rem, top_rem, total, plan, renews,
        #       monthly, paid
        ("logged_out", False, False, None, None, None, None, None, None, None),
        # Booleans are rejected by _finite and an empty plan name is falsy:
        # this single case covers the "no usable data -> free" branch too.
        ("bool_fields_free", True, False, True, False, True, "", None, True, None),
        ("healthy", True, False, 14.0, None, None, "Plus", "2026-07-24", 20.0, None),
        ("low", True, False, 3.4, None, 3.4, "Plus", None, 20.0, None),
        ("topup", True, False, 14.0, 12.0, 26.0, "Plus", None, 20.0, None),
        ("depleted", True, False, 0.0, None, 0.0, "Plus", None, 20.0, False),
        # A usage-window plan keeps `logged_in=True` but has no credit bars.
        ("window_plan", True, True, 14.0, None, 14.0, "Plus", None, 20.0, None),
    ]
    cases = []
    for (name, logged_in, window, sub, top, total, plan, renews, monthly, paid) in specs:
        facts = {
            "logged_in": logged_in,
            "window_plan": window,
            "subscription_credits_remaining": sub,
            "purchased_credits_remaining": top,
            "total_usable_credits": total,
            "plan_name": plan,
            "renews_at": renews,
            "monthly_credits": monthly,
            "paid_service_access": paid,
        }
        model = bu.usage_model_from_account(_account(facts))
        cases.append({"name": name, "facts": facts, "expected": _project(model)})
    return cases


def _healthy_model():
    return bu.usage_model_from_account(_account({
        "logged_in": True,
        "window_plan": False,
        "subscription_credits_remaining": 14.0,
        "purchased_credits_remaining": None,
        "total_usable_credits": None,
        "plan_name": "Plus",
        "renews_at": "2026-07-24",
        "monthly_credits": 20.0,
        "paid_service_access": None,
    }))


def _wire_cases() -> list[dict]:
    wire = bu.usage_model_wire(_healthy_model())
    assert wire is not None
    extended = {**wire, "futureField": "a newer owner's key must be dropped"}
    roundtrip = bu.usage_model_from_wire(extended)
    assert roundtrip is not None
    cases = [
        {
            "name": "healthy_roundtrip",
            "wire_input": extended,
            "expected": _project(roundtrip),
            "rewire": bu.usage_model_wire(roundtrip),
        },
        {
            "name": "null_input",
            "wire_input": None,
            "expected": None,
            "rewire": None,
        },
    ]
    return cases


def main() -> None:
    fixtures = {
        "schema": 1,
        "source": "agent/billing_usage.py",
        "finite": _finite_cases(),
        "fmt_usd": _fmt_cases(),
        "renews": _renews_cases(),
        "bar": _bar_cases(),
        "model": _model_cases(),
        "wire": _wire_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    keys = ("finite", "fmt_usd", "renews", "bar", "model", "wire")
    total = sum(len(fixtures[key]) for key in keys)
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
