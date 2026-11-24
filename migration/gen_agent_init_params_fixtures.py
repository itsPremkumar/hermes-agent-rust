"""Record deterministic F4 agent-init-parameter PURE decisions from pinned Python.

`agent/agent_init_params.py` contains NO functions — only the three real ordering tuples
`_PASSTHROUGH_PARAMS` (:4-16), `_GATEWAY_IDENTITY_PARAMS` (:19-22) and `_CALLBACK_PARAMS`
(:23-33). The closest real pure helpers that consume them are:

* ``agent.agent_init.init_agent`` (:2084-2143) — the constructor-parameter resolution block:
  the safe-worker overrides, the three attribute-placement loops over those tuples, and the
  literal normalization of ``cwd``, ``log_prefix``, ``base_url``, ``provider``,
  ``requested_provider``, ``capabilities``, ``acp_command``/``acp_args``, ``request_overrides``
  and ``prefill_messages``.
* ``agent.agent_init_memory_provider._memory_provider_init_kwargs`` (:112-156) — the pure
  gateway-identity/cwd/profile kwargs slice over ``_GATEWAY_IDENTITY_PARAMS``.

Both real functions are imported and executed on closed injected facts. Every collaborator that
would touch the filesystem, clock, environment, config, plugins, network, credentials or a real
agent is patched with a literal stub/no-op; the observed attribute placements and normalized
values are recorded. No real secrets, network, clock or filesystem reads occur.

There is no Python helper named ``init_params_verdict`` / ``memory_provider_kwargs``: those are
the Rust names for the pure slices above, inlined with the same branch order (no invented rule).
The Rust replay is ``rust/hermes_core/tests/agent_init_params_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_agent_init_params_fixtures.py
"""

from __future__ import annotations

import inspect
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.agent_init as ai  # noqa: E402
import agent.agent_init_memory_provider as aim  # noqa: E402
import agent.agent_init_params as aip  # noqa: E402
import agent.safe_worker_policy as swp  # noqa: E402
import hermes_cli.auth as ha  # noqa: E402
import hermes_cli.config as hc  # noqa: E402
import hermes_cli.profiles as profiles  # noqa: E402
import hermes_cli.providers as hp  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "agent_init_params.json"

# Real signature defaults, read from the pinned function so the fixture stays honest about the
# constructor surface. `api_key` is dropped: fixtures carry no credentials of any kind.
BASE_PARAMS = {
    name: parameter.default
    for name, parameter in inspect.signature(ai.init_agent).parameters.items()
    if name not in {"agent", "api_key"}
}

# Every phase after the parameter-resolution block is a side effect (stdio, logging, client,
# tools, DB, config, compression, context engine). Stubbed so the real parameter block runs alone.
_NOOP_NAMES = (
    "_install_safe_stdio", "_resolve_api_mode", "_finalize_routing", "_set_defaults",
    "_setup_logging", "_init_prompt_cache_config", "_init_turn_state", "_build_client",
    "_load_tools", "stand_in_interface", "_init_session_state", "_apply_display_config",
    "_init_memory", "_apply_agent_section", "_parse_compression_config", "_build_context_engine",
    "_configure_ollama_num_ctx", "_enforce_minimum_context", "_warn_nonagentic_hermes_model",
    "_inject_context_engine_tools", "_init_usage_state", "_clamp_compressor_to_ollama_num_ctx",
    "_emit_compression_summary", "_snapshot_primary_runtime",
)


def _noop(*_args, **_kwargs):
    return None


def _py_params(params: dict) -> dict:
    """Turn the fixture's ordered [[key, value]] pairs back into Python dicts for the real call."""
    values = dict(params)
    for key in ("capabilities", "request_overrides"):
        if isinstance(values.get(key), list):
            values[key] = dict(values[key])
    return values


def _pairs(mapping: dict) -> list:
    """JSON-safe ordered pairs for a Python dict (callables stand in as ``True``)."""
    return [
        [key, True if callable(value) else value]
        for key, value in mapping.items()
    ]


