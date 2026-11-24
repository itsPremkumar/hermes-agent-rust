"""Python-side freshness guard for the Anthropic thinking-policy Rust replay.

Re-runs the REAL pinned helpers in ``agent/anthropic_thinking_policy.py`` over every
recorded injected-fact case and checks the six outputs still match
``migration/fixtures/anthropic_thinking_policy.json``. The Rust replay is
``rust/hermes_providers/tests/anthropic_thinking_policy_parity.rs``.

The endpoint predicates are injected as literal booleans by the generator (the
policy module looks them up at call time), so this guard reads no env, config,
clock, network, filesystem or credentials. Freshness only -- no crate build.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import anthropic_thinking_policy as policy  # noqa: E402

from gen_anthropic_thinking_policy_fixtures import (  # noqa: E402
    CASES,
    OUT,
    PREDICATE_FACTS,
    _expected,
    _verify_python_contract,
    build_cases,
)

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = {"model", "route", *PREDICATE_FACTS}
_EXPECTED_KEYS = {
    "claude_family_version",
    "model_preserves_prior_thinking",
    "is_off_anthropic",
    "route",
    "route_replays_prior_thinking",
    "native_preserves_prior_thinking",
}
_VERSION_KEYS = {"family", "major", "minor"}
_ROUTES = {"kimi", "deepseek", "native", "minimax", "third_party"}
_FAMILIES = {"opus", "sonnet", "haiku", "fable", "mythos"}


def _recorded() -> list[dict[str, Any]]:
    return json.loads(OUT.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    _verify_python_contract()
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    source = build_cases()
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, src in zip(cases, source):
        name = case["name"]
        assert case["facts"] == src["facts"], f"{name}: facts drifted from generator"
        assert case["expected"] == src["expected"], f"{name}: expected drifted from generator"
        # Independent recompute through the real helpers with injected predicates.
        assert case["expected"] == _expected(case["facts"]), f"{name}: real helpers disagree"


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict -- no live objects or secrets."""
    for case in _recorded():
        name = case["name"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name
        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        assert facts["model"] is None or isinstance(facts["model"], str), name
        assert isinstance(facts["route"], str), name
        for key in PREDICATE_FACTS:
            assert isinstance(facts[key], bool), f"{name}: {key}"

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        version = expected["claude_family_version"]
        assert version is None or set(version) == _VERSION_KEYS, name
        if version is not None:
            assert version["family"] in _FAMILIES, name
            assert isinstance(version["major"], int) and not isinstance(version["major"], bool)
            assert isinstance(version["minor"], int) and not isinstance(version["minor"], bool)
        assert expected["route"] in _ROUTES, name
        for key in _EXPECTED_KEYS - {"claude_family_version", "route"}:
            assert isinstance(expected[key], bool), f"{name}: {key}"


def test_real_helper_rules_are_pinned() -> None:
    """The six real helpers keep their documented semantics (no invented API)."""
    # claude_family_version: snapshot dates stay 4.0, two-digit minors, no match.
    assert policy.claude_family_version("claude-opus-4-20250514") == ("opus", (4, 0))
    assert policy.claude_family_version("claude-opus-4.1") == ("opus", (4, 1))
    assert policy.claude_family_version("claude_opus_4_6") == ("opus", (4, 6))
    assert policy.claude_family_version("claude-3-5-sonnet") is None
    assert policy.claude_family_version(None) is None

    # model_preserves_prior_thinking: per-family thresholds, last-turn-only Claude 3.
    assert policy.model_preserves_prior_thinking("claude-sonnet-4-5") is False
    assert policy.model_preserves_prior_thinking("claude-sonnet-4-6") is True
    assert policy.model_preserves_prior_thinking("claude-haiku-4-5") is False
    assert policy.model_preserves_prior_thinking("claude-haiku-5-5") is True
    assert policy.model_preserves_prior_thinking("claude-fable") is True  # unknown keeps
    assert policy.model_preserves_prior_thinking("claude3-sonnet") is False
    assert policy.model_preserves_prior_thinking(None) is False

    # route_replays_prior_thinking: minimax always, native only for keeping models.
    assert policy.route_replays_prior_thinking("minimax", "gpt-4o") is True
    assert policy.route_replays_prior_thinking("native", "claude-opus-4-6") is True
    assert policy.route_replays_prior_thinking("native", "gpt-4o") is False
    assert policy.route_replays_prior_thinking("deepseek", "claude-opus-4-6") is False

    # First-match-wins route table order is unchanged.
    assert tuple(name for name, _ in policy._ROUTE_RULES) == (
        "kimi",
        "deepseek",
        "native",
        "minimax",
    )
    assert set(policy.SIGNED_REPLAY_ROUTES) == {"native", "minimax"}
