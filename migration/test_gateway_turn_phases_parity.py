"""Python-side freshness guard for the native turn-loop phase decision fixture.

Re-derives every case from the REAL Python sources via ``gen_gateway_turn_phases_fixtures`` (all
reads injected as literal facts; composed verdicts are mirrored and pinned by AST contract checks)
and compares against the committed fixture. A change to any of the five Python bodies, a pinned
constant, the recovery order or an injected-boundary call shape fails this guard until the fixture
is regenerated. No env, filesystem, clock, random, network, config, credential or LLM read happens.
The Rust replay is ``rust/hermes_backend/tests/gateway_turn_phases_parity.rs``.
"""

from __future__ import annotations

import ast
import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import gen_gateway_turn_phases_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_turn_phases.json"

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact --------------------------------
_CASE_KEYS = {"id", "facts", "expected"}
_FACT_KEYS = set(gen.DEFAULT_FACTS)
_EXPECTED_KEYS = set(gen.EXPECTED_KEYS)

_BOOL_FACTS = {
    key
    for key, value in gen.DEFAULT_FACTS.items()
    if isinstance(value, bool)
}
_INT_FACTS = {
    "old_context_tokens",
    "request_tokens",
    "compression_attempts",
    "max_compression_attempts",
    "max_tokens",
    "retry_n",
    "retry_count",
    "max_retries",
    "rough_pressure_tokens",
    "last_real_prompt_tokens",
    "prompt_tokens",
    "threshold_tokens",
}
_OPT_INT_FACTS = {
    "wrapped_output_cap_budget",
    "available_output_tokens",
    "provider_reported_limit",
    "requested_cap",
    "base_cap",
    "model_output_limit",
}
_OPT_FLOAT_FACTS = {"retry_after_s", "adaptive_wait_s", "run_budget_seconds"}
_FLOAT_FACTS = {"jittered_wait_s", "elapsed_seconds"}
_STRING_FACTS = {
    "phase",
    "classified_reason",
    "error_kind",
    "auto_recover_action",
    "billing_summary",
}


def _recorded() -> dict[str, Any]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    gen._verify_python_contract()
    committed = _recorded()
    assert committed == gen.build_fixture()

    for case in committed["cases"]:
        assert case["expected"] == gen._expected(case["facts"]), case["id"]


def test_case_count_schema_and_vocabulary() -> None:
    data = _recorded()
    cases = data["cases"]
    assert 40 <= len(cases) <= 48
    assert len({case["id"] for case in cases}) == len(cases)
    assert data["schema"] == gen.SCHEMA
    assert data["source"] == gen.SOURCE
    assert "only sanctioned cache break" in data["partial"]
    assert data["phases"] == list(gen.PHASES)
    assert data["recovery_steps"] == list(gen.RECOVERY_STEPS)
    assert data["expected_keys"] == list(gen.EXPECTED_KEYS)
    assert len(data["expected_keys"]) == 23


