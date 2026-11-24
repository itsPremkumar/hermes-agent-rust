"""Record deterministic F4 primary-runtime snapshot cases from pinned Python.

Source of truth: ``agent/primary_runtime_snapshot.py``. Both REAL helpers are imported and *executed*
over a local ``SimpleNamespace`` agent:

* ``_snapshot_primary_runtime`` (:16-46) — the per-turn restoration snapshot written after a
  fallback; the Anthropic branch reads ``agent.api_mode``.
* ``_build_primary_runtime_snapshot`` (:49-84) — the record that persists a deliberate model
  switch across turns; the Anthropic branch reads the function's ``api_mode`` argument.

The only impure collaborator, ``runtime_entry_owner`` (``agent/custom_entry_pool.py:257-266``,
which reads config), is patched to return the injected owner provenance — names only, no secrets.
Every attribute the builders read (agent, compressor, Anthropic fields) is injected through the
facts. No config file, env, clock, network, credential pool, real agent or LLM is touched.

The ``has_*_attr`` flags model Python's ``getattr(obj, name, default)``: when false the attribute is
absent on the local object, so the real helper takes its default. ``compressor.present = false``
models ``cc is None`` in the switch builder; ``has_identity_attrs = false`` models a plugin engine
that lacks the compressor identity attributes (see the source comment at :33).

Run with the pinned test python:
    <test python> migration/gen_primary_runtime_snapshot_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.primary_runtime_snapshot as prs  # noqa: E402
from agent.custom_entry_pool import SNAPSHOT_OWNER_KEY  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "primary_runtime_snapshot.json"

# Fake provenance only — the real helper's contract is "names only, never a secret".
OWNER = {
    "name": "custom:test-entry",
    "provider_key": None,
    "base_url": "https://example.test/v1",
    "key_env": "TEST_KEY_ENV",
    "api_key_env": None,
    "declares_credential": True,
}


def _make_compressor(facts: dict):
    """Local compressor engine with exactly the attributes the facts declare."""
    if not facts["present"]:
        return None
    attrs = {
        "context_length": facts["context_length"],
        "threshold_tokens": facts["threshold_tokens"],
    }
    if facts["has_identity_attrs"]:
        attrs.update(
            model=facts["model"],
            base_url=facts["base_url"],
            api_key=facts["api_key"],
            provider=facts["provider"],
            api_mode=facts["api_mode"],
        )
    return SimpleNamespace(**attrs)


def _drive(facts: dict) -> dict:
    """Execute the selected REAL builder with injected facts and collaborators."""
    attrs = {
        "model": facts["model"],
        "provider": facts["provider"],
        "requested_provider": facts["requested_provider"],
        "base_url": facts["base_url"],
        "api_mode": facts["api_mode"],
        "_client_kwargs": dict(facts["client_kwargs"]),
        "_use_prompt_caching": facts["use_prompt_caching"],
        "_use_native_cache_layout": facts["use_native_cache_layout"],
        "context_compressor": _make_compressor(facts["compressor"]),
        "_anthropic_api_key": facts["anthropic_api_key"],
        "_anthropic_base_url": facts["anthropic_base_url"],
        "_is_anthropic_oauth": facts["is_anthropic_oauth"],
    }
    optional = (
        ("api_key", "api_key", "has_api_key_attr"),
        ("request_overrides", "request_overrides", "has_request_overrides_attr"),
        ("reasoning_config", "reasoning_config", "has_reasoning_config_attr"),
        ("reasoning_echo_flag", "_reasoning_echo_flag", "has_reasoning_echo_attr"),
        ("runtime_capabilities", "runtime_capabilities", "has_runtime_capabilities_attr"),
    )
    for fact_key, attr_name, flag in optional:
        if facts[flag]:
            attrs[attr_name] = facts[fact_key]
    agent = SimpleNamespace(**attrs)

    with patch.object(prs, "runtime_entry_owner", lambda *_a, **_kw: facts["owner"]):
        if facts["builder"] == "per_turn":
            prs._snapshot_primary_runtime(agent)
            snapshot = agent._primary_runtime
        else:
            snapshot = prs._build_primary_runtime_snapshot(agent, facts["switch_api_mode"])

    return {
        "snapshot": snapshot,
        "owner": snapshot.get(SNAPSHOT_OWNER_KEY),
        "anthropic_fields_added": "anthropic_api_key" in snapshot,
    }


def _case(name: str, builder: str, **overrides: object) -> dict:
    facts = {
        "builder": builder,
        "model": "test-primary-model",
        "provider": "openai",
        "requested_provider": None,
        "base_url": "https://example.test/v1",
        "api_mode": "chat_completions",
        "switch_api_mode": "chat_completions",
        "owner": None,
        "api_key": "TEST-PRIMARY-KEY",
        "has_api_key_attr": True,
        "request_overrides": {"temperature": 0, "max_tokens": 256},
        "has_request_overrides_attr": True,
        "client_kwargs": {"timeout": 30, "max_retries": 2},
        "reasoning_config": {"effort": "low"},
        "has_reasoning_config_attr": True,
        "reasoning_echo_flag": False,
        "has_reasoning_echo_attr": True,
        "runtime_capabilities": {"vision": True},
        "has_runtime_capabilities_attr": True,
        "use_prompt_caching": True,
        "use_native_cache_layout": False,
        "compressor": {
            "present": True,
            "has_identity_attrs": True,
            "model": "test-compressor-model",
            "base_url": "https://example.test/compressor",
            "api_key": "TEST-COMPRESSOR-KEY",
            "provider": "openai",
            "api_mode": "codex_responses",
            "context_length": 128000,
            "threshold_tokens": 32000,
        },
        "anthropic_api_key": "TEST-ANTHROPIC-KEY",
        "anthropic_base_url": "https://anthropic.example.test/v1",
        "is_anthropic_oauth": False,
    }
    facts.update(overrides)
    return {"name": name, "facts": facts}


CASES = [
    # 1-11. Per-turn snapshot (`_snapshot_primary_runtime`).
    _case("per_turn_basic", "per_turn"),
    _case("per_turn_owner_recorded", "per_turn", owner=OWNER),
    _case(
        "per_turn_api_key_attr_missing",
        "per_turn",
        has_api_key_attr=False,
        api_key="TEST-IGNORED-KEY",
    ),
    _case("per_turn_api_key_null", "per_turn", api_key=None),
    _case(
        "per_turn_request_overrides_attr_missing",
        "per_turn",
        has_request_overrides_attr=False,
    ),
    _case("per_turn_request_overrides_null", "per_turn", request_overrides=None),
    _case(
        "per_turn_reasoning_echo_attr_missing",
        "per_turn",
        has_reasoning_echo_attr=False,
        reasoning_echo_flag=True,
    ),
    _case(
        "per_turn_compressor_attrs_missing",
        "per_turn",
        compressor={
            "present": True,
            "has_identity_attrs": False,
            "model": "TEST-IGNORED-MODEL",
            "base_url": "https://ignored.example.test",
            "api_key": "TEST-IGNORED-KEY",
            "provider": "ignored-provider",
            "api_mode": "ignored-mode",
            "context_length": 64000,
            "threshold_tokens": 16000,
        },
    ),
    _case(
        "per_turn_anthropic_branch_on_agent_mode",
        "per_turn",
        api_mode="anthropic_messages",
        switch_api_mode="chat_completions",
        is_anthropic_oauth=True,
    ),
    _case(
        "per_turn_switch_mode_anthropic_only",
        "per_turn",
        api_mode="codex_responses",
        switch_api_mode="anthropic_messages",
    ),
    _case(
        "per_turn_null_identity",
        "per_turn",
        provider=None,
        requested_provider="custom:test-entry",
        base_url=None,
        owner=OWNER,
    ),
    # 12-22. Persistent switch snapshot (`_build_primary_runtime_snapshot`).
    _case("switch_basic", "switch"),
    _case(
        "switch_no_compressor",
        "switch",
        compressor={
            "present": False,
            "has_identity_attrs": False,
            "model": None,
            "base_url": None,
            "api_key": None,
            "provider": None,
            "api_mode": "chat_completions",
            "context_length": 0,
            "threshold_tokens": 0,
        },
    ),
    _case(
        "switch_compressor_attrs_missing",
        "switch",
        compressor={
            "present": True,
            "has_identity_attrs": False,
            "model": "TEST-IGNORED-MODEL",
            "base_url": "https://ignored.example.test",
            "api_key": "TEST-IGNORED-KEY",
            "provider": "ignored-provider",
            "api_mode": "ignored-mode",
            "context_length": 98304,
            "threshold_tokens": 24576,
        },
    ),
    _case("switch_reasoning_config_null", "switch", reasoning_config=None),
    _case(
        "switch_reasoning_config_attr_missing",
        "switch",
        has_reasoning_config_attr=False,
        reasoning_config={"effort": "high"},
    ),
    _case("switch_reasoning_config_empty", "switch", reasoning_config={}),
    _case(
        "switch_runtime_capabilities_attr_missing",
        "switch",
        has_runtime_capabilities_attr=False,
        runtime_capabilities={"vision": False},
    ),
    _case(
        "switch_anthropic_branch_on_argument",
        "switch",
        api_mode="chat_completions",
        switch_api_mode="anthropic_messages",
        is_anthropic_oauth=True,
    ),
    _case(
        "switch_agent_mode_anthropic_only",
        "switch",
        api_mode="anthropic_messages",
        switch_api_mode="codex_responses",
    ),
    _case(
        "switch_owner_recorded_oauth",
        "switch",
        owner=OWNER,
        switch_api_mode="anthropic_messages",
        is_anthropic_oauth=True,
    ),
    _case(
        "switch_custom_route_null_provider",
        "switch",
        provider=None,
        requested_provider="custom:test-entry",
        base_url="https://custom.example.test/v1",
        owner=OWNER,
        has_api_key_attr=False,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _drive(source["facts"])}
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
