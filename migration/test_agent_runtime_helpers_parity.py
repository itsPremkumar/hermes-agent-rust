"""Python-side freshness guard for the native pure runtime-helper fixture.

Re-derives every case from the REAL helpers in ``agent/agent_runtime_helpers.py`` via
``gen_agent_runtime_helpers_fixtures`` (all reads injected as literal facts) and compares against
the committed fixture. A change to any Python body, constant or injected-boundary call shape fails
this guard until the fixture is regenerated. No env, filesystem, clock, network, config, credential
or LLM read happens. The Rust replay is
``rust/hermes_backend/tests/agent_runtime_helpers_parity.rs``.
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

import gen_agent_runtime_helpers_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "agent_runtime_helpers.json"

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"id", "facts", "expected"}
_FACT_KEYS = {
    "content",
    "trajectory_reasoning",
    "think_content",
    "merge_prev",
    "merge_cur",
    "cache_ttl",
    "litellm_provider_lower",
    "litellm_hostname",
    "degenerate_text",
    "degenerate_user_text",
    "tool_turn_messages",
    "trailing_text",
    "duration_text",
    "intent_mode",
    "intent_model",
    "intent_api_mode",
}
_EXPECTED_KEYS = set(gen.EXPECTED_KEYS)
_STRING_FACTS = {
    "think_content",
    "litellm_provider_lower",
    "litellm_hostname",
    "degenerate_text",
    "degenerate_user_text",
    "trailing_text",
    "duration_text",
    "intent_model",
    "intent_api_mode",
}
_ANY_FACTS = {"content", "merge_prev", "merge_cur", "cache_ttl", "intent_mode"}
_MODES = {"all", "off", "codex_only"}


def _recorded() -> dict[str, Any]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    gen._verify_python_contract()
    committed = _recorded()
    assert committed == gen.build_fixture()

    for case in committed["cases"]:
        assert case["expected"] == gen._expected(case["facts"]), case["id"]


def test_case_count_and_schema() -> None:
    data = _recorded()
    cases = data["cases"]
    assert 15 <= len(cases) <= 25
    assert len({case["id"] for case in cases}) == len(cases)
    assert data["schema"] == gen.SCHEMA
    assert data["source"] == gen.SOURCE
    assert "dead-connection slices" in data["partial"]
    assert data["helpers"] == gen.HELPERS
    assert len(data["helpers"]) == 12


def test_fact_shape_allowlist() -> None:
    """Every recorded fact/expectation dict matches the fixed shape exactly."""
    for case in _recorded()["cases"]:
        name = case["id"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name

        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        for key in _STRING_FACTS:
            assert isinstance(facts[key], str), (name, key)
        for key in _ANY_FACTS:
            assert facts[key] is None or isinstance(facts[key], (bool, int, float, str, list, dict)), (name, key)
        assert facts["trajectory_reasoning"] is None or isinstance(
            facts["trajectory_reasoning"], str
        ), name
        rows = facts["tool_turn_messages"]
        assert isinstance(rows, list), name
        for row in rows:
            assert isinstance(row, dict) and set(row) == {"role", "content"}, name
            assert row["role"] in {"system", "user", "assistant", "tool"}, name

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        assert isinstance(expected["flatten_content_text"], str), name
        assert isinstance(expected["trajectory_gpt_prefix"], str), name
        assert isinstance(expected["with_think_block"], str), name
        assert expected["merge_user_content"] is None or isinstance(
            expected["merge_user_content"], (str, list)
        ), name
        for key in (
            "cache_ttl_disabled",
            "litellm_provider_token",
            "litellm_host_token",
            "litellm_route",
            "degenerate_final",
            "trailing_continue_intent",
        ):
            assert isinstance(expected[key], bool), (name, key)
        assert isinstance(expected["tool_results_this_turn"], int) and not isinstance(
            expected["tool_results_this_turn"], bool
        ), name
        assert expected["duration_seconds"] is None or isinstance(
            expected["duration_seconds"], (int, float)
        ), name
        assert expected["intent_ack_mode"] in _MODES, name
        # The route verdict is exactly the OR of the two token verdicts.
        assert expected["litellm_route"] is (
            expected["litellm_provider_token"] or expected["litellm_host_token"]
        ), name


def test_real_helper_rules_are_pinned() -> None:
    """Pivotal rules of the twelve helpers keep their recorded behaviour."""
    by_id = {case["id"]: case["expected"] for case in _recorded()["cases"]}
    assert by_id["baseline"]["trajectory_gpt_prefix"] == ""
    assert by_id["trajectory_reasoning_present"]["trajectory_gpt_prefix"] == (
        "<think>\n  because  \n</think>\n"
    )
    assert by_id["think_block_already_present"]["with_think_block"] == (
        "<think>\nold\n</think>\ntext"
    )
    assert by_id["think_block_added_empty"]["with_think_block"] == (
        "<think>\n</think>\n"
    )
    assert by_id["merge_unmergeable"]["merge_user_content"] is None
    assert by_id["cache_ttl_off"]["cache_ttl_disabled"] is True
    assert by_id["cache_ttl_valid_1h"]["cache_ttl_disabled"] is False
    assert by_id["cache_ttl_bool_false"]["cache_ttl_disabled"] is True
    assert by_id["litellm_provider_token"]["litellm_route"] is True
    assert by_id["litellm_boundary_negative"]["litellm_route"] is False
    assert by_id["degenerate_leading_punct"]["degenerate_final"] is True
    assert by_id["degenerate_unicode_answer"]["degenerate_final"] is False
    assert by_id["tool_results_count"]["tool_results_this_turn"] == 1
    assert by_id["trailing_continue_true"]["trailing_continue_intent"] is True
    assert by_id["baseline"]["trailing_continue_intent"] is False
    assert by_id["duration_components"]["duration_seconds"] == 3723.0
    assert by_id["intent_mode_list_match"]["intent_ack_mode"] == "all"
    assert by_id["intent_mode_codex_auto"]["intent_ack_mode"] == "codex_only"
