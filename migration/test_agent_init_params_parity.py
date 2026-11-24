"""Python-side freshness guard for the native agent-init-params fixtures.

Re-runs the two pinned real functions (``agent.agent_init.init_agent`` parameter block and
``agent.agent_init_memory_provider._memory_provider_init_kwargs``) over each recorded literal
case and checks the three attribute-placement lists, the literal normalizations and the scoping
kwargs still match ``migration/fixtures/agent_init_params.json``. The generator, imported here,
patches every impure collaborator; a pinned-source change fails this guard until fixtures are
regenerated. The Rust replay is ``rust/hermes_core/tests/agent_init_params_parity.rs``.

Freshness only — no crate build, no network, clock, env, real agent, credential, tool or LLM read,
and no filesystem write beyond reading the fixture.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.agent_init_params as aip  # noqa: E402
from gen_agent_init_params_fixtures import CASES, _drive, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "agent_init_params.json"

FACT_KEYS = {
    "params",
    "safe_worker_enabled",
    "is_actual_route",
    "normalized_actual_base_url",
    "iteration_budget_supplied",
    "reasoning_echo_flag",
    "session_id",
    "platform",
    "parent_session_id",
    "hermes_home",
    "profile_lookup_succeeded",
    "active_profile_name",
    "message_count",
    "assistant_row_id",
    "session_title",
    "session_title_source",
}

EXPECTED_KEYS = {
    "passthrough_attrs",
    "gateway_identity_attrs",
    "callback_attrs",
    "session_cwd",
    "iteration_budget_from_arg",
    "skip_background_review",
    "log_prefix",
    "base_url",
    "provider",
    "requested_provider",
    "capabilities",
    "acp_command",
    "acp_args",
    "request_overrides",
    "prefill_messages",
    "fallback_model",
    "reasoning_echo_flag",
    "memory_provider_kwargs",
}


def test_agent_init_params_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        facts = case["facts"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name
        assert case["expected"] == _drive(facts), name

        observed = case["expected"]
        params = dict(facts["params"])
        params["capabilities"] = dict(params["capabilities"] or [])
        params["request_overrides"] = dict(params["request_overrides"] or [])
        if facts["safe_worker_enabled"]:
            params.update({
                "skip_context_files": True,
                "skip_memory": True,
                "skip_background_review": True,
                "load_soul_identity": False,
                "prefill_messages": [],
                "fallback_model": {},
            })

        # The three real tuples and their placement schemes (agent_init.py:2091-2095, :2130-2132).
        assert observed["passthrough_attrs"] == [
            [key, params[key]] for key in aip._PASSTHROUGH_PARAMS
        ], name
        assert observed["gateway_identity_attrs"] == [
            [f"_{key}", params[key]] for key in aip._GATEWAY_IDENTITY_PARAMS
        ], name
        assert observed["callback_attrs"] == [
            [key, params[key]] for key in aip._CALLBACK_PARAMS
        ], name

        # Literal normalizations (:2096-2143), pinned independently of the generator.
        assert observed["session_cwd"] == (params["cwd"] or None), name
        assert observed["iteration_budget_from_arg"] == bool(params["iteration_budget"]), name
        assert observed["skip_background_review"] == bool(params["skip_background_review"]), name
        assert observed["log_prefix"] == (
            f"{params['log_prefix']} " if params["log_prefix"] else ""
        ), name
        expected_base = (
            facts["normalized_actual_base_url"]
            if facts["is_actual_route"]
            else params["base_url"]
        ) or ""
        assert observed["base_url"] == expected_base, name
        provider = params["provider"]
        provider_name = provider.strip().lower() if isinstance(provider, str) and provider.strip() else None
        assert observed["provider"] == (provider_name or ""), name
        requested = params["requested_provider"]
        requested_name = (
            requested.strip().lower() if isinstance(requested, str) and requested.strip() else None
        )
        assert observed["requested_provider"] == (requested_name or observed["provider"]), name
        assert observed["capabilities"] == [
            [key, value] for key, value in params["capabilities"].items()
            if isinstance(key, str) and isinstance(value, bool)
        ], name
        assert observed["acp_command"] == (params["acp_command"] or params["command"]), name
        assert observed["acp_args"] == (params["acp_args"] or params["args"] or []), name
        assert observed["request_overrides"] == [
            [key, value] for key, value in dict(params["request_overrides"] or {}).items()
        ], name
        assert observed["prefill_messages"] == (params["prefill_messages"] or []), name
        assert observed["fallback_model"] == params["fallback_model"], name
        assert observed["reasoning_echo_flag"] == facts["reasoning_echo_flag"], name

        # Memory-provider identity slice (:112-156), pinned independently of the generator.
        kwargs = dict(observed["memory_provider_kwargs"])
        raw_platform = facts["platform"]
        effective_platform = raw_platform or "cli"
        assert kwargs["platform"] == effective_platform, name
        assert kwargs["agent_context"] == (
            params["memory_agent_context"]
            or (raw_platform if raw_platform in ("cron", "subagent") else "primary")
        ), name
        assert kwargs["hermes_home"] == facts["hermes_home"], name
        assert ("parent_session_id" in kwargs) == bool(facts["parent_session_id"]), name
        assert ("warning_callback" in kwargs) == (effective_platform == "cli"), name
        assert ("status_callback" in kwargs) == (effective_platform == "cli"), name
        assert kwargs["resumed"] == (
            facts["message_count"] > 0 and facts["assistant_row_id"] is not None
        ), name
        assert kwargs["message_count"] == facts["message_count"], name
        assert ("session_title" in kwargs) == bool(facts["session_title"]), name
        assert ("session_title_source" in kwargs) == bool(facts["session_title_source"]), name
        for ident in aip._GATEWAY_IDENTITY_PARAMS:
            assert (ident in kwargs) == bool(params[ident]), (name, ident)
        assert ("cwd" in kwargs) == bool(observed["session_cwd"]), name
        assert ("agent_identity" in kwargs) == facts["profile_lookup_succeeded"], name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact bundle — no paths to live state, clocks or secrets."""
    raw = FIXTURE.read_text(encoding="utf-8").lower()
    assert "sk-" not in raw
    assert "api_key" not in raw
    assert "secret" not in raw

    cases = json.loads(raw)
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in (
            "safe_worker_enabled",
            "is_actual_route",
            "iteration_budget_supplied",
            "reasoning_echo_flag",
            "profile_lookup_succeeded",
        ):
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        assert isinstance(case["facts"]["params"], dict), case["name"]
        assert isinstance(case["facts"]["message_count"], int), case["name"]
        assert isinstance(case["expected"], dict), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        for key in (
            "passthrough_attrs",
            "gateway_identity_attrs",
            "callback_attrs",
            "capabilities",
            "acp_args",
            "request_overrides",
            "prefill_messages",
            "memory_provider_kwargs",
        ):
            assert isinstance(case["expected"][key], list), (case["name"], key)


def test_real_tuple_rules_are_pinned() -> None:
    """`agent_init_params.py` is a constants-only module; the tuples are the real source."""
    assert len(aip._PASSTHROUGH_PARAMS) == 26
    assert len(aip._GATEWAY_IDENTITY_PARAMS) == 8
    assert len(aip._CALLBACK_PARAMS) == 24
    assert aip._PASSTHROUGH_PARAMS[0] == "model"
    assert aip._PASSTHROUGH_PARAMS[-1] == "memory_agent_context"
    assert aip._GATEWAY_IDENTITY_PARAMS[-1] == "gateway_session_key"
    assert aip._CALLBACK_PARAMS[0] == "tool_progress_callback"
    assert aip._CALLBACK_PARAMS[-1] == "tool_gen_callback"
    assert len(set(aip._PASSTHROUGH_PARAMS + aip._GATEWAY_IDENTITY_PARAMS + aip._CALLBACK_PARAMS)) == 58