def _drive(facts: dict) -> dict:
    """Execute the two REAL pinned functions over local agents with injected collaborators."""
    params = _py_params(facts["params"])
    fake = SimpleNamespace(_read_reasoning_echo_from_config=lambda: facts["reasoning_echo_flag"])

    def fallback_chain(agent, fallback_model):
        agent._recorded_fallback_model = fallback_model

    def context_length(*_args, **_kwargs):
        return None, None, None, None

    with (
        patch.object(swp, "safe_worker_enabled", lambda: facts["safe_worker_enabled"]),
        patch.object(hp, "is_actual_route", lambda *_a, **_kw: facts["is_actual_route"]),
        patch.object(
            ha, "normalize_actual_base_url", lambda _url: facts["normalized_actual_base_url"]
        ),
        patch.object(hc, "load_config_readonly", lambda: {}),
        patch.multiple(ai, **{name: _noop for name in _NOOP_NAMES}),
        patch.object(ai, "_resolve_context_length", context_length),
        patch.object(ai, "_init_fallback_chain", fallback_chain),
        patch.object(ai, "IterationBudget", lambda n: f"built-budget:{n}"),
    ):
        ai.init_agent(fake, **params)

    observed = {
        "passthrough_attrs": [[name, getattr(fake, name)] for name in aip._PASSTHROUGH_PARAMS],
        "gateway_identity_attrs": [
            [f"_{name}", getattr(fake, f"_{name}")] for name in aip._GATEWAY_IDENTITY_PARAMS
        ],
        "callback_attrs": [[name, getattr(fake, name)] for name in aip._CALLBACK_PARAMS],
        "session_cwd": fake.session_cwd,
        "iteration_budget_from_arg": fake.iteration_budget == "injected-budget",
        "skip_background_review": fake.skip_background_review,
        "log_prefix": fake.log_prefix,
        "base_url": fake.base_url,
        "provider": fake.provider,
        "requested_provider": fake.requested_provider,
        "capabilities": _pairs(fake.capabilities),
        "acp_command": fake.acp_command,
        "acp_args": fake.acp_args,
        "request_overrides": _pairs(fake.request_overrides),
        "prefill_messages": fake.prefill_messages,
        "fallback_model": fake._recorded_fallback_model,
        "reasoning_echo_flag": fake._reasoning_echo_flag,
    }

    # Second real function: the pure identity/kwargs slice that reads the same gateway tuple.
    scoped = SimpleNamespace(
        session_id=facts["session_id"],
        memory_agent_context=getattr(fake, "memory_agent_context", None),
        _parent_session_id=facts["parent_session_id"],
        session_cwd=fake.session_cwd,
        _session_db=SimpleNamespace(
            get_session_list_row=lambda _sid: {"message_count": facts["message_count"]},
            latest_message_row_id=lambda _sid, **_kw: facts["assistant_row_id"],
            get_session_title=lambda _sid: facts["session_title"],
            get_session_title_source=lambda _sid: facts["session_title_source"],
        ),
        _emit_warning=lambda _message: None,
        _emit_status=lambda _message: None,
    )
    for name in aip._GATEWAY_IDENTITY_PARAMS:
        setattr(scoped, f"_{name}", getattr(fake, f"_{name}"))

    def profile_name():
        if not facts["profile_lookup_succeeded"]:
            raise RuntimeError("injected profile lookup failure")
        return facts["active_profile_name"]

    with (
        patch.object(aim, "get_hermes_home", lambda: facts["hermes_home"]),
        patch.object(aim, "agent_interface", lambda _agent: None),
        patch.object(profiles, "get_active_profile_name", profile_name),
    ):
        kwargs = aim._memory_provider_init_kwargs(scoped, facts["platform"])

    observed["memory_provider_kwargs"] = _pairs(kwargs)
    return observed


def _expected(facts: dict) -> dict:
    """Re-run the real functions and cross-check the placements against the real tuples."""
    observed = _drive(facts)
    params = _py_params(facts["params"])
    safe = facts["safe_worker_enabled"]
    if safe:
        params.update({
            "skip_context_files": True,
            "skip_memory": True,
            "skip_background_review": True,
            "load_soul_identity": False,
            "prefill_messages": [],
            "fallback_model": {},
        })
    assert observed["passthrough_attrs"] == [
        [name, params[name]] for name in aip._PASSTHROUGH_PARAMS
    ]
    assert observed["gateway_identity_attrs"] == [
        [f"_{name}", params[name]] for name in aip._GATEWAY_IDENTITY_PARAMS
    ]
    assert observed["callback_attrs"] == [
        [name, params[name]] for name in aip._CALLBACK_PARAMS
    ]
    assert observed["iteration_budget_from_arg"] == bool(params.get("iteration_budget"))
    return observed


def _case(name: str, params: dict | None = None, **fact_overrides) -> dict:
    facts = {
        "params": dict(BASE_PARAMS),
        "safe_worker_enabled": False,
        "is_actual_route": False,
        "normalized_actual_base_url": None,
        "iteration_budget_supplied": False,
        "reasoning_echo_flag": False,
        "session_id": "session-1",
        "platform": None,
        "parent_session_id": None,
        "hermes_home": "/home/profile-a",
        "profile_lookup_succeeded": True,
        "active_profile_name": "profile-a",
        "message_count": 0,
        "assistant_row_id": None,
        "session_title": None,
        "session_title_source": None,
    }
    facts["params"].update(params or {})
    if params and "platform" in params and "platform" not in fact_overrides:
        facts["platform"] = params["platform"]
    facts.update(fact_overrides)
    # The real call passes the same constructor `platform` to both pinned functions.
    facts["params"]["platform"] = facts["platform"]
    if facts["iteration_budget_supplied"]:
        facts["params"]["iteration_budget"] = "injected-budget"
    return {"name": name, "facts": facts}


