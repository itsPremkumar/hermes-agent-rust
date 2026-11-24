"""Python-side freshness guard for the native agent-init-fallback fixtures.

Re-runs the pinned helpers in ``agent/agent_init_fallback.py`` over each recorded literal case and
checks the normalized chain, legacy attribute, banner, preserved activation flag and api-mode
recompute still match ``migration/fixtures/agent_init_fallback.json``. The Rust replay is
``rust/hermes_core/tests/agent_init_fallback_parity.rs``.

``_fallback_entries`` is imported from the REAL pinned source; the two side-effecting functions
(``_init_fallback_chain``, ``recompute_init_fallback_api_mode``) are driven with a local agent and
injected collaborators by the generator, which is imported here so a source change fails this
guard until the fixture is regenerated.

Freshness only — no crate build, no network, clock, env, filesystem writes beyond reading the
fixture, real agent, credential refresh, tool execution or LLM.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.agent_init_fallback as aif  # noqa: E402
from gen_agent_init_fallback_fixtures import CASES, _drive, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "agent_init_fallback.json"

FACT_KEYS = {
    "fallback_model",
    "quiet_mode",
    "prior_fallback_activated",
    "detection_succeeded",
    "resolved_api_mode",
    "primary_api_mode",
    "has_transport_cache",
}

EXPECTED_KEYS = {
    "entries",
    "legacy_fallback_model",
    "fallback_activated",
    "notice",
    "api_mode",
    "transport_cache_cleared",
}


def test_agent_init_fallback_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        facts = case["facts"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name
        assert case["expected"] == _drive(facts), name

        entries = case["expected"]["entries"]
        assert entries == aif._fallback_entries(facts["fallback_model"]), name
        assert case["expected"]["legacy_fallback_model"] == (
            entries[0] if entries else None
        ), name

        # The banner rule (agent_init_fallback.py:35-40), pinned independently of the generator.
        if not entries or facts["quiet_mode"]:
            assert case["expected"]["notice"] == "", name
        elif len(entries) == 1:
            assert case["expected"]["notice"] == (
                f"🔄 Fallback model: {entries[0]['model']} ({entries[0]['provider']})\n"
            ), name
        else:
            labels = " → ".join(f"{f['model']} ({f['provider']})" for f in entries)
            assert case["expected"]["notice"] == (
                f"🔄 Fallback chain ({len(entries)} providers): {labels}\n"
            ), name

        # The api-mode recompute rule (:55-62).
        expected_mode = (
            facts["resolved_api_mode"]
            if facts["detection_succeeded"]
            else facts["primary_api_mode"]
        )
        assert case["expected"]["api_mode"] == expected_mode, name
        assert case["expected"]["transport_cache_cleared"] == (
            facts["detection_succeeded"] and facts["has_transport_cache"]
        ), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks, live objects or secrets."""
    raw = FIXTURE.read_text(encoding="utf-8").lower()
    assert "sk-" not in raw
    assert "api_key" not in raw
    assert "secret" not in raw

    cases = json.loads(raw)
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in (
            "quiet_mode",
            "prior_fallback_activated",
            "detection_succeeded",
            "has_transport_cache",
        ):
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        for key in ("resolved_api_mode", "primary_api_mode"):
            assert isinstance(case["facts"][key], str), (case["name"], key)
        entries = case["expected"]["entries"]
        assert isinstance(entries, list), case["name"]
        for entry in entries:
            assert isinstance(entry, dict), case["name"]
        legacy = case["expected"]["legacy_fallback_model"]
        assert legacy is None or isinstance(legacy, dict), case["name"]
        assert isinstance(case["expected"]["notice"], str), case["name"]
        assert isinstance(case["expected"]["api_mode"], str), case["name"]
        assert isinstance(case["expected"]["fallback_activated"], bool), case["name"]
        assert isinstance(case["expected"]["transport_cache_cleared"], bool), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The Rust slice keeps the real Python helper's behaviour (no invented API)."""
    entries = aif._fallback_entries
    assert entries({"provider": "p", "model": "m"}) == [{"provider": "p", "model": "m"}]
    assert entries([{"provider": "p", "model": "m"}]) == [{"provider": "p", "model": "m"}]
    assert entries([]) == []
    assert entries(None) == []
    assert entries("p/m") == []
    assert entries(7) == []
    assert entries({"provider": "p"}) == []
    assert entries({"model": "m"}) == []
    assert entries({"provider": "", "model": "m"}) == []
    assert entries({"provider": "p", "model": ""}) == []
    assert entries({"provider": None, "model": "m"}) == []
    assert entries({"provider": 0, "model": "m"}) == []
    assert entries([None, "bad", {"provider": "p", "model": "m"}]) == [
        {"provider": "p", "model": "m"}
    ]
    assert entries({"provider": "p", "model": "m", "api_mode": "codex_responses"}) == [
        {"provider": "p", "model": "m", "api_mode": "codex_responses"}
    ]
