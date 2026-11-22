"""Record F3 usage/cost/anchor pure-helper fixtures from the pinned Python.

Sources of truth (all imported, never re-implemented here):
  * agent/usage_pricing.py  -- normalize_usage, estimate_usage_cost,
    format_cost_label, PricingEntry and the official-docs snapshot table
  * agent/usage_anchor.py   -- capture_usage_anchor, _anchor_matches,
    message_fingerprint, _priced_prefix_fingerprint
  * agent/turn_usage.py     -- the canonical-bucket fold around normalize_usage
    (its pure core; the stateful agent/DB/logging half is not exercised)

No network, no clock, no config reads: price resolution is patched with an
injected PricingEntry so estimate_usage_cost runs only its arithmetic half.

Regenerate with:
  <__HERMES_TEST_PYTHON> migration/gen_usage_ledger_fixtures.py
"""

from __future__ import annotations

import json
from decimal import Decimal
from pathlib import Path
from unittest import mock

from agent import usage_anchor as ua
from agent import usage_pricing as up

OUT = Path(__file__).resolve().parent / "fixtures" / "usage_ledger.json"


def _entry_meta(entry: up.PricingEntry | None, *, included: bool = False) -> dict:
    """The already-resolved rates the Rust side receives via its PriceTable."""
    if included:
        return {"included_route": True}
    assert entry is not None
    meta: dict = {}
    for key, attr in (
        ("input", "input_cost_per_million"),
        ("output", "output_cost_per_million"),
        ("cache_read", "cache_read_cost_per_million"),
        ("cache_write", "cache_write_cost_per_million"),
        ("request", "request_cost"),
        ("input_above", "input_cost_per_million_above"),
        ("output_above", "output_cost_per_million_above"),
        ("cache_read_above", "cache_read_cost_per_million_above"),
        ("cache_write_above", "cache_write_cost_per_million_above"),
    ):
        value = getattr(entry, attr)
        meta[key] = None if value is None else str(value)
    meta["tier_threshold_tokens"] = entry.tier_threshold_tokens
    return meta


def _cost(model: str, usage: up.CanonicalUsage, entry: up.PricingEntry | None, *,
          provider: str = "openai", included: bool = False) -> up.CostResult:
    """Run the real pinned estimate_usage_cost with resolution functions injected."""
    route = up.BillingRoute(
        provider=provider, model=model, base_url="",
        billing_mode="subscription_included" if included else "official_docs_snapshot",
    )
    with mock.patch.object(up, "resolve_billing_route", return_value=route), \
            mock.patch.object(up, "get_pricing_entry", return_value=None if included else entry), \
            mock.patch("providers.get_provider_profile", return_value=None):
        return up.estimate_usage_cost(model, usage, provider=provider)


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


def _normalize_cases() -> list[dict]:
    cases: list[dict] = []

    def add(name: str, raw: dict, provider: str | None = None,
            api_mode: str | None = None) -> None:
        canonical = up.normalize_usage(raw, provider=provider, api_mode=api_mode)
        cases.append({
            "name": name,
            "response": raw,
            "provider": provider,
            "api_mode": api_mode,
            "expected": _usage_fields(canonical),
        })

    add("chat_openai_documented_fields", {
        "prompt_tokens": 1000, "completion_tokens": 40,
        "prompt_tokens_details": {"cached_tokens": 200, "cache_write_tokens": 50},
        "completion_tokens_details": {"reasoning_tokens": 7},
    }, "openai", "chat_completions")
    add("chat_fallback_input_output", {
        "input_tokens": 640, "output_tokens": 90,
    }, "custom", None)
    add("chat_top_level_cache_read_fallback", {
        "prompt_tokens": 500, "completion_tokens": 30,
        "cache_read_input_tokens": 120, "cache_creation_input_tokens": 25,
    }, None, None)
    add("chat_deepseek_hit_tokens", {
        "prompt_tokens": 900, "completion_tokens": 10,
        "prompt_cache_hit_tokens": 300,
    }, "deepseek", None)
    add("chat_kimi_cached_tokens", {
        "prompt_tokens": 700, "completion_tokens": 20, "cached_tokens": 150,
    }, None, None)
    add("anthropic_messages_with_ttl", {
        "input_tokens": 320, "output_tokens": 75,
        "cache_read_input_tokens": 100, "cache_creation_input_tokens": 60,
        "cache_creation": {"ephemeral_5m_input_tokens": 40, "ephemeral_1h_input_tokens": 20},
        "output_tokens_details": {"thinking_tokens": 33},
    }, "anthropic", "anthropic_messages")
    add("codex_responses_documented", {
        "input_tokens": 1200, "output_tokens": 240,
        "input_tokens_details": {"cached_tokens": 300, "cache_write_tokens": 80,
                                 "cache_write_tokens_details": {"ttl_30m_tokens": 60,
                                                                "ttl_12h_tokens": 20}},
        "output_tokens_details": {"reasoning_tokens": 55},
    }, "openai", "codex_responses")
    add("codex_responses_fallbacks", {
        "input_tokens": 800, "completion_tokens": 60,
        "input_tokens_details": {"cache_creation_tokens": 45},
        "completion_tokens_details": {"reasoning_tokens": 12},
    }, None, "codex_responses")
    add("empty_and_null", {}, None, None)
    add("clamped_and_unparseable", {
        "prompt_tokens": -5, "completion_tokens": "not-an-int",
        "input_tokens": 90, "output_tokens": 11,
        "cache_read_input_tokens": -3,
        "output_tokens_details": {"reasoning_tokens": 4},
    }, None, None)
    return cases


