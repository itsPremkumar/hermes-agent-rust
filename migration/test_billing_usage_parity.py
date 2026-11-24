"""Fixture-freshness check for the F3 billing-usage Rust parity replay.

The Rust integration test in rust/hermes_providers/tests/billing_usage_parity.rs
replays migration/fixtures/billing_usage.json byte-for-byte. This test keeps the
file honest against the pinned `agent/billing_usage.py`: every expected value is
recomputed from the real pure helpers, with no network, clock or env reads.
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace as NS

from agent import billing_usage as bu
from agent.usage_gauges import WindowGauge

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "billing_usage.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _account(facts: dict):
    window = None
    if facts["window_plan"]:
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


def test_finite_fixture_fresh() -> None:
    for case in _fixtures()["finite"]:
        assert bu._finite(case["value"]) == case["expected"], case["name"]


def test_fmt_usd_fixture_fresh() -> None:
    for case in _fixtures()["fmt_usd"]:
        assert bu._fmt_usd(case["value"]) == case["expected"], case["name"]


def test_renews_fixture_fresh() -> None:
    for case in _fixtures()["renews"]:
        assert bu.format_renews(case["value"]) == case["expected"], case["name"]


def test_bar_fixture_fresh() -> None:
    for case in _fixtures()["bar"]:
        bar = bu.UsageBar(
            kind=case["kind"],
            remaining_usd=case["remaining_usd"],
            total_usd=case["total_usd"],
            spent_usd=case["spent_usd"],
        )
        assert _bar(bar) == case["expected"], case["name"]


def test_model_fixture_fresh() -> None:
    for case in _fixtures()["model"]:
        model = bu.usage_model_from_account(_account(case["facts"]))
        assert _project(model) == case["expected"], case["name"]


def test_wire_fixture_fresh() -> None:
    for case in _fixtures()["wire"]:
        model = bu.usage_model_from_wire(case["wire_input"])
        assert (None if model is None else _project(model)) == case["expected"], case["name"]
        assert bu.usage_model_wire(model) == case["rewire"], case["name"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    counts = {key: len(data[key]) for key in ("finite", "fmt_usd", "renews", "bar", "model", "wire")}
    assert counts == {"finite": 4, "fmt_usd": 3, "renews": 6, "bar": 3, "model": 7, "wire": 2}
    assert sum(counts.values()) == 25
