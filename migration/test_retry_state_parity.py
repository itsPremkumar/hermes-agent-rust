"""Python-side freshness guard for the native retry-state fixtures.

Re-runs the pinned helpers over each recorded literal case and checks the recorded
restart verdict / rebound counters / flag clears / budget refunds / boosted output cap /
route-visit guard decisions still match ``migration/fixtures/retry_state.json``. The Rust
replay is ``rust/hermes_core/tests/retry_state_parity.rs``.

The REAL pinned helpers are imported and executed: ``apply_retry_restarts``
(``agent/turn_iteration_prep.py:437-566``), ``boosted_output_cap``
(``agent/turn_truncation.py:390-405``), ``route_visit``
(``agent/route_verdicts.py:70-73``) and the ``TurnRetryState`` dataclass itself
(``agent/turn_retry_state.py:9-62`` — it defines NO functions; the guards are consumed
by the phase above). Side-effect outcomes are injected by the generator's fake agent,
so this test makes no clock/env/fs/network/LLM read and holds no lock.

Freshness only — no crate build and no tool execution.
"""

from __future__ import annotations

import dataclasses
import json
import sys
from pathlib import Path
from unittest.mock import patch

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import conversation_loop as _loop
from agent import turn_iteration_prep as _prep
from agent import turn_truncation as _trunc
from agent.interrupt_control import interrupted_during_api_call_reason
from agent.route_verdicts import route_visit as real_route_visit
from agent.turn_iteration_prep import apply_retry_restarts
from agent.turn_truncation import boosted_output_cap as real_boosted_output_cap
from agent.turn_retry_state import TurnRetryState
from gen_retry_state_fixtures import (
    CASES,
    _DEFAULTS,
    _Agent,
    _expected,
    _retry,
)

FIXTURE = _HERE / "fixtures" / "retry_state.json"


def test_retry_state_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

        facts = case["facts"]
        retry = _retry(facts)
        agent = _Agent(facts)
        # Recompute the route guard + output-cap ladder from the REAL functions, independently
        # of the generator's inlined reset check (route_verdicts.py:30 / turn_recovery_codex.py:42).
        visit = real_route_visit(agent)
        with patch.object(
            _trunc, "_model_output_limit", return_value=facts["model_output_limit"]
        ):
            cap = real_boosted_output_cap(
                agent, facts["requested_output_cap"], facts["length_continue_retries"]
            )
        assert case["expected"]["route_visit"] == visit, name
        assert case["expected"]["rearmed_route_visit"] == visit + 1, name
        assert case["expected"]["one_shot_visit_spent"] == (
            retry.invalid_encrypted_content_retry_visit == visit
        ), name
        assert case["expected"]["reasoning_visit_spent"] == (
            retry.reasoning_mandatory_retry_visit == visit
        ), name
        assert case["expected"]["boosted_output_cap"] == cap, name
        assert case["expected"]["restart_budget_exceeded"] == (
            facts["restart_count"] + 1 > facts["max_retries"]
        ), name

        if facts["interrupted"] and not (
            facts["restart_redirected"]
            or facts["restart_compressed"]
            or facts["restart_rebuilt"]
        ):
            # The real reason helper is reached through apply_retry_restarts (:493).
            assert case["expected"][
                "turn_exit_reason"
            ] == interrupted_during_api_call_reason(agent), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    expected_fact_keys = set(_DEFAULTS)
    expected_output_keys = {
        "verdict",
        "retry_count",
        "restart_count",
        "api_call_count",
        "current_turn_user_idx",
        "final_response_is_handoff_skip",
        "preflight_compression_blocked",
        "turn_exit_reason",
        "ephemeral_max_output_tokens",
        "restart_redirected_flag",
        "restart_compressed_flag",
        "restart_rebuilt_flag",
        "restart_length_continuation_flag",
        "budget_refunds",
        "restart_budget_exceeded",
        "boosted_output_cap",
        "route_visit",
        "rearmed_route_visit",
        "one_shot_visit_spent",
        "reasoning_visit_spent",
    }
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == expected_fact_keys, case["name"]
        assert set(case["expected"]) == expected_output_keys, case["name"]
        assert case["expected"]["verdict"] in {"continue", "break", "fallthrough"}, (
            case["name"]
        )
        for key in (
            "retry_count",
            "restart_count",
            "api_call_count",
            "max_retries",
            "max_tokens",
            "current_turn_user_idx",
            "raw_route_visit",
        ):
            assert isinstance(case["facts"][key], int), case["name"]
        for key in (
            "restart_redirected",
            "interrupted",
            "restart_compressed",
            "restart_rebuilt",
            "restart_length_continuation",
            "response_is_none",
            "preflight_compression_blocked",
            "final_response_is_empty",
            "handoff_skip_model_call",
        ):
            assert isinstance(case["facts"][key], bool), case["name"]
        # `_drain_pending_redirect()` outcome: a literal correction string, or falsy None/False.
        assert case["facts"]["redirect_unapplied"] is None or isinstance(
            case["facts"]["redirect_unapplied"], (bool, str)
        ), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The ported rules come from real source functions, not an invented API."""
    # turn_retry_state.py is a dataclass, not a helper module: be explicit about that.
    assert not [
        name
        for name, value in vars(sys.modules["agent.turn_retry_state"]).items()
        if callable(value)
        and not isinstance(value, type)
        and getattr(value, "__module__", None) == "agent.turn_retry_state"
        and not name.startswith("__")
    ]
    fields = {f.name for f in dataclasses.fields(TurnRetryState)}
    assert {
        "restart_with_redirected_messages",
        "restart_with_compressed_messages",
        "restart_with_rebuilt_messages",
        "restart_with_length_continuation",
        "invalid_encrypted_content_retry_visit",
        "reasoning_mandatory_retry_visit",
    } <= fields

    # The real route-visit counter and reset (+1) from route_verdicts.py:30, 70-73.
    assert real_route_visit(_Agent({**_DEFAULTS, "raw_route_visit": 7})) == 7
    assert real_route_visit(_Agent({**_DEFAULTS, "raw_route_visit": "not an int"})) == 0

    # The real output-budget ladder from turn_truncation.py:390-405.
    agent = _Agent({**_DEFAULTS, "max_tokens": 4096, "requested_output_cap": None})
    with patch.object(_trunc, "_model_output_limit", return_value=None):
        assert [real_boosted_output_cap(agent, 4096, n) for n in (0, 1, 2)] == [
            4096,
            8192,
            16384,
        ]
    assert _loop._HANDOFF_SKIP_FINAL_RESPONSE.startswith("Context was compacted.")
    assert callable(apply_retry_restarts) and callable(_prep.apply_retry_restarts)
