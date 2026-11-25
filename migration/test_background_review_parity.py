"""Python-side freshness guard for the native pure background-review fixtures.

Re-runs the real pinned ``agent/background_review.py`` helpers over every recorded literal case
(checks all 34 decision groups) and verifies the closed injected-fact shape has not drifted. The
Rust replay is ``rust/hermes_core/tests/background_review_parity.rs``.

Freshness only — no crate build, no thread/clock/network/filesystem write, no LLM, no real secret.
Side-effect-only defs of the module (thread spawn, cancellation, store writes, logging, config
reads) are intentionally not represented here; only their injected decision cores are recorded.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.background_review as br  # noqa: E402
from gen_background_review_fixtures import (  # noqa: E402
    CASES,
    _expected,
    _translations,
)

FIXTURE = _HERE / "fixtures" / "background_review.json"

_FACT_KEYS = {
    "cfg", "config_read_fails", "context_window", "finite_turn", "focus", "metadata",
    "notification_mode", "parent", "parity_kwargs", "parsed_effort", "prior_snapshot",
    "review_messages", "routed_runtime", "runtime_resolve_ok", "safe_worker", "scope",
    "task_cfg", "tool_names_memory_skills", "tool_names_skills", "translations",
}
_PARENT_KEYS = {
    "acp_args", "acp_command", "api_key", "api_mode", "base_url", "client_present",
    "client_supports", "client_type_supports", "disabled_toolsets", "enabled_toolsets",
    "ephemeral_system_prompt", "max_tokens", "memory_enabled", "model", "parent_session_id",
    "platform", "prefill_messages", "provider", "provider_data_collection",
    "provider_require_parameters", "provider_sort", "providers_allowed", "providers_ignored",
    "providers_order", "reasoning_config", "request_overrides", "runtime_api_key",
    "runtime_base_url", "runtime_credential_pool", "session_id", "user_profile_enabled",
    "warned_effort", "warned_routing",
}
_SCOPE_KEYS = {"review_memory", "review_skills"}
_METADATA_KEYS = {
    "write_origin", "execution_context", "session_id", "parent_session_id", "platform",
    "env_source", "task_id", "tool_call_id",
}
_EXPECTED_KEYS = {
    "auto_deny", "call_all_ids", "call_details", "can_emit", "classification",
    "context_budget", "deny_extra", "digest", "fork_kwargs", "input_budget",
    "memory_phrase_deny", "memory_phrase_prompt", "metadata", "msg_texts", "prior_contents",
    "prior_ids", "prompt_extra", "prompt_name", "prompt_suffix", "publish_callback",
    "publish_cli", "publish_summary", "reasoning_config", "routing_routed", "routing_runtime",
    "settings_enabled", "settings_task", "skip_secret", "spawn_skip", "summary", "task_block",
    "task_config", "whitelist_allowed", "whitelist_extra",
}


def test_background_review_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    translations = _translations()
    for case, source in zip(cases, CASES):
        name = case["name"]
        inp = dict(source["input"])
        inp["translations"] = translations
        assert case["input"]["translations"] == translations, name
        assert case["expected"] == _expected(case["input"], translations), name
        # Re-derive from the generator's recorded literal facts, not its in-memory defaults.
        expected = _expected(inp, translations)
        assert expected["task_block"] == br._task_block(inp["cfg"]), name
        assert set(case["expected"]) == _EXPECTED_KEYS, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no threads, clocks, env reads or live agents."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        facts = case["input"]
        assert isinstance(name, str), name
        assert set(facts) == _FACT_KEYS, name
        assert set(facts["parent"]) == _PARENT_KEYS, name
        assert set(facts["scope"]) == _SCOPE_KEYS, name
        assert set(facts["metadata"]) == _METADATA_KEYS, name
        assert isinstance(facts["safe_worker"], bool), name
        assert isinstance(facts["finite_turn"], bool), name
        assert isinstance(facts["config_read_fails"], bool), name
        assert isinstance(facts["runtime_resolve_ok"], bool), name
        assert isinstance(facts["parent"]["client_present"], bool), name
        assert isinstance(facts["scope"]["review_memory"], bool), name
        assert isinstance(facts["translations"], dict), name
        # Set-derived outputs are normalized to sorted lists for deterministic replay.
        assert case["expected"]["whitelist_allowed"] == sorted(
            case["expected"]["whitelist_allowed"]), name
        assert case["expected"]["whitelist_extra"] == sorted(
            case["expected"]["whitelist_extra"]), name
        assert case["expected"]["call_all_ids"] == sorted(
            case["expected"]["call_all_ids"]), name
        assert case["expected"]["prior_ids"] == sorted(case["expected"]["prior_ids"]), name


def test_real_helper_rules_are_pinned() -> None:
    """The ported decision cores keep the real Python behaviour (no invented API)."""
    # _task_block: shape gate on auxiliary.background_review.
    assert br._task_block({}) == {}
    assert br._task_block({"auxiliary": []}) == {}
    assert br._task_block({"auxiliary": {"background_review": []}}) == {}
    assert br._task_block({"auxiliary": {"background_review": {"enabled": False}}}) == {
        "enabled": False}

    # _context_derived_review_input_budget: 75% capped at 600k; bad/bool -> 120k fallback.
    def agent_with(window):
        return type("A", (), {"context_compressor": type("C", (), {"context_length": window})()})()

    assert br._context_derived_review_input_budget(agent_with(200_000)) == 150_000
    assert br._context_derived_review_input_budget(agent_with(2_000_000)) == 600_000
    assert br._context_derived_review_input_budget(agent_with(0)) == 120_000
    assert br._context_derived_review_input_budget(agent_with(True)) == 120_000

    # _preview / _msg_text exact edge behaviour.
    assert br._preview("abcdef", 3) == "abc…"
    assert br._preview("abc", 5) == "abc"
    assert br._msg_text({"content": [{"text": " a "}, {"no": 1}]}) == "a"
    assert br._msg_text({"content": 17}) == ""

    # _parent_can_emit_tool_calls: instance flag wins over the class flag; silence is capable.
    yes = type("C", (), {"SUPPORTS_HERMES_TOOL_CALLS": True})()
    no = type("C", (), {"SUPPORTS_HERMES_TOOL_CALLS": False})()
    assert br._parent_can_emit_tool_calls(type("A", (), {"client": yes})()) is True
    assert br._parent_can_emit_tool_calls(type("A", (), {"client": no})()) is False
    assert br._parent_can_emit_tool_calls(type("A", (), {"client": object()})()) is True

    # _classify_review_result: prefix based, so free text stays "none".
    table = _translations()
    from unittest.mock import patch

    with patch.object(br, "t", side_effect=lambda key, **kw: table.get(key, key)):
        assert br._classify_review_result([]) == "none"
        assert br._classify_review_result(["📝 Skill patched"]) == "skill"
        assert br._classify_review_result(["Memory updated"]) == "memory"
        assert br._classify_review_result(["User profile updated", "Skill created"]) == "skill+memory"
        assert br._classify_review_result(["Skipped: no skill worth saving"]) == "none"

    # build_memory_write_metadata drops None/"" leaves and keeps the fixed tool_name.
    agent = type("A", (), {
        "_memory_write_origin": None, "_memory_write_context": None,
        "session_id": "", "_parent_session_id": "parent-1", "platform": "cli",
    })()
    with patch.dict("os.environ", {"HERMES_SESSION_SOURCE": "tui"}):
        assert br.build_memory_write_metadata(agent) == {
            "parent_session_id": "parent-1", "platform": "cli", "tool_name": "memory",
        }
