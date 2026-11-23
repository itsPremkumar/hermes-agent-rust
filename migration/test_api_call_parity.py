"""Python-side freshness guard for the native API-call fixtures.

Re-runs the pinned helpers/inlined decision slices over each recorded literal case and checks the
streaming call-gate, request-shaping ``call_role``, post-call redirect decision, mid-call interrupt
decision and Nous rate-limit gate still match ``migration/fixtures/api_call.json``. The Rust replay
is ``rust/hermes_core/tests/api_call_parity.rs``.

``_should_stream``, ``INTERRUPT_WAITING_FOR_MODEL_PREFIX`` and ``REPETITION_LOOP_INTERRUPTED`` are
imported from the REAL pinned source; the three verdict-bearing functions (``perform_api_call``,
``handle_api_interrupt``, ``nous_rate_limit_guard``) sleep, persist, append, activate fallbacks and
read the clock, so their pure decision slices are inlined in the generator with source citations.
A change to either fails this guard until the fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config, network,
clock or lock held across calls.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.conversation_loop import INTERRUPT_WAITING_FOR_MODEL_PREFIX  # noqa: E402
from agent.repetition_guard import REPETITION_LOOP_INTERRUPTED  # noqa: E402
from agent.turn_api_call import _should_stream as real_should_stream  # noqa: E402
from gen_api_call_fixtures import (  # noqa: E402
    CASES,
    _expected,
    _real_should_stream,
)

FIXTURE = _HERE / "fixtures" / "api_call.json"

FACT_KEYS = {
    "disable_streaming",
    "base_url",
    "provider",
    "supports_streaming",
    "is_external_process_provider",
    "has_stream_consumers",
    "is_mock_client",
    "is_subagent",
    "fallback_index",
    "redirect_crossed_response",
    "pending_redirect",
    "clear_interrupt_preserve_redirect_succeeded",
    "interrupted",
    "partial_text",
    "runaway_repetition",
    "api_elapsed",
    "repetition_marker",
    "interrupt_prefix",
    "prior_final_response",
    "nous_rate_limit_active",
    "fallback_activation_succeeded",
    "retry_count",
    "compression_attempts",
}

EXPECTED_KEYS = {
    "should_stream",
    "call_role",
    "perform_api_call",
    "handle_api_interrupt",
    "nous_rate_guard",
}

BOOL_FACT_KEYS = {
    "disable_streaming",
    "is_external_process_provider",
    "has_stream_consumers",
    "is_mock_client",
    "is_subagent",
    "redirect_crossed_response",
    "pending_redirect",
    "clear_interrupt_preserve_redirect_succeeded",
    "interrupted",
    "runaway_repetition",
    "nous_rate_limit_active",
    "fallback_activation_succeeded",
}

INT_FACT_KEYS = {"fallback_index", "retry_count", "compression_attempts"}

VERDICTS = {"fallthrough", "break", "return"}
ROLES = {"primary", "fallback", "delegated"}


def test_api_call_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name
        # The pivotal gate is executed by the REAL named helper on injected facts.
        assert case["expected"]["should_stream"] is _real_should_stream(case["facts"]), name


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
        assert isinstance(case["facts"]["api_elapsed"], float), case["name"]
        assert case["facts"]["supports_streaming"] in (None, True, False), case["name"]
        assert case["facts"]["repetition_marker"] == REPETITION_LOOP_INTERRUPTED, case["name"]
        assert case["facts"]["interrupt_prefix"] == INTERRUPT_WAITING_FOR_MODEL_PREFIX, case["name"]

        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert isinstance(case["expected"]["should_stream"], bool), case["name"]
        assert case["expected"]["call_role"] in ROLES, case["name"]
        for key in ("perform_api_call", "handle_api_interrupt", "nous_rate_guard"):
            assert case["expected"][key]["verdict"] in VERDICTS, (case["name"], key)
        for key in ("perform_api_call", "handle_api_interrupt"):
            assert isinstance(case["expected"][key]["restart"], bool), (case["name"], key)
            assert isinstance(case["expected"][key]["interrupted"], bool), (case["name"], key)
        assert isinstance(case["expected"]["handle_api_interrupt"]["final_response"], str), case["name"]
        assert isinstance(case["expected"]["nous_rate_guard"]["has_result"], bool), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The ported decisions keep the real Python source behaviour (no invented API)."""
    # Real `_should_stream` (turn_api_call.py:46-69): disable, ACP scheme, process opt-in,
    # explicit capability false, no-consumer moa/Mock carve-outs.
    base = {
        "base_url": "https://provider.invalid/v1",
        "provider": "generic",
        "supports_streaming": None,
        "is_external_process_provider": False,
        "has_stream_consumers": True,
        "is_mock_client": False,
    }
    # First branch of the real helper needs no registry lookup: an explicit disable wins.
    assert real_should_stream(SimpleNamespace(_disable_streaming=True)) is False

    def stream(**overrides):
        return _real_should_stream({**base, "disable_streaming": False, **overrides})

    assert stream() is True
    assert stream(disable_streaming=True) is False
    assert stream(base_url="acp://fixture") is False
    assert stream(base_url="ACP+TCP://127.0.0.1:9000") is False
    assert stream(is_external_process_provider=True, supports_streaming=True) is True
    assert stream(is_external_process_provider=True, supports_streaming=None) is False
    assert stream(is_external_process_provider=True, supports_streaming=False) is False
    assert stream(provider="moa", has_stream_consumers=False) is False
    assert stream(has_stream_consumers=False, is_mock_client=True) is False
    assert stream(has_stream_consumers=False) is True
    assert INTERRUPT_WAITING_FOR_MODEL_PREFIX.startswith("Operation interrupted:")
    assert "repetition loop" in REPETITION_LOOP_INTERRUPTED
