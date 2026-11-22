"""Fixture-freshness check for the F3 usage/cost/anchor Rust parity replay.

The Rust integration test in rust/hermes_providers/tests/usage_ledger_parity.rs
replays migration/fixtures/usage_ledger.json byte-for-byte. This test keeps that
file honest against the pinned Python sources (usage_pricing / usage_anchor /
turn_usage) with price lookup patched to an injected entry.
"""

from __future__ import annotations

import json
from decimal import Decimal
from pathlib import Path
from unittest import mock

from agent import usage_anchor as ua
from agent import usage_pricing as up

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "usage_ledger.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _usage_fields(usage: up.CanonicalUsage) -> dict:
    return {
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_read_tokens": usage.cache_read_tokens,
        "cache_write_tokens": usage.cache_write_tokens,
        "reasoning_tokens": usage.reasoning_tokens,
        "request_count": usage.request_count,
        "prompt_tokens": usage.prompt_tokens,
        "total_tokens": usage.total_tokens,
        "cache_write_by_ttl": [list(pair) for pair in usage.cache_write_by_ttl],
    }


_RATES = (
    ("input_cost_per_million", "input"),
    ("output_cost_per_million", "output"),
    ("cache_read_cost_per_million", "cache_read"),
    ("cache_write_cost_per_million", "cache_write"),
    ("request_cost", "request"),
    ("input_cost_per_million_above", "input_above"),
    ("output_cost_per_million_above", "output_above"),
    ("cache_read_cost_per_million_above", "cache_read_above"),
    ("cache_write_cost_per_million_above", "cache_write_above"),
)


def _entry_from_meta(meta: dict) -> up.PricingEntry:
    rates = {
        attr: None if meta.get(key) is None else Decimal(meta[key])
        for attr, key in _RATES
    }
    return up.PricingEntry(
        **rates, tier_threshold_tokens=meta.get("tier_threshold_tokens"),
        source="official_docs_snapshot",
    )


def _cost(model: str, usage: up.CanonicalUsage, meta: dict, provider: str) -> up.CostResult:
    included = bool(meta.get("included_route"))
    entry = None if included else _entry_from_meta(meta)
    route = up.BillingRoute(provider=provider, model=model, base_url="",
                            billing_mode="subscription_included" if included else "official_docs_snapshot")
    with mock.patch.object(up, "resolve_billing_route", return_value=route), \
            mock.patch.object(up, "get_pricing_entry", return_value=entry), \
            mock.patch("providers.get_provider_profile", return_value=None):
        return up.estimate_usage_cost(model, usage, provider=provider)


def test_normalize_fixture_fresh() -> None:
    for case in _fixtures()["normalize"]:
        canonical = up.normalize_usage(case["response"], provider=case["provider"],
                                       api_mode=case["api_mode"])
        assert _usage_fields(canonical) == case["expected"], case["name"]


def test_price_fixture_fresh() -> None:
    for case in _fixtures()["price"]:
        usage = up.normalize_usage(case["usage"], provider=case["provider"],
                                   api_mode=case["api_mode"])
        result = _cost("m", usage, case["price"], case["provider"])
        assert {
            "amount_usd": None if result.amount_usd is None else str(result.amount_usd),
            "label": result.label,
            "status": result.status,
        } == case["expected"], case["name"]


def test_aggregate_fixture_fresh() -> None:
    for case in _fixtures()["aggregate"]:
        total_usage = up.CanonicalUsage(request_count=0)
        total_amount = Decimal(0)
        priced = 0
        for call in case["calls"]:
            usage = up.normalize_usage(call["usage"], provider=call["provider"],
                                       api_mode=call["api_mode"])
            result = _cost("m", usage, call["price"], call["provider"])
            total_usage += usage
            if result.amount_usd is not None:
                total_amount += result.amount_usd
                priced += 1
        assert _usage_fields(total_usage) == case["expected"]["usage"], case["name"]
        assert str(total_amount) == case["expected"]["amount_usd"], case["name"]
        assert priced == case["expected"]["priced_calls"], case["name"]
        assert len(case["calls"]) == case["expected"]["total_calls"], case["name"]


def test_anchor_fixture_fresh() -> None:
    for case in _fixtures()["anchor"]:
        captured = ua.capture_usage_anchor(case["prompt_tokens"],
                                           case["completion_tokens"], case["messages"])
        assert captured == case["captured"], case["name"]
        assert bool(captured and ua._anchor_matches(case["messages"], captured)) == \
            case["capture_matches"], case["name"]
        anchor = case["anchor"]
        matches = bool(anchor and ua._anchor_matches(case["probe_messages"], anchor))
        assert matches == case["probe_matches"], case["name"]
        decision = "unanchored" if anchor is None else ("live" if matches else "stale")
        assert decision == case["expected_decision"], case["name"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    assert len(data["normalize"]) == 10
    assert len(data["price"]) == 8
    assert len(data["aggregate"]) == 3
    assert len(data["anchor"]) == 4
    assert sum(len(v) for v in data.values()) == 25