def _price_cases() -> list[dict]:
    cases: list[dict] = []
    gpt4o = up._OFFICIAL_DOCS_PRICING[("openai", "gpt-4o")]
    opus = up._OFFICIAL_DOCS_PRICING[("anthropic", "claude-opus-4-6")]
    flash = up._OFFICIAL_DOCS_PRICING[("deepseek", "deepseek-flash")]
    astra = up._OFFICIAL_DOCS_PRICING[("openai", "gpt-6-astra")]
    request_fee = up.PricingEntry(
        input_cost_per_million=Decimal("1.00"),
        output_cost_per_million=Decimal("2.00"),
        request_cost=Decimal("0.25"),
        source="provider_models_api",
    )
    missing_cache = up.PricingEntry(
        input_cost_per_million=Decimal("1.00"),
        output_cost_per_million=Decimal("2.00"),
        source="official_docs_snapshot",
    )

    def add(name: str, raw: dict, entry: up.PricingEntry | None,
            *, provider: str = "openai", api_mode: str | None = None,
            model: str = "m", included: bool = False) -> None:
        usage = up.normalize_usage(raw, provider=provider, api_mode=api_mode)
        result = _cost(model, usage, entry, provider=provider, included=included)
        cases.append({
            "name": name,
            "usage": raw,
            "provider": provider,
            "api_mode": api_mode,
            "price": _entry_meta(entry, included=included),
            "expected": {
                "amount_usd": None if result.amount_usd is None else str(result.amount_usd),
                "label": result.label,
                "status": result.status,
            },
        })

    add("gpt4o_chat_cache", {
        "prompt_tokens": 1000, "completion_tokens": 40,
        "prompt_tokens_details": {"cached_tokens": 200},
    }, gpt4o)
    add("opus_anthropic_cache", {
        "input_tokens": 400, "output_tokens": 120,
        "cache_read_input_tokens": 250, "cache_creation_input_tokens": 75,
    }, opus, provider="anthropic", api_mode="anthropic_messages", model="claude-opus-4-6")
    add("deepseek_subcent_label", {
        "prompt_tokens": 100, "completion_tokens": 40,
    }, flash, provider="deepseek", model="deepseek-flash")
    add("astra_above_context_tier", {
        "prompt_tokens": 300000, "completion_tokens": 500,
        "prompt_tokens_details": {"cached_tokens": 1000},
    }, astra, model="gpt-6-astra")
    add("request_fee_entry", {
        "prompt_tokens": 100, "completion_tokens": 10,
    }, request_fee, provider="custom")
    add("subscription_included", {
        "prompt_tokens": 5000, "completion_tokens": 500,
    }, None, provider="openai-codex", included=True)
    add("unknown_missing_cache_read_rate", {
        "prompt_tokens": 100, "completion_tokens": 10,
        "prompt_tokens_details": {"cached_tokens": 20},
    }, missing_cache, provider="custom")
    add("zero_usage", {}, gpt4o)
    return cases