CALLBACK_OVERRIDES = {name: f"cb-{index}" for index, name in enumerate(aip._CALLBACK_PARAMS)}
IDENTITY_OVERRIDES = {name: f"id-{index}" for index, name in enumerate(aip._GATEWAY_IDENTITY_PARAMS)}

CASES = [
    # 1-4. The three real tuples, each exercised with distinct literal values.
    _case("defaults_only"),
    _case("all_passthrough_values", {
        "model": "model-x", "max_iterations": 77, "save_trajectories": True,
        "verbose_logging": True, "quiet_mode": True, "tool_progress_mode": "minimal",
        "ephemeral_system_prompt": "sys-prompt", "platform": "cli",
        "skip_context_files": True, "load_soul_identity": True, "pass_session_id": True,
        "log_prefix_chars": 42, "providers_allowed": ["a"], "providers_ignored": ["b"],
        "providers_order": ["c"], "provider_sort": "sort", "provider_require_parameters": True,
        "provider_data_collection": "deny", "openrouter_min_coding_score": 0.25,
        "enabled_toolsets": ["terminal"], "disabled_toolsets": ["browser"],
        "max_tokens": 2048, "reasoning_config": {"effort": "low"}, "service_tier": "tier-1",
        "side_agent": True, "memory_agent_context": "subagent",
    }),
    _case("gateway_identity_all", IDENTITY_OVERRIDES),
    _case("callbacks_all", CALLBACK_OVERRIDES),
    # 5. Safe-worker gate rewrites six params before any placement.
    _case("safe_worker_forces_skips", {
        "skip_context_files": False, "skip_memory": False, "skip_background_review": False,
        "load_soul_identity": True, "prefill_messages": [{"role": "user", "content": "hi"}],
        "fallback_model": {"provider": "p", "model": "m"},
    }, safe_worker_enabled=True),
    # 6-7. cwd / log_prefix literal normalization.
    _case("cwd_and_log_prefix", {"cwd": "/work/proj", "log_prefix": "pfx"}),
    _case("cwd_empty_and_log_prefix_empty", {"cwd": "", "log_prefix": ""}),
    # 8-9. Injected actual-route normalization (the lookup itself is impure).
    _case("actual_route_normalizes_base_url", {"base_url": "https://orig.example/v1?x=1"},
          is_actual_route=True, normalized_actual_base_url="https://norm.example/v1"),
    _case("actual_route_normalized_to_none", {"base_url": "https://orig.example"},
          is_actual_route=True, normalized_actual_base_url=None),
    # 10-13. Provider identity normalization (:2113-2119).
    _case("provider_whitespace_case", {"provider": "  OpenAI  "}),
    _case("provider_non_string", {"provider": 7}),
    _case("requested_provider_whitespace", {"provider": "openai", "requested_provider": "  ANTHROPIC "}),
    _case("requested_provider_blank_falls_back", {"provider": "Nous", "requested_provider": "   "}),
    # 14-15. Capabilities bool-only filter, order preserved.
    _case("capabilities_mixed", {"capabilities": [
        ["k1", True], ["k2", "no"], ["k3", False], ["k4", 1], ["k5", None],
    ]}),
    _case("capabilities_none", {"capabilities": None}),
    # 16-17. ACP launch routing: direct args win, else fall back.
    _case("acp_fallbacks", {"acp_command": None, "command": "cmd-x", "acp_args": None,
                            "args": ["--a", "--b"]}),
    _case("acp_direct_wins", {"acp_command": "direct", "command": "cmd", "acp_args": ["--x"],
                              "args": ["--a"]}),
    # 18-19. Ordered copies of request-local containers.
    _case("prefill_messages_preserved", {"prefill_messages": [{"role": "user", "content": "hi"}]}),
    _case("request_overrides_preserved", {"request_overrides": [
        ["extra_body", {"tier": 1}], ["timeout", 30],
    ]}),
    # 20-21. Injected collaborator results consumed by the same block.
    _case("iteration_budget_supplied", iteration_budget_supplied=True),
    _case("reasoning_echo_flag_set", reasoning_echo_flag=True),
    # 22-25. The gateway-identity kwargs slice (:112-156).
    _case("memory_kwargs_cli", IDENTITY_OVERRIDES,
          parent_session_id="parent-1", message_count=3, assistant_row_id=42,
          session_title="chat title", session_title_source="auto",
          hermes_home="/home/profile-a", platform="cli"),
    _case("memory_kwargs_gateway_no_callbacks", {
        "user_id": "u-1", "user_name": "", "chat_id": 0, "gateway_session_key": "agent:main:telegram:dm:1",
    }, platform="gateway", message_count=0, assistant_row_id=None),
    _case("memory_kwargs_cron_context", {**IDENTITY_OVERRIDES, "memory_agent_context": "subagent"},
          platform="cron", profile_lookup_succeeded=False, parent_session_id="parent-cron"),
    _case("memory_kwargs_subagent_default_context", {
        "user_id": None, "chat_id": "", "thread_id": 0, "cwd": "/work/proj",
    }, platform="subagent"),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
