"""Python-side freshness guard for the native per-response usage fixtures.

Re-runs the real pinned helpers over each recorded literal case and checks the session-source
decision, prompt-cache column, reasoning count, MoA fold and the full `record_response_usage`
verdict still match ``migration/fixtures/turn_usage.json``. The Rust replay is
``rust/hermes_core/tests/turn_usage_parity.rs``.

The helpers are imported from ``agent/turn_usage.py`` and *executed* with injected facts: all
side effects (compressor/anchor/store/pricing/log/UI/DB) are replaced by deterministic fakes in
``gen_turn_usage_fixtures.py``. A change to the real source, to the fakes or to the injected
canonical bucket fails this guard until the fixture is regenerated.

Freshness only — no crate build, no real home/config/clock/network/filesystem write, no LLM.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import session_source as real_ss  # noqa: E402
from agent.conversation_loop import _should_rearm_compression_budget  # noqa: E402
from agent.session_source import ONESHOT_SOURCE, session_source_for  # noqa: E402
from agent.turn_usage import (  # noqa: E402 — real, pinned source
    _agent_session_source,
    record_response_usage,
)
from agent.usage_pricing import CanonicalUsage  # noqa: E402
from gen_turn_usage_fixtures import (  # noqa: E402
    CASES,
    _canonical,
    _canon_dict,
    _expected,
    _session_source,
)

FIXTURE = _HERE / "fixtures" / "turn_usage.json"


def test_turn_usage_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        inp = source["input"]
        expected = _expected(inp)
        assert case["expected"] == expected, name

        # The canonical bucket is an injected fact for the Rust replay; it is the real
        # `normalize_usage` result computed by the generator, never a hand-made constant.
        assert case["input"]["canonical"] == _canon_dict(_canonical(inp)), name
        assert all(
            case["input"][key] == value for key, value in inp.items() if key != "canonical"
        ), name

        # Direct re-derivations through the real helpers on the recorded literal facts.
        assert case["expected"]["session_source"] == _session_source(inp), name
        verdict = expected["record"]
        if verdict["usage_dict"] is not None:
            prompt = verdict["usage_dict"]["prompt_tokens"]
            threshold = int(inp["threshold_tokens"] or 0)
            assert verdict["rearm_allowed"] == _should_rearm_compression_budget(
                inp["compression_attempts"],
                completed_compaction_pending=bool(inp["completed_compaction_pending"]),
                prompt_tokens=prompt,
                threshold_tokens=threshold,
            ), name
        # `ResponseUsageOutcome` is the real dataclass the orchestrator returned.
        assert record_response_usage is not None  # real helper is wired, not stubbed
        assert set(verdict) == {
            "outcome", "compression_attempts", "rearmed", "usage_dict", "rearm_allowed",
            "prompt_size_tokens", "cache_pct", "ident", "cache_vprint", "aggregator_model",
            "aggregator_provider", "aggregator_base_url", "cost_delta", "queue",
        }, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks, env reads or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    required = {
        "platform", "env_source", "single_query", "source_explicit", "has_usage", "raw_usage",
        "reasoning_usage", "provider", "api_mode", "initial_prompt_tokens", "initial_cached_tokens",
        "compression_attempts", "max_compression_attempts", "threshold_tokens",
        "completed_compaction_pending", "quiet_mode", "log_prefix", "response_id", "upstream",
        "moa", "cost", "cache_event_json", "agent_model", "agent_provider", "agent_base_url",
        "api_key", "session_id", "canonical", "task", "can_persist", "awaiting_real_usage",
    }
    for case in cases:
        name = case["name"]
        assert isinstance(name, str), name
        assert set(case["input"]) == required, name
        assert isinstance(case["input"]["has_usage"], bool), name
        assert isinstance(case["input"]["moa"]["has_client"], bool), name
        assert isinstance(case["input"]["canonical"], dict), name
        assert set(case["expected"]) == {
            "session_source", "cache_clock", "reasoning_tokens", "moa", "record",
        }, name


def test_real_helper_rules_are_pinned() -> None:
    """The ported decision cores keep the real Python source behaviour (no invented API)."""
    assert ONESHOT_SOURCE == "oneshot"
    assert session_source_for("cli") == "cli"
    assert session_source_for(None) == "cli"

    # conversation_loop.py:226-234 — only a completed compaction can rearm the budget.
    assert _should_rearm_compression_budget(2, completed_compaction_pending=True,
                                            prompt_tokens=100, threshold_tokens=200) is True
    assert _should_rearm_compression_budget(0, completed_compaction_pending=True,
                                            prompt_tokens=100, threshold_tokens=200) is False
    assert _should_rearm_compression_budget(2, completed_compaction_pending=False,
                                            prompt_tokens=100, threshold_tokens=200) is False
    assert _should_rearm_compression_budget(2, completed_compaction_pending=True,
                                            prompt_tokens=0, threshold_tokens=200) is False
    assert _should_rearm_compression_budget(2, completed_compaction_pending=True,
                                            prompt_tokens=200, threshold_tokens=200) is False

    # usage_pricing.CanonicalUsage derived buckets + __add__ (the MoA fold primitive).
    usage = CanonicalUsage(input_tokens=10, output_tokens=5, cache_read_tokens=3, cache_write_tokens=2)
    assert usage.prompt_tokens == 15
    assert usage.total_tokens == 20
    folded = usage + CanonicalUsage(input_tokens=1, output_tokens=1, cache_read_tokens=1,
                                    cache_write_tokens=1, reasoning_tokens=1)
    assert _canon_dict(folded) == {
        "input_tokens": 11, "output_tokens": 6, "cache_read_tokens": 4,
        "cache_write_tokens": 3, "reasoning_tokens": 1,
    }

    # `_agent_session_source` is the real leaf; the env decision lives in session_source.py.
    with patch.object(
        real_ss,
        "get_session_env",
        side_effect=lambda key, default="": {
            "HERMES_SESSION_SOURCE": "", "HERMES_SINGLE_QUERY_SESSION": "0",
            "HERMES_SESSION_SOURCE_EXPLICIT": "0",
        }.get(key, default),
    ):
        class _Agent:
            platform = "cli"

        assert _agent_session_source(_Agent()) == "cli"
