"""Record F3 billing-view pure-helper fixtures from the pinned Python.

Source of truth (imported, never re-implemented here):
  * agent/billing_view.py -- parse_money, format_money, CardInfo.masked /
    provenance / display, OrgRoleCapability.is_admin / can_change_plan,
    BillingState.can_charge, validate_charge_amount, the sub-structure parsers
    (_parse_card, _parse_payment_method, _parse_monthly_cap, _parse_auto_reload,
    _parse_auto_reload_card, _parse_keep_going_on_credits, parse_org_fields)
    and billing_state_from_payload.

Only deterministic, side-effect-free cases are recorded. No network, no clock,
no env reads, no credentials: every value is a literal injected into the pure
helpers. Regenerate with:
  <__HERMES_TEST_PYTHON> migration/gen_billing_view_fixtures.py
"""

from __future__ import annotations

import json
from decimal import Decimal
from pathlib import Path

from agent import billing_view as bv

OUT = Path(__file__).resolve().parent / "fixtures" / "billing_view.json"


def _wire(value: object) -> str | None:
    """Wire projection used by the TUI serializer: ``None`` or ``str(Decimal)``."""
    return None if value is None else str(value)


def _fmt(value: Decimal | None, *, grouped: bool = False) -> str:
    return bv.format_money(value, grouped=grouped)


def _money_cases() -> list[dict]:
    # value is injected straight into parse_money (server money arrives as a
    # decimal string; int/float are the defensive fallbacks).
    values = [
        ("none", None),
        ("whole_thousands", "1000"),
        ("fractional", "142.5"),
        ("large_grouped", "1234567.891"),
        ("sub_cent", "0.001"),
        ("negative", "-1234.5"),
        ("exponent_form", "1E+3"),
        ("not_money", "not-a-number"),
    ]
    cases = []
    for name, value in values:
        parsed = bv.parse_money(value)
        cases.append({
            "name": name,
            "value": value,
            "expected": {
                "wire": _wire(parsed),
                "display": _fmt(parsed),
                "grouped": _fmt(parsed, grouped=True),
            },
        })
    return cases


def _card_cases() -> list[dict]:
    raws = [
        ("sub_pin_visa", {"brand": "Visa", "last4": "4242", "resolvedVia": "subPin"}),
        ("link_no_number", {"brand": "Link", "last4": ""}),
        ("customer_default", {"brand": "Mastercard", "last4": "1881", "resolvedVia": "customerDefault"}),
        ("unknown_rung", {"brand": "Amex", "last4": "1005", "resolvedVia": "futureRung"}),
    ]
    cases = []
    for name, raw in raws:
        card = bv._parse_card(raw)
        assert card is not None, name
        cases.append({
            "name": name,
            "raw": raw,
            "expected": {
                "masked": card.masked,
                "provenance": card.provenance,
                "display": card.display,
            },
        })
    return cases


def _status_cases() -> list[dict]:
    specs = [
        ("owner_billing_on", "OWNER", None, True),
        ("admin_ccp_revoked", "ADMIN", False, True),
        ("member_ccp_granted", "MEMBER", True, True),
        ("finance_admin_role_fallback", "FINANCE_ADMIN", None, True),
    ]
    cases = []
    for name, role, ccp, enabled in specs:
        state = bv.BillingState(
            logged_in=True,
            role=role,
            can_change_plan_raw=ccp,
            cli_billing_enabled=enabled,
        )
        cases.append({
            "name": name,
            "role": role,
            "can_change_plan": ccp,
            "cli_billing_enabled": enabled,
            "expected": {
                "is_admin": state.is_admin,
                "can_change_plan": state.can_change_plan,
                "can_charge": state.can_charge,
            },
        })
    return cases


def _validate_cases() -> list[dict]:
    specs = [
        ("valid_100", "100", "5", "500"),
        ("empty", "", "5", "500"),
        ("sub_cent", "12.345", "5", "500"),
        ("below_min", "$ 4 ", "5", "500"),
        ("above_max", "501", "5", "500"),
    ]
    cases = []
    for name, raw, low, high in specs:
        result = bv.validate_charge_amount(
            raw,
            min_usd=bv.parse_money(low),
            max_usd=bv.parse_money(high),
        )
        cases.append({
            "name": name,
            "raw": raw,
            "min": low,
            "max": high,
            "expected": {
                "ok": result.ok,
                "amount_wire": _wire(result.amount),
                "error": result.error,
            },
        })
    return cases


def _state_cases() -> list[dict]:
    full = {
        "org": {"id": "org_acme", "slug": "acme", "name": "Acme Inc", "role": "OWNER"},
        "canChangePlan": True,
        "balanceUsd": "142.5",
        "cliBillingEnabled": True,
        "chargePresets": ["10", "25.50", "50"],
        "bounds": {"minUsd": "5", "maxUsd": "500"},
        "card": {"brand": "Visa", "last4": "4242", "resolvedVia": "subPin"},
        "paymentMethod": {"kind": "card", "brand": "Visa", "last4": "4242",
                          "wallet": "visa", "resolvedVia": "subPin"},
        "monthlyCap": {"limitUsd": "200", "spentThisMonthUsd": "57.25",
                       "isDefaultCeiling": True},
        "autoReload": {"enabled": True, "thresholdUsd": "5", "reloadToUsd": "25",
                       "card": {"kind": "distinct", "paymentMethodId": "pm_1",
                                "brand": "Visa", "last4": "1881"}},
        "keepGoingOnCredits": {"enabled": True},
        "portalUrl": "https://portal.example.test/billing",
    }
    minimal = {
        "org": {"role": "member"},
        "cliBillingEnabled": False,
        "paymentMethod": {"kind": "link", "email": "user@example.test"},
        "card": {"brand": "Visa", "last4": "", "resolvedVia": "autoRefill"},
    }
    malformed = {
        "org": "not-a-dict",
        "canChangePlan": "yes",
        "bounds": [],
        "chargePresets": ["7", "bogus", "8.5", None],
        "balanceUsd": True,
        "card": "not-a-dict",
        "paymentMethod": {"kind": "mystery", "resolvedVia": "subPin"},
        "monthlyCap": {"limitUsd": "nope", "spentThisMonthUsd": "9.9"},
        "autoReload": {"enabled": 1, "card": {"kind": "canonical"}},
        "keepGoingOnCredits": {"enabled": "true"},
    }
    recordings = [
        ("full_state", full, "https://portal.example.test/billing?topup=open"),
        ("minimal_state", minimal, None),
        ("malformed_state", malformed, None),
    ]
    cases = []
    for name, payload, portal_url in recordings:
        state = bv.billing_state_from_payload(payload, portal_url=portal_url)
        monthly = state.monthly_cap
        auto = state.auto_reload
        preset_values = list(state.charge_presets)
        cases.append({
            "name": name,
            "payload": payload,
            "portal_url": portal_url,
            "expected": {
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
                "charge_presets_display": [_fmt(p) for p in preset_values],
                "min_wire": _wire(state.min_usd),
                "max_wire": _wire(state.max_usd),
                "keep_going_on_credits": state.keep_going_on_credits,
            },
        })
    return cases


def main() -> None:
    fixtures = {
        "schema": 1,
        "source": "agent/billing_view.py",
        "money": _money_cases(),
        "card": _card_cases(),
        "status": _status_cases(),
        "validate": _validate_cases(),
        "state": _state_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    total = sum(len(fixtures[key]) for key in ("money", "card", "status", "validate", "state"))
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
