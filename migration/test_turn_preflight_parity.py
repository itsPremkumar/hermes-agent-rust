"""Python-side freshness guard for the native turn-preflight fixtures.

Re-runs the pinned helpers/inlined decision slices over each recorded literal case and checks the
pre-API gate verdict, the post-tool compression verdict and the small pure predicates still match
``migration/fixtures/turn_preflight.json``. The Rust replay is
``rust/hermes_core/tests/turn_preflight_parity.rs``.

``_compression_warrants_another_preflight_pass`` and ``_blocked_compress_reason`` are imported
from the REAL pinned source and executed on injected facts; the verdict-bearing functions
(``run_preflight_gate``, ``run_preflight_compression``, ``compress_after_tool_results``,
``_proactive_tool_result_prune``) sleep, persist, append, emit status, call the summariser, read
the clock and mutate the agent, so their pure decision slices are inlined in the generator with
source citations. A change to either fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config, network,
clock or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.conversation_loop import (
    _COMPRESSION_TIMEOUT_FINAL_RESPONSE,
    _HANDOFF_SKIP_FINAL_RESPONSE,
)
from gen_turn_preflight_fixtures import (
    CASES,
    _blocked_reason,
    _expected,
    _warrants_another_pass,
)

FIXTURE = _HERE / "fixtures" / "turn_preflight.json"

FACT_KEYS = {
    "ollama_runtime_context_error",
    "request_pressure_tokens",
    "preflight_threshold",
    "provider_overflow_recovery_pending",
    "last_preflight_pressure",
    "pending_moa_prepared_request",
    "compression_enabled",
    "message_count",
    "compression_attempts",
    "max_compression_attempts",
    "review_fork_first_request_pending",
    "preflight_compression_blocked",
    "defer_preflight",
    "compression_cooldown",
    "should_compress",
    "grown_window",
    "moa_prepared_request",
    "compression_timed_out",
    "messages_unchanged",
    "lock_skipped",
    "transient_blocked",
    "handoff_not_actionable",
    "final_response",
    "api_call_count",
    "compression_timeout_final_response",
    "handoff_skip_final_response",
    "blocked_info_callable",
    "blocked_info_raises",
    "blocked_should_now",
    "blocked_reason",
    "uncompressed_context_length",
    "awaiting_real_usage_after_compression",
    "anchored_tokens",
    "last_prompt_tokens",
    "rough_tokens",
    "post_tool_should_compress",
    "post_tool_handoff_not_actionable",
    "current_turn_user_idx",
    "reanchored_user_idx",
    "checkpoint_required",
    "prune_callable",
    "prune_raises",
    "pruned_n",
    "pruned_is_new",
}

EXPECTED_KEYS = {
    "provider_overflow_preflight",
    "insufficient_progress_block",
    "compression_gate_open",
    "preflight",
    "post_tool",
    "post_tool_real_tokens",
    "proactive_prune_commits",
    "blocked_reason_preflight",
    "blocked_reason_post_tool",
}

PREFLIGHT_KEYS = {
    "action",
    "pending_moa_prepared_request",
    "api_call_count",
    "compression_attempts",
    "final_response",
    "failed",
    "_turn_exit_reason",
    "_compression_timeout_exhausted",
    "_preflight_compression_blocked",
    "_provider_overflow_recovery_pending",
    "_last_preflight_pressure",
    "has_result",
    "result_reason",
    "blocked_compress_reason",
    "uncompressed_overflow_warn",
}

POST_TOOL_KEYS = {
    "end_turn",
    "compression_attempts",
    "final_response",
    "turn_exit_reason",
    "current_turn_user_idx",
    "messages_changed",
    "blocked_compress_reason",
    "real_tokens",
}

BOOL_FACT_KEYS = {
    "provider_overflow_recovery_pending",
    "pending_moa_prepared_request",
    "compression_enabled",
    "review_fork_first_request_pending",
    "preflight_compression_blocked",
    "defer_preflight",
    "compression_cooldown",
    "should_compress",
    "grown_window",
    "moa_prepared_request",
    "compression_timed_out",
    "messages_unchanged",
    "lock_skipped",
    "transient_blocked",
    "handoff_not_actionable",
    "blocked_info_callable",
    "blocked_info_raises",
    "blocked_should_now",
    "awaiting_real_usage_after_compression",
    "post_tool_should_compress",
    "post_tool_handoff_not_actionable",
    "checkpoint_required",
    "prune_callable",
    "prune_raises",
    "pruned_is_new",
}

INT_FACT_KEYS = {
    "request_pressure_tokens",
    "preflight_threshold",
    "message_count",
    "compression_attempts",
    "max_compression_attempts",
    "api_call_count",
    "last_prompt_tokens",
    "rough_tokens",
    "current_turn_user_idx",
    "reanchored_user_idx",
    "pruned_n",
}

OPT_INT_FACT_KEYS = {
    "last_preflight_pressure",
    "uncompressed_context_length",
    "anchored_tokens",
}

ACTIONS = {"fallthrough", "continue", "break", "return"}
RESULT_REASONS = {"", "transient_block", "exhausted"}


def test_turn_preflight_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name
        # The two pivotal predicates are executed by the REAL named pinned helpers.
        assert case["expected"]["insufficient_progress_block"] == (
            case["facts"]["last_preflight_pressure"] is not None
            and case["facts"]["request_pressure_tokens"]
            >= case["facts"]["preflight_threshold"]
            and not _warrants_another_pass(case["facts"])
        ), name
        assert case["expected"]["blocked_reason_preflight"] == _blocked_reason(
            case["facts"], case["facts"]["request_pressure_tokens"], None
        ), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in BOOL_FACT_KEYS:
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        for key in INT_FACT_KEYS:
            assert isinstance(case["facts"][key], int), (case["name"], key)
        for key in OPT_INT_FACT_KEYS:
            value = case["facts"][key]
            assert value is None or isinstance(value, int), (case["name"], key)
        assert isinstance(case["facts"]["ollama_runtime_context_error"], str), case[
            "name"
        ]
        assert isinstance(case["facts"]["final_response"], str), case["name"]
        assert (
            case["facts"]["compression_timeout_final_response"]
            == _COMPRESSION_TIMEOUT_FINAL_RESPONSE
        )
        assert (
            case["facts"]["handoff_skip_final_response"] == _HANDOFF_SKIP_FINAL_RESPONSE
        )

        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert set(case["expected"]["preflight"]) == PREFLIGHT_KEYS, case["name"]
        assert set(case["expected"]["post_tool"]) == POST_TOOL_KEYS, case["name"]
        assert case["expected"]["preflight"]["action"] in ACTIONS, case["name"]
        assert case["expected"]["preflight"]["result_reason"] in RESULT_REASONS, case[
            "name"
        ]
        assert isinstance(case["expected"]["post_tool"]["end_turn"], bool), case["name"]
        assert isinstance(case["expected"]["post_tool"]["real_tokens"], int), case[
            "name"
        ]


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented API)."""
    base = {
        "last_preflight_pressure": 200,
        "request_pressure_tokens": 150,
        "preflight_threshold": 100,
        "blocked_info_callable": False,
        "blocked_info_raises": False,
        "blocked_should_now": False,
        "blocked_reason": None,
    }
    # Real `_compression_warrants_another_preflight_pass` (turn_context.py:495-500): still over
    # threshold AND a >5% cut from the previous pass.
    assert _warrants_another_pass(base) is True
    assert _warrants_another_pass({**base, "request_pressure_tokens": 300}) is False
    assert _warrants_another_pass({**base, "request_pressure_tokens": 50}) is False
    assert _warrants_another_pass({**base, "last_preflight_pressure": 0}) is False

    # Real `_blocked_compress_reason` (turn_context_compaction.py:67-86): no method / raise → None;
    # attempts_exhausted only when a spent count is actually passed with (True, falsy reason).
    assert _blocked_reason(base, 50, None) is None
    assert _blocked_reason({**base, "blocked_info_callable": True}, 50, None) is None
    assert (
        _blocked_reason(
            {**base, "blocked_info_callable": True, "blocked_info_raises": True},
            50,
            None,
        )
        is None
    )
    assert (
        _blocked_reason(
            {**base, "blocked_info_callable": True, "blocked_should_now": True},
            50,
            None,
        )
        is None
    )
    assert (
        _blocked_reason(
            {**base, "blocked_info_callable": True, "blocked_should_now": True}, 50, 2
        )
        == "attempts_exhausted:2"
    )
    assert (
        _blocked_reason(
            {**base, "blocked_info_callable": True, "blocked_reason": "host_timeout"},
            50,
            None,
        )
        == "host_timeout"
    )
    assert _COMPRESSION_TIMEOUT_FINAL_RESPONSE.startswith(
        "Context compression timed out"
    )
    assert _HANDOFF_SKIP_FINAL_RESPONSE.startswith("Context was compacted.")
