"""Python-side freshness guard for the Anthropic adapter Rust replay.

Re-runs the REAL pinned helpers in ``agent/anthropic_adapter.py`` over every
recorded injected-fact case and checks the 26 outputs still match
``migration/fixtures/anthropic_adapter.json``. The Rust replay is
``rust/hermes_providers/tests/anthropic_adapter_parity.rs``.

Every impure input (endpoint predicate, fast-mode catalog, Claude version,
version stamp, Bedrock streaming predicate) is injected as a literal fact by
the generator, so this guard reads no env, config, clock, network, filesystem
or credentials. Freshness only -- no crate build.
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

from agent import anthropic_adapter as aa

from gen_anthropic_adapter_fixtures import (
    CASES,
    EXPECTED_KEYS,
    FACT_KEYS,
    OUT,
    _expected,
    _verify_python_contract,
    build_cases,
)

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = set(FACT_KEYS)
_EXPECTED_KEYS = set(EXPECTED_KEYS)
_VERSION_KEYS = {"family", "major", "minor"}
_TIMEOUT_KEYS = {"read_seconds", "connect_seconds"}
_SDK_KEYS = {"omitted", "default_headers"}
_IDENTITY_KEYS = {"system", "tools", "tool_use_names"}
_BASE_KWARG_KEYS = {"timeout", "max_retries", "base_url", "default_query"}
_THINKING_KEYS = {"thinking", "output_config", "temperature", "max_tokens"}
_THINKING_BLOCK_KEYS = {"type", "display", "budget_tokens"}
_AUTH_STYLES = {"kimi", "bearer", "api_key", "oauth"}
_CREDENTIAL_FIELDS = {"none", "api_key", "auth_token"}
_FAMILIES = {"opus", "sonnet", "haiku", "fable", "mythos"}
_BOOL_FACTS = {
    "drop_context_1m_beta", "is_oauth", "model_is_kimi_family", "base_url_needs_context_1m_beta",
    "is_minimax_anthropic_endpoint", "is_azure_anthropic_endpoint", "is_kimi_coding_endpoint",
    "requires_bearer_auth", "is_third_party_anthropic_endpoint", "is_oauth_token",
    "fast_mode_supported", "bedrock_streaming_access_denied",
}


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
        assert isinstance(facts["model"], str), name
        assert facts["requested_max_tokens"] is None or isinstance(
            facts["requested_max_tokens"], (bool, int, float, str)
        ), name
        version = facts["claude_version"]
        assert version is None or set(version) == _VERSION_KEYS, name
        if version is not None:
            assert version["family"] in _FAMILIES, name
            assert isinstance(version["major"], int) and not isinstance(version["major"], bool), name
            assert isinstance(version["minor"], int) and not isinstance(version["minor"], bool), name
        assert isinstance(facts["prose_text"], str), name
        assert facts["base_url"] is None or isinstance(facts["base_url"], str), name
        assert isinstance(facts["timeout"], (int, float)) or facts["timeout"] is None, name
        assert not isinstance(facts["timeout"], bool), name
        assert isinstance(facts["version_base"], str), name
        assert isinstance(facts["api_key"], str) and facts["api_key"].startswith("PLACEHOLDER"), name
        assert facts["credential_field"] in _CREDENTIAL_FIELDS, name
        assert isinstance(facts["client_headers"], dict), name
        assert facts["route_base_url"] is None or isinstance(facts["route_base_url"], str), name
        assert isinstance(facts["custom_extra_headers"], dict), name
        assert all(isinstance(v, str) and "PLACEHOLDER" in v for v in facts["custom_extra_headers"].values()), name
        assert isinstance(facts["anthropic_tools"], list) and all(isinstance(t, dict) for t in facts["anthropic_tools"]), name
        assert isinstance(facts["anthropic_messages"], list) and all(isinstance(m, dict) for m in facts["anthropic_messages"]), name
        assert isinstance(facts["wire_name_inputs"], list) and all(isinstance(n, str) for n in facts["wire_name_inputs"]), name
        assert facts["system"] is None or isinstance(facts["system"], (str, list)), name
        assert isinstance(facts["reasoning_config"], dict), name
        assert isinstance(facts["api_kwargs"], dict), name
        assert isinstance(facts["stream_error_text"], str), name
        for key in _BOOL_FACTS:
            assert isinstance(facts[key], bool), f"{name}: {key}"

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        for key in (
            "is_claude_model", "supports_adaptive_thinking", "supports_xhigh_effort",
            "accepts_thinking_disable", "is_pre_thinking_haiku", "forbids_sampling_params",
            "supports_fast_mode", "stream_unavailable",
        ):
            assert isinstance(expected[key], bool), f"{name}: {key}"
        assert isinstance(expected["model_output_limit"], int), name
        assert expected["positive_max_tokens"] is None or isinstance(expected["positive_max_tokens"], int), name
        assert expected["resolved_max_tokens"] is None or isinstance(expected["resolved_max_tokens"], int), name
        assert expected["max_tokens_error"] is None or isinstance(expected["max_tokens_error"], str), name
        assert isinstance(expected["oauth_prose_text"], str), name
        assert isinstance(expected["common_betas"], list) and all(isinstance(b, str) for b in expected["common_betas"]), name
        assert isinstance(expected["beta_header"], dict), name
        assert isinstance(expected["attribution_headers"], dict), name
        assert set(expected["client_timeout"]) == _TIMEOUT_KEYS, name
        assert all(isinstance(v, float) for v in expected["client_timeout"].values()), name
        assert set(expected["base_client_kwargs"]) <= _BASE_KWARG_KEYS, name
        assert expected["auth_style"] in _AUTH_STYLES, name
        assert set(expected["sdk_headers"]) == _SDK_KEYS, name
        assert isinstance(expected["sdk_headers"]["omitted"], list), name
        assert isinstance(expected["sdk_headers"]["default_headers"], dict), name
        assert isinstance(expected["wire_names"], list) and all(isinstance(n, str) for n in expected["wire_names"]), name
        assert set(expected["claude_code_identity"]) == _IDENTITY_KEYS, name
        assert isinstance(expected["claude_code_identity"]["tool_use_names"], list), name
        assert set(expected["thinking_kwargs"]) <= _THINKING_KEYS, name
        if "thinking" in expected["thinking_kwargs"]:
            assert set(expected["thinking_kwargs"]["thinking"]) <= _THINKING_BLOCK_KEYS, name
        assert isinstance(expected["sanitized_kwargs"], dict), name
        assert isinstance(expected["leaked_kwargs"], list) and expected["leaked_kwargs"] == sorted(expected["leaked_kwargs"]), name
        assert isinstance(expected["buffered_kwargs"], dict), name


def test_real_helper_rules_are_pinned() -> None:
    """The 40-def module's pure rules keep their documented semantics."""
    assert aa._is_claude_model("CLAUDE-opus-4-6") is True
    assert aa._is_claude_model(None) is False
    assert aa._model_matches("CLAUDE-OPUS-4-6", ("claude-opus-4-6",)) is True
    assert aa._get_anthropic_max_output("claude-opus-4.6") == 128_000
    assert aa._get_anthropic_max_output("claude-3-5-sonnet-20240620") == 8_192
    assert aa._get_anthropic_max_output("qwen3.5-plus") == 65_536
    assert aa._get_anthropic_max_output("future-model") == 128_000
    assert aa._resolve_positive_anthropic_max_tokens(True) is None
    assert aa._resolve_positive_anthropic_max_tokens(-1) is None
    assert aa._resolve_positive_anthropic_max_tokens(0.5) is None
    assert aa._resolve_positive_anthropic_max_tokens(7.9) == 7
    assert aa._normalize_to_mcp_wire("mcp_server_tool") == "mcp__server_tool"
    assert aa._normalize_to_mcp_wire("mcp__already") == "mcp__already"
    assert aa._beta_header([]) == {}
    assert aa._beta_header(["a", "b"]) == {"anthropic-beta": "a,b"}
    assert aa._apply_oauth_prose_aliases("session_search_tool session_search") == "session_search_tool chat_history_lookup"
    assert set(aa._OAUTH_TOOL_NAME_ALIASES) == {"session_search", "memory"}
    assert set(aa._RESPONSES_ONLY_KWARGS) == {"instructions", "input", "store", "parallel_tool_calls"}
    assert set(aa._COMMON_BETAS) == {"interleaved-thinking-2025-05-14", "fine-grained-tool-streaming-2025-05-14"}
