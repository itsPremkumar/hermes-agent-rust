"""Freshness guard for the auxiliary-client / fallback-chain Rust parity core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_auxiliary_fixtures.py`` and compares it byte-for-byte with the
committed ``migration/fixtures/gateway_auxiliary.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_auxiliary_parity.rs`` (module
``rust/hermes_backend/src/gateway_auxiliary.rs``).

The guard itself imports no project module: every source fact is read with
:mod:`ast` by the generator, and every case is produced by the generator's
pure mirror over in-memory dictionaries.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_auxiliary_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_auxiliary.json"

FACT_KEYS = set(gen.DEFAULT_FACTS)
TASK_CONFIG_KEYS = {
    "provider", "model", "base_url", "api_mode", "timeout", "no_progress_timeout",
    "max_concurrency", "transient_retries", "prefer_fast_model", "fast_model", "fallback_chain",
}
CHAIN_KEYS = {
    "provider", "model", "base_url", "api_mode", "order", "available", "cooling_down",
    "unhealthy", "credential_present", "context_ok",
}
CRED_KEYS = {"provider", "auth_type", "present", "valid"}
FAILURE_KEYS = {
    "reason", "retryable", "should_fallback", "should_rotate_credential", "transport",
    "quota_exhausted", "rung_spent", "hook_declines_fallback", "message",
}
RELAY_KEYS = {"relay_url_set", "allow_direct_platforms", "platform", "fronted_platforms", "context_bound", "attempt_count"}
SKIP_KEYS = {"label", "reason"}


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_fifty_two_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-auxiliary-v1"
    assert "no env/fs/clock/catalog" in data["partial"]
    assert any("existing pure codecs; reused" in src for src in data["source"])
    assert len(cases) == 52
    assert len({case["id"] for case in cases}) == 52

    for case in cases:
        assert set(case["facts"]) == FACT_KEYS, case["id"]
        assert set(case["facts"]["task_config"]) == TASK_CONFIG_KEYS, case["id"]
        assert set(case["facts"]["failure"]) == FAILURE_KEYS, case["id"]
        assert set(case["facts"]["relay"]) == RELAY_KEYS, case["id"]
        for row in case["facts"]["credentials"]:
            assert set(row) == CRED_KEYS, case["id"]
        for row in (case["facts"]["task_config"]["fallback_chain"]
                    + case["facts"]["main_chain"] + case["facts"]["candidates"]):
            assert set(row) == CHAIN_KEYS, case["id"]
        expected = case["expected"]
        assert set(expected) == gen.EXPECTED_KEYS, case["id"]
        assert set(expected["sequence"]) == gen.SEQUENCE_KEYS, case["id"]
        assert set(expected["relay"]) == gen.RELAY_KEYS, case["id"]
        for skip in expected["skips"]:
            assert set(skip) == SKIP_KEYS, case["id"]


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["fast_model_tasks"] == ["title_generation"]
    assert constants["timeout_no_retry_tasks"] == ["compression", "title_generation", "vision"]
    assert constants["default_aux_timeout"] == 30.0
    assert constants["compression_timeout_floor"] == 300.0
    assert constants["no_progress_default"] == 60.0
    assert constants["ceiling_floor"] == 600.0
    assert constants["ceiling_multiplier"] == 4.0
    assert constants["default_transient_retries"] == 2
    assert constants["unhealthy_ttl_seconds"] == 600
    assert constants["minimum_context_length"] == 64000
    assert constants["quarantine_ttl_seconds"] == {
        "connection error": 60.0, "invalid provider response": 60.0,
        "provider overloaded": 60.0, "rate limit": 60.0, "server error": 60.0,
    }
    assert constants["relay_ops"] == {
        "anthropic_messages": "anthropic.messages",
        "chat_completions": "openai.chat_completions",
        "codex_responses": "openai.responses",
    }
    assert constants["special_relay_platforms"] == ["api_server", "local", "relay", "webhook"]


def test_fail_closed_refusals_and_no_secret_carriers() -> None:
    data = _committed()
    by_id = {case["id"]: case for case in data["cases"]}
    for cid in ("fail_closed_unbound_profile", "fail_closed_unbound_profile_vision"):
        assert by_id[cid]["expected"]["verdict"] == "refused"
        assert by_id[cid]["expected"]["reason"] == "unbound_profile"
        assert by_id[cid]["expected"]["fail_closed"] is True
        assert by_id[cid]["expected"]["relay"]["call_role"] == ""
    assert by_id["auth_missing_credential_refused"]["expected"]["reason"] == "missing_credentials"
    assert by_id["auth_invalid_credential_refused"]["expected"]["auth_mode"] == "none"
    assert by_id["auth_unsupported_type_refused"]["expected"]["reason"] == "unsupported_auth_type"
    assert by_id["discovery_not_allowed_with_main_provider"]["expected"]["reason"] == "discovery_not_allowed"
    assert by_id["discovery_exhausted_refused"]["expected"]["reason"] == "no_provider_available"

    forbidden = {
        "access_token", "refresh_token", "token", "api_key", "password",
        "client_secret", "secret_value", "credential", "api_key_value",
    }
    for case in data["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]
        assert case["expected"]["verdict"] in {"routed", "fallback", "refused"}, case["id"]


def test_python_mirror_is_deterministic_on_every_case() -> None:
    for case in _committed()["cases"]:
        first = gen.decide(case["facts"])
        second = gen.decide(case["facts"])
        assert first == second == case["expected"], case["id"]


def test_fallback_relay_and_caps_contracts() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    auth = by_id["fallback_auth_skips_same_provider"]["expected"]
    assert auth["verdict"] == "fallback"
    assert auth["fallback_order"] == ["anthropic/claude-opus-5"]
    assert {"label": "fallback_chain[0](openai)", "reason": "same_provider_auth"} in auth["skips"]

    deterministic = by_id["fallback_order_deterministic"]["expected"]
    assert deterministic["fallback_order"] == [
        "anthropic/claude-opus-5", "openai/gpt-5.4", "gemini/gemini-3.6-flash",
    ]
    assert deterministic["fallback_order"][:2] == sorted(deterministic["fallback_order"][:2])

    terminal = by_id["fallback_terminal_reason_no_fallback"]["expected"]
    # A policy refusal never promotes the walk to a fallback, even though a
    # configured chain was recorded as eligible.
    assert terminal["verdict"] == "routed"
    compression = by_id["fallback_compression_context_floor"]["expected"]
    assert any(skip["reason"] == "context_too_small" for skip in compression["skips"])

    owned = by_id["relay_owns_default_platform"]["expected"]["relay"]
    assert owned["decision"] == "relay_owns_platform"
    assert owned["operation"] == "openai.chat_completions"
    assert owned["call_role"] == "auxiliary:compression"
    assert by_id["relay_direct_optout"]["expected"]["relay"]["decision"] == "direct_allowed"
    assert by_id["relay_local_never_fronted"]["expected"]["relay"]["decision"] == "direct_allowed"
    assert by_id["relay_operation_unavailable"]["expected"]["relay"]["decision"] == "relay_operation_unavailable"
    assert by_id["relay_unbound_context"]["expected"]["relay"]["decision"] == "unbound_context"

    caps = by_id["caps_compression_floor"]["expected"]["sequence"]
    assert caps == {
        "effective_timeout": 300.0, "no_progress_timeout": 120.0, "max_concurrency": 4,
        "transient_retries": 6, "stream_ceiling": 1200.0,
    }
    assert by_id["caps_vision_no_concurrency"]["expected"]["sequence"]["max_concurrency"] is None
    assert by_id["retry_critical_timeout_skipped"]["expected"]["same_provider_retry"] is False
    assert by_id["retry_no_progress_carveout"]["expected"]["same_provider_retry"] is True