def test_fact_shape_allowlist() -> None:
    """Every recorded fact/expectation dict matches the fixed shape exactly."""
    for case in _recorded()["cases"]:
        name = case["id"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name

        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        for key in _BOOL_FACTS:
            assert isinstance(facts[key], bool), (name, key)
        for key in _INT_FACTS:
            assert isinstance(facts[key], int) and not isinstance(facts[key], bool), (name, key)
        for key in _OPT_INT_FACTS:
            assert facts[key] is None or isinstance(facts[key], int), (name, key)
        for key in _OPT_FLOAT_FACTS:
            assert facts[key] is None or isinstance(facts[key], (int, float)), (name, key)
        for key in _FLOAT_FACTS:
            assert isinstance(facts[key], (int, float)), (name, key)
        for key in _STRING_FACTS:
            assert isinstance(facts[key], str), (name, key)
        parts = facts["truncated_parts"]
        assert isinstance(parts, list), name
        for part in parts:
            assert isinstance(part, list) and len(part) == 2, name
            assert isinstance(part[0], str) and isinstance(part[1], bool), name

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        assert expected["phase"] == (facts["phase"] if facts["phase"] in gen.PHASES else "unsupported"), name
        assert isinstance(expected["supported"], bool), name
        assert expected["action"] in gen.TOP_ACTIONS, name
        assert expected["recovery_step"] in gen.RECOVERY_STEPS, name
        assert expected["error_class"] in gen.ERROR_CLASSES, name
        assert expected["retry_action"] in gen.RETRY_ACTIONS, name
        assert expected["cancel"] in gen.CANCELS, name
        assert isinstance(expected["hook_order"], list), name
        assert all(isinstance(hook, str) for hook in expected["hook_order"]), name
        assert isinstance(expected["billing_label"], str), name
        assert isinstance(expected["truncated_join"], str), name
        for key in (
            "compression_exhausted",
            "wrapup_injected",
            "skip_model_call",
            "restore_user",
            "cache_break",
            "rearm_compression_budget",
        ):
            assert isinstance(expected[key], bool), (name, key)
        for key in (
            "safe_output_cap",
            "boosted_output_cap",
            "compression_attempts",
            "retry_count",
            "pressure_tokens",
        ):
            assert isinstance(expected[key], int), (name, key)

        # The prompt-caching invariant: only a compression phase or a compression rung may
        # authorize a cache break.
        assert expected["cache_break"] is (
            expected["phase"] == "compression" or expected["recovery_step"] == "compress_retry"
        ), name


def test_pivotal_decisions_are_pinned() -> None:
    by_id = {case["id"]: case["expected"] for case in _recorded()["cases"]}

    assert by_id["unsupported_phase_fails_closed"]["action"] == "refuse"
    assert by_id["unsupported_phase_fails_closed"]["supported"] is False
    assert by_id["baseline_preflight"]["supported"] is True
    assert by_id["compression_sanctioned_cache_break"]["cache_break"] is True
    assert by_id["payload_compress_and_retry"]["recovery_step"] == "compress_retry"
    assert by_id["payload_compress_and_retry"]["cache_break"] is True
    assert by_id["payload_strip_images"]["recovery_step"] == "strip_images"
    assert by_id["payload_fail_exhausted"]["compression_exhausted"] is True
    assert by_id["output_cap_clamp"]["safe_output_cap"] == 29_936
    assert by_id["output_cap_fail_without_budget"]["recovery_step"] == "output_cap_fail"
    assert by_id["server_rejection_retryable"]["recovery_step"] == "server_rejection_retryable"
    assert by_id["provider_limit_adopted_compress"]["recovery_step"] == "compress_retry"

    assert by_id["shutdown_abandons_turn"]["hook_order"][-1] == "shutdown_exit"
    assert "interrupt_gate" in by_id["interrupt_hard_cancel"]["hook_order"]
    assert "route_classified_error" not in by_id["interrupt_hard_cancel"]["hook_order"]
    assert by_id["interrupt_redirect_rebuilds"]["retry_action"] == "break"
    assert by_id["local_validation_terminal"]["error_class"] == "client_nonretryable"
    assert by_id["stale_credential_retry"]["retry_action"] == "continue"
    assert by_id["retry_after_capped"]["wait_s"] == 600.0
    assert by_id["free_tier_cooldown_ends_turn"]["retry_action"] == "return"
    assert by_id["retries_exhausted_primary_recovery"]["retry_action"] == "continue"
    assert by_id["retries_exhausted_fallback"]["retry_action"] == "break"

    assert by_id["truncation_boost_first_retry"]["boosted_output_cap"] == 8192
    assert by_id["truncation_boost_at_provider_ceiling"]["boosted_output_cap"] == 40_000
    assert by_id["truncation_join_dedupes_stub_seam"]["truncated_join"] == (
        "A repeated fragment that is long enough and more"
    )
    assert by_id["handoff_skips_model_call"]["skip_model_call"] is True
    assert by_id["handoff_restores_user_ask"]["restore_user"] is True
    assert by_id["pressure_floored_at_real_usage"]["pressure_tokens"] == 48_000
    assert by_id["pressure_post_compaction_window"]["pressure_tokens"] == 12_000
    assert "unverified" in by_id["billing_unverified_label"]["billing_label"]
    assert by_id["run_budget_wrapup_injected"]["wrapup_injected"] is True
    assert by_id["run_budget_wrapup_persisted_tail"]["wrapup_injected"] is False
    assert by_id["compression_budget_rearmed"]["rearm_compression_budget"] is True


def test_real_source_contract_is_ast_pinned() -> None:
    """The real five files must still contain the functions/order the mirror relies on."""
    gen._verify_python_contract()
    overflow = gen._tree("agent/turn_overflow.py")
    loop = gen._tree("agent/conversation_loop.py")

    assert gen._literal(loop, "_MIN_CONTINUATION_OVERLAP") == 32
    order = gen._source_order(
        overflow,
        ("_recover_payload_too_large", "_recover_context_length", "recover_from_overflow"),
    )
    assert order == sorted(order)

    # `_run_phase` must still dispatch through the fixed _PHASE_PARAMS table and copy back every
    # non-action/result field, latching only the documented field.
    run_phase = next(
        node
        for node in ast.walk(loop)
        if isinstance(node, ast.FunctionDef) and node.name == "_run_phase"
    )
    body = ast.unparse(run_phase)
    assert "_PHASE_PARAMS" in body
    assert "setattr(state, f.name, value)" in body
    assert "latched" in body
    latched = next(
        node
        for node in loop.body
        if isinstance(node, ast.Assign)
        and any(isinstance(target, ast.Name) and target.id == "_LATCHED_VERDICT_FIELDS" for target in node.targets)
    )
    latched_source = ast.unparse(latched)
    assert "handle_api_error" in latched_source
    assert "_provider_overflow_recovery_pending" in latched_source
