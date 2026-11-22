"""Python-side freshness guard for the native prompt-cache TTL fixtures.

Re-runs the pinned, real pure helpers imported by
``gen_prompt_cache_ttl_fixtures`` over each recorded literal case and checks
that the route/verdict/coverage/ends/identity/clock/duration results still match
``migration/fixtures/prompt_cache_ttl.json``. The Rust replay is
``rust/hermes_providers/tests/prompt_cache_ttl_parity.rs``.

The generator imports the REAL functions from ``agent.prompt_cache_clock`` (only
its impure ``route_ttl_ceiling`` dependency is replaced with an injected fact),
so a change to that Python module fails this guard until the fixture is
regenerated. This is a freshness check only — it does not build the native crate
or run any LLM. No real user home, config, network or clock is read.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_prompt_cache_ttl_fixtures import CASES, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "prompt_cache_ttl.json"

_FACT_KEYS = (
    "name",
    "route",
    "route_ceiling",
    "has_markers",
    "retention",
    "ctx",
    "refresh",
    "fold",
    "ends",
    "conf",
    "invalid",
    "saved",
    "win",
    "duration",
)
_EXPECTED_KEYS = (
    "is_gpt_56_plus",
    "classify_route",
    "written_tiers",
    "rule_verdict",
    "refresh_restart",
    "refresh_openai",
    "fold_coverage",
    "ends",
    "confidence",
    "invalid_reason",
    "saved_route_changed",
    "cache_certainly_warm",
    "cache_certainly_cold",
    "duration",
)


def test_prompt_cache_ttl_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in _FACT_KEYS:
            assert case[key] == source[key], f"{name}: {key}"

        expected = case["expected"]
        assert set(expected) == set(_EXPECTED_KEYS), name
        assert expected == _expected(source), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, prompts or clock."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["has_markers"], bool), case["name"]
        assert isinstance(case["duration"], (int, float)), case["name"]
        assert isinstance(case["win"]["now"], (int, float)), case["name"]
        assert isinstance(case["invalid"]["generation"], int), case["name"]
        for tier, count in case["ctx"]["write_tiers"]:
            assert isinstance(tier, str) and isinstance(count, int), case["name"]


def test_all_verdict_vocabulary_and_invalid_reasons_are_covered() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    reasons = {case["expected"]["rule_verdict"]["reason"] for case in cases}
    assert {
        "anthropic_usage_split",
        "anthropic_requested",
        "openrouter_honours_ttl",
        "route_ceiling_5m",
        "gateway_requested_5m",
        "gateway_1h_untrusted",
        "openai_write_tier",
        "openai_read_min_30m",
        "openai_min_lifetime",
        "openai_in_memory",
        "openai_24h_retention",
        "implicit_cache",
    } <= reasons
    invalid = {case["expected"]["invalid_reason"] for case in cases}
    assert {
        "session_rotated",
        "storage_unavailable",
        "compacted",
        "route_changed",
        None,
    } == invalid


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
