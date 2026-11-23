"""Fixture-freshness check for the F3 billing-view Rust parity replay.

The Rust integration test in rust/hermes_providers/tests/billing_view_parity.rs
replays migration/fixtures/billing_view.json byte-for-byte. This test keeps the
file honest against the pinned `agent/billing_view.py`: every expected value is
recomputed from the real pure helpers, with no network, clock or env reads.
"""

from __future__ import annotations

import json
from pathlib import Path

from agent import billing_view as bv

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "billing_view.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _wire(value: object) -> str | None:
    return None if value is None else str(value)


def _fmt(value, *, grouped: bool = False) -> str:
    return bv.format_money(value, grouped=grouped)


def test_money_fixture_fresh() -> None:
    for case in _fixtures()["money"]:
        parsed = bv.parse_money(case["value"])
        assert {
            "wire": _wire(parsed),
            "display": _fmt(parsed),
            "grouped": _fmt(parsed, grouped=True),
        } == case["expected"], case["name"]


def test_card_fixture_fresh() -> None:
    for case in _fixtures()["card"]:
        card = bv._parse_card(case["raw"])
        assert card is not None, case["name"]
        assert {
            "masked": card.masked,
            "provenance": card.provenance,
            "display": card.display,
        } == case["expected"], case["name"]


def test_status_fixture_fresh() -> None:
    for case in _fixtures()["status"]:
        state = bv.BillingState(
            logged_in=True,
            role=case["role"],
            can_change_plan_raw=case["can_change_plan"],
            cli_billing_enabled=case["cli_billing_enabled"],
        )
        assert {
            "is_admin": state.is_admin,
            "can_change_plan": state.can_change_plan,
            "can_charge": state.can_charge,
        } == case["expected"], case["name"]


def test_validate_fixture_fresh() -> None:
    for case in _fixtures()["validate"]:
        result = bv.validate_charge_amount(
            case["raw"],
            min_usd=bv.parse_money(case["min"]),
            max_usd=bv.parse_money(case["max"]),
        )
        assert {
            "ok": result.ok,
            "amount_wire": _wire(result.amount),
            "error": result.error,
        } == case["expected"], case["name"]


def test_state_fixture_fresh() -> None:
    for case in _fixtures()["state"]:
        state = bv.billing_state_from_payload(case["payload"], portal_url=case["portal_url"])
        monthly = state.monthly_cap
        auto = state.auto_reload
        assert {
            "logged_in": state.logged_in,
            "is_admin": state.is_admin,
            "can_change_plan": state.can_change_plan,
            "can_charge": state.can_charge,
            "balance_wire": _wire(state.balance_usd),
            "balance_display": _fmt(state.balance_usd),
            "card_masked": None if state.card is None else state.card.masked,
            "card_provenance": None if state.card is None else state.card.provenance,
            "card_display": None if state.card is None else state.card.display,
            "payment_method_kind": None if state.payment_method is None else state.payment_method.kind,
            "monthly_cap_limit_display": None if monthly is None else _fmt(monthly.limit_usd),
            "auto_reload_threshold_display": None if auto is None else _fmt(auto.threshold_usd),
            "auto_reload_target_display": None if auto is None else _fmt(auto.reload_to_usd),
            "charge_presets_display": [_fmt(p) for p in state.charge_presets],
            "min_wire": _wire(state.min_usd),
            "max_wire": _wire(state.max_usd),
            "keep_going_on_credits": state.keep_going_on_credits,
        } == case["expected"], case["name"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    counts = {key: len(data[key]) for key in ("money", "card", "status", "validate", "state")}
    assert counts == {"money": 8, "card": 4, "status": 4, "validate": 5, "state": 3}
    assert sum(counts.values()) == 24