def _aggregate_cases() -> list[dict]:
    gpt4o = up._OFFICIAL_DOCS_PRICING[("openai", "gpt-4o")]
    opus = up._OFFICIAL_DOCS_PRICING[("anthropic", "claude-opus-4-6")]
    missing_cache = up.PricingEntry(
        input_cost_per_million=Decimal("1.00"),
        output_cost_per_million=Decimal("2.00"),
        source="official_docs_snapshot",
    )
    specs = [
        ("three_chat_rounds", [
            ({"prompt_tokens": 1000, "completion_tokens": 40,
              "prompt_tokens_details": {"cached_tokens": 200}}, gpt4o, "openai", None, "m"),
            ({"prompt_tokens": 1200, "completion_tokens": 80,
              "prompt_tokens_details": {"cached_tokens": 60}}, gpt4o, "openai", None, "m"),
            ({"prompt_tokens": 1500, "completion_tokens": 20}, gpt4o, "openai", None, "m"),
        ]),
        ("mixed_provider_rounds", [
            ({"input_tokens": 400, "output_tokens": 70,
              "cache_read_input_tokens": 100, "cache_creation_input_tokens": 50,
              "cache_creation": {"ephemeral_1h_input_tokens": 50}},
             opus, "anthropic", "anthropic_messages", "claude-opus-4-6"),
            ({"input_tokens": 600, "output_tokens": 90,
              "input_tokens_details": {"cached_tokens": 120}},
             gpt4o, "openai", "codex_responses", "m"),
        ]),
        ("round_with_unknown_price", [
            ({"prompt_tokens": 100, "completion_tokens": 20},
             gpt4o, "openai", None, "m"),
            ({"prompt_tokens": 100, "completion_tokens": 20,
              "prompt_tokens_details": {"cached_tokens": 30}},
             missing_cache, "custom", None, "m"),
        ]),
    ]

    cases: list[dict] = []
    for name, rounds in specs:
        calls = []
        total_usage = up.CanonicalUsage(request_count=0)
        total_amount = Decimal(0)
        priced_calls = 0
        for raw, entry, provider, api_mode, model in rounds:
            usage = up.normalize_usage(raw, provider=provider, api_mode=api_mode)
            cost = _cost(model, usage, entry, provider=provider)
            calls.append({
                "usage": raw, "provider": provider, "api_mode": api_mode,
                "price": _entry_meta(entry),
            })
            total_usage += usage
            if cost.amount_usd is not None:
                total_amount += cost.amount_usd
                priced_calls += 1
        cases.append({
            "name": name,
            "calls": calls,
            "expected": {
                "usage": _usage_fields(total_usage),
                "amount_usd": str(total_amount),
                "priced_calls": priced_calls,
                "total_calls": len(rounds),
            },
        })
    return cases


def _anchor_cases() -> list[dict]:
    base = [
        {"role": "system", "content": "you are helpful"},
        {"role": "user", "content": "hello"},
        {"role": "assistant", "content": "hi there"},
    ]
    rewritten = [dict(base[0], content="you are a different assistant"), *base[1:]]
    appended = [*base, {"role": "assistant", "content": "the reply"},
                {"role": "tool", "content": "tool result"}]

    cases: list[dict] = []
    specs = [
        ("live_identical", 1200, 50, base, base),
        ("live_with_delta", 1200, 50, base, appended),
        ("stale_after_compaction", 1200, 50, base, rewritten),
        ("no_capture_zero_prompt", 0, 50, base, base),
    ]
    for name, prompt, completion, messages, probe in specs:
        captured = ua.capture_usage_anchor(prompt, completion, messages)
        anchor = captured
        if anchor is None:
            decision = "unanchored"
            probe_matches = False
        else:
            probe_matches = ua._anchor_matches(probe, anchor)
            decision = "live" if probe_matches else "stale"
        cases.append({
            "name": name,
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "messages": messages,
            "probe_messages": probe,
            "anchor": anchor,
            "captured": captured,
            "capture_matches": bool(captured and ua._anchor_matches(messages, captured)),
            "probe_matches": probe_matches,
            "expected_decision": decision,
        })
    return cases


def main() -> None:
    fixtures = {
        "normalize": _normalize_cases(),
        "price": _price_cases(),
        "aggregate": _aggregate_cases(),
        "anchor": _anchor_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in fixtures.values())} cases)")


if __name__ == "__main__":
    main()
