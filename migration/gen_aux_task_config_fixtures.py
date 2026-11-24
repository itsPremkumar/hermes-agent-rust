"""Record deterministic F4 auxiliary-task-config PURE decisions from pinned Python.

Source of truth: ``agent/auxiliary_task_config.py``. Every case *executes* the
real helpers below on injected facts; nothing in this generator touches the
config file, the environment, the clock, the filesystem, credentials or the
network:

  * ``authoritative_auxiliary_task`` (:41-42) — wraps a task name so its route
    fields are stripped by ``_get_auxiliary_task_config``.
  * ``_get_auxiliary_task_config`` (:45-56) — the pure outcome of the read-time
    cascade, including the route-authoritative strip.
  * ``_task_config`` (:59-90) — plugin defaults / ``inherit_from`` resolution,
    driven with a fake plugin-discovery module and a fake session auxiliary
    section (``session_auxiliary_scope``) instead of config loading.
  * ``_core_rooted`` (:93-102) — walks the injected plugin inherit chain.
  * ``_holds_task_override`` (:105-109) — the operator trust gate, driven with a
    fake ``_resolve_trust_policy`` result instead of config loading.
  * ``_layer_over_inherited`` (:123-142) — the "auto"/empty placeholder merge.

The impure seams are replaced with in-memory fakes only: the auxiliary section
is set through the module's own ``session_auxiliary_scope`` context manager,
``hermes_cli.plugins`` is a stub exposing the injected entry list, and the
trust policy is patched. All recorded values are obviously fake placeholders.

Rust replay: ``rust/hermes_core/tests/aux_task_config_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_aux_task_config_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import hermes_cli  # noqa: E402,F401 - parent package for the injected stub module
import agent.auxiliary_task_config as atc  # noqa: E402
import agent.plugin_llm as plugin_llm  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_task_config.json"

# A value never used by a case's own route, so the probe can tell whether the
# real `_layer_over_inherited` kept its inherited route.
_PROBE_BASE = "__INHERITED_ROUTE_PROBE__"


def _entry(key: str, **fields: object) -> dict:
    """One plugin-registered auxiliary task entry (the `get_plugin_auxiliary_tasks` wire shape)."""
    return {"key": key, **fields}


def _case(
    name: str,
    *,
    task: str = "curator",
    authoritative: bool = False,
    auxiliary: dict | object | None = None,
    entries: list[dict] | None = None,
    allow_task_override: bool = False,
) -> dict:
    entries = entries or []
    aux_section = auxiliary if isinstance(auxiliary, dict) else {}
    entries_by_key = {entry.get("key"): entry for entry in entries}
    task_obj = atc.AuthoritativeAuxiliaryTask(task) if authoritative else task
    own = aux_section.get(task, {}) if isinstance(aux_section, dict) else {}
    if not isinstance(own, dict):
        own = {}

    # Fake the three impure seams; the helpers themselves are the real ones.
    stub = types.ModuleType("hermes_cli.plugins")
    stub.get_plugin_auxiliary_tasks = lambda: list(entries)
    with patch.dict(sys.modules, {"hermes_cli.plugins": stub}):
        with patch.object(
            plugin_llm,
            "_resolve_trust_policy",
            return_value=SimpleNamespace(allow_task_override=allow_task_override),
        ):
            with patch.object(atc.logger, "warning") as warn:
                with atc.session_auxiliary_scope(auxiliary):
                    config = atc._get_auxiliary_task_config(task_obj)
                    authoritative_name = str(atc.authoritative_auxiliary_task(task_obj))

    entry = entries_by_key.get(task)
    inherit = entry.get("inherit_from") if entry else None
    plugin = entry.get("plugin") if entry else None
    core_rooted = atc._core_rooted(inherit or "", entries_by_key)
    # `_holds_task_override` late-imports `_resolve_trust_policy` from agent.plugin_llm,
    # so it must run while that seam is patched (the earlier patch context already exited).
    with patch.object(
        plugin_llm,
        "_resolve_trust_policy",
        return_value=SimpleNamespace(allow_task_override=allow_task_override),
    ):
        holds_override = atc._holds_task_override(plugin)

    # Derive the `pinned` decision from the real merge helper: with a pinned
    # route the inherited sentinel is dropped, otherwise it survives.
    probe_user = {key: own.get(key) for key in ("provider", "model", "base_url")}
    probe = atc._layer_over_inherited({"provider": _PROBE_BASE}, probe_user)
    pinned = probe.get("provider") != _PROBE_BASE

    facts = {
        "task": task,
        "task_is_authoritative": authoritative,
        "auxiliary": aux_section,
        "plugin_entries": {
            key: {
                "defaults": value.get("defaults") if isinstance(value.get("defaults"), dict) else {},
                "inherit_from": value.get("inherit_from") if isinstance(value.get("inherit_from"), str) else None,
                "plugin": value.get("plugin"),
            }
            for key, value in entries_by_key.items()
        },
        "allow_task_override": allow_task_override,
    }
    expected = {
        "config": config,
        "config_canonical": json.dumps(config, sort_keys=True, ensure_ascii=False, separators=(",", ":")),
        "pinned": pinned,
        "route_authoritative": authoritative,
        # `_get_auxiliary_task_config` is called with an empty `_seen`, so a
        # truthy top-level `inherit_from` is always followed (a cycle, if any,
        # is detected lower in the chain and only drops inheritance there).
        "inherited_from": inherit if inherit else None,
        "circular_inheritance": warn.called,
        "inherited_route": bool(inherit) and (not core_rooted or holds_override),
        "core_rooted": core_rooted,
        "holds_override": holds_override,
        "authoritative_name": authoritative_name,
    }
    return {"name": name, "facts": facts, "expected": expected}


def main() -> None:
    cases = [
        _case("empty_task_returns_empty", task=""),
        _case("authoritative_empty_task_returns_empty", task="", authoritative=True),
        _case("unknown_task_no_aux_no_plugin"),
        _case(
            "plain_task_own_block_passthrough",
            auxiliary={"curator": {"provider": "demo", "model": "fast", "timeout_s": 30}},
        ),
        _case(
            "non_dict_own_block_is_empty",
            auxiliary={"curator": "not-a-dict"},
        ),
        _case(
            "non_dict_aux_section_is_empty",
            auxiliary=["not", "a", "dict"],
        ),
        _case(
            "authoritative_task_strips_route_keys",
            authoritative=True,
            auxiliary={
                "curator": {
                    "provider": "demo",
                    "model": "fast",
                    "base_url": "https://example.invalid/v1",
                    "api_key": "FAKE-KEY-DO-NOT-USE",
                    "api_mode": "chat_completions",
                    "key_env": "FAKE_KEY_ENV",
                    "api_key_env": "FAKE_API_KEY_ENV",
                    "reasoning_effort": "high",
                    "timeout_s": 30,
                    "extra_body": {"route": ["a", "b"]},
                }
            },
        ),
        _case(
            "plugin_defaults_under_user_config",
            task="vision",
            auxiliary={"vision": {"model": "user-model", "timeout_s": 5}},
            entries=[_entry("vision", defaults={"model": "plugin-default", "temperature": 0.2})],
        ),
        _case(
            "plugin_non_dict_defaults_ignored",
            task="vision",
            auxiliary={"vision": {"model": "user-model"}},
            entries=[_entry("vision", defaults=["not", "a", "dict"])],
        ),
        _case(
            "inherit_core_block_strips_route_and_steering",
            auxiliary={
                "curator": {"provider": "auto", "model": "", "timeout_s": 9},
                "base": {
                    "provider": "core-provider",
                    "model": "core-model",
                    "base_url": "https://core.invalid/v1",
                    "api_key": "FAKE-CORE-KEY",
                    "api_mode": "chat_completions",
                    "key_env": "FAKE_CORE_ENV",
                    "api_key_env": "FAKE_CORE_KEY_ENV",
                    "reasoning_effort": "medium",
                    "extra_body": {"routing": ["x"]},
                    "fallback_chain": ["backup"],
                    "timeout_s": 60,
                },
            },
            entries=[
                _entry("curator", defaults={"temperature": 0.1}, inherit_from="base", plugin="side-plugin")
            ],
        ),
        _case(
            "inherit_core_block_with_trust_override_keeps_route",
            auxiliary={
                "curator": {"provider": "auto", "model": ""},
                "base": {
                    "provider": "core-provider",
                    "model": "core-model",
                    "base_url": "https://core.invalid/v1",
                    "api_key": "FAKE-CORE-KEY",
                    "api_mode": "chat_completions",
                    "reasoning_effort": "medium",
                    "extra_body": {"routing": ["x"]},
                    "fallback_chain": ["backup"],
                    "timeout_s": 60,
                },
            },
            entries=[
                _entry("curator", defaults={}, inherit_from="base", plugin="trusted-plugin")
            ],
            allow_task_override=True,
        ),
        _case(
            "inherit_plugin_chain_ending_in_core",
            auxiliary={
                "curator": {"provider": "auto"},
                "middle": {"provider": "inherited-provider", "model": "inherited-model", "timeout_s": 12},
                "base": {"base_url": "https://core.invalid/v1", "timeout_s": 77},
            },
            entries=[
                _entry(
                    "curator", defaults={"temperature": 0.3}, inherit_from="middle", plugin="side-plugin"
                ),
                _entry("middle", defaults={}, inherit_from="base", plugin="other-plugin"),
            ],
        ),
        _case(
            "inherit_plugin_only_chain_keeps_route",
            auxiliary={
                "curator": {"provider": "auto"},
                "middle": {"provider": "plugin-provider", "model": "plugin-model", "timeout_s": 12},
            },
            entries=[
                _entry("curator", defaults={}, inherit_from="middle", plugin="side-plugin"),
                _entry("middle", defaults={}),
            ],
        ),
        _case(
            "circular_inherit_ignores_inheritance",
            auxiliary={
                "curator": {"provider": "auto", "timeout_s": 4},
                "other": {"provider": "other-provider", "model": "other-model"},
            },
            entries=[
                _entry("curator", defaults={"temperature": 0.4}, inherit_from="other", plugin="side-plugin"),
                _entry("other", defaults={}, inherit_from="curator", plugin="side-plugin"),
            ],
        ),
        _case(
            "pinned_provider_drops_all_inherited_route",
            auxiliary={
                "curator": {
                    "provider": "pinned-provider",
                    "model": "",
                    "base_url": "",
                    "api_key": "",
                    "reasoning_effort": "",
                    "timeout_s": 8,
                },
                "base": {
                    "provider": "base-provider",
                    "model": "base-model",
                    "base_url": "https://base.invalid/v1",
                    "api_key": "FAKE-BASE-KEY",
                    "api_mode": "chat_completions",
                    "key_env": "FAKE_BASE_ENV",
                    "api_key_env": "FAKE_BASE_KEY_ENV",
                    "reasoning_effort": "low",
                    "extra_body": {"routing": ["y"]},
                    "fallback_chain": ["alt"],
                    "timeout_s": 90,
                    "temperature": 0.5,
                },
            },
            entries=[
                _entry("curator", defaults={"top_p": 0.9}, inherit_from="base", plugin="trusted-plugin")
            ],
            allow_task_override=True,
        ),
        _case(
            "pinned_model_drops_all_inherited_route",
            auxiliary={
                "curator": {"model": "pinned-model", "provider": "auto"},
                "base": {"provider": "base-provider", "model": "base-model", "timeout_s": 33},
            },
            entries=[_entry("curator", defaults={}, inherit_from="middle", plugin="side-plugin"),
                     _entry("middle", defaults={}, inherit_from="base", plugin="other-plugin")],
        ),
        _case(
            "pinned_base_url_drops_all_inherited_route",
            auxiliary={
                "curator": {"base_url": "https://pinned.invalid/v1", "provider": "auto"},
                "base": {"provider": "base-provider", "model": "base-model", "timeout_s": 33},
            },
            entries=[_entry("curator", defaults={}, inherit_from="base", plugin="side-plugin")],
        ),
        _case(
            "auto_provider_and_empty_placeholders_follow_base",
            auxiliary={
                "curator": {
                    "provider": "  AUTO  ",
                    "model": "",
                    "base_url": "",
                    "api_key": "",
                    "reasoning_effort": "",
                    "timeout_s": 0,
                },
                "base": {
                    "provider": "base-provider",
                    "model": "base-model",
                    "base_url": "https://base.invalid/v1",
                    "api_key": "FAKE-BASE-KEY",
                    "reasoning_effort": "high",
                    "timeout_s": 44,
                },
            },
            entries=[_entry("curator", defaults={}, inherit_from="base", plugin="trusted-plugin")],
            allow_task_override=True,
        ),
        _case(
            "explicit_false_reasoning_effort_is_kept",
            auxiliary={
                "curator": {"provider": "auto", "reasoning_effort": False, "timeout_s": False},
                "base": {"provider": "base-provider", "reasoning_effort": "high", "timeout_s": 44},
            },
            entries=[_entry("curator", defaults={}, inherit_from="base", plugin="trusted-plugin")],
            allow_task_override=True,
        ),
        _case(
            "empty_containers_are_not_dropped",
            auxiliary={
                "curator": {"provider": "auto", "extra_body": {}, "fallback_chain": []},
                "base": {"provider": "base-provider", "extra_body": {"x": 1}, "fallback_chain": ["a"]},
            },
            entries=[_entry("curator", defaults={}, inherit_from="base", plugin="trusted-plugin")],
            allow_task_override=True,
        ),
        _case(
            "non_string_plugin_id_cannot_override_route",
            auxiliary={
                "curator": {"provider": "auto"},
                "base": {"provider": "base-provider", "model": "base-model", "base_url": "https://base.invalid/v1"},
            },
            entries=[_entry("curator", defaults={}, inherit_from="base", plugin=12345)],
            allow_task_override=True,
        ),
        _case(
            "authoritative_task_with_plugin_inheritance",
            authoritative=True,
            auxiliary={
                "curator": {"provider": "pinned-provider", "model": "pinned-model", "timeout_s": 7},
                "base": {
                    "provider": "base-provider",
                    "model": "base-model",
                    "api_key": "FAKE-BASE-KEY",
                    "timeout_s": 71,
                },
            },
            entries=[_entry("curator", defaults={"temperature": 0.6}, inherit_from="base",
                            plugin="trusted-plugin")],
            allow_task_override=True,
        ),
        _case(
            "nested_user_value_replaces_nested_default",
            task="vision",
            auxiliary={"vision": {"extra_body": {"user": True}, "timeout_s": 3}},
            entries=[_entry(
                "vision",
                defaults={"extra_body": {"default": True, "kept": 1}, "temperature": 0.7},
            )],
        ),
        _case(
            "other_task_route_is_not_leaked",
            auxiliary={"curator": {}, "other": {"provider": "other-provider", "api_key": "FAKE-OTHER-KEY"}},
            entries=[_entry("other", defaults={"model": "other-model"})],
        ),
        _case(
            "self_inherit_is_cycle",
            auxiliary={"curator": {"provider": "auto", "timeout_s": 6}},
            entries=[_entry("curator", defaults={"temperature": 0.8}, inherit_from="curator",
                            plugin="side-plugin")],
        ),
    ]

    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases)")
    return None


if __name__ == "__main__":
    main()
