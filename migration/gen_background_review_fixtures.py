"""Record deterministic pure background-review gating/scheduling decisions from pinned Python.

F4 port of the CPU-bound, no-I/O slice of ``agent/background_review.py``. The REAL helpers are
imported directly and *executed* on injected facts (all 50 module-level defs were enumerated; the
genuinely pure decision cores are replayed, the side-effect-only ones are documented in the Rust
module docstring). Every input below is a literal injected fact: no real thread, clock, env, fs,
network, LLM, secret or agent mutation. The Rust replay is
``rust/hermes_core/tests/background_review_parity.rs``.

Pinned i18n strings (``locales/en.yaml``, ``display.review.*``) are captured once with the real
``t()`` and injected into the fixture as a translation map; a deterministic ``.format`` renderer
backed by that map replaces ``t`` while the real helpers run, so the fixture is locale-independent.
Set-derived outputs (tool-call ids, tool keys, whitelists) are normalized to sorted lists.

Run with the pinned test python:
    <test python> migration/gen_background_review_fixtures.py
"""

from __future__ import annotations

import copy
import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.background_review as br  # noqa: E402
from agent.i18n import t as real_t  # noqa: E402
from hermes_constants import parse_reasoning_effort  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "background_review.json"

_I18N_KEYS = (
    "display.review.label.skill", "display.review.label.memory", "display.review.label.user",
    "display.review.memory_op_line", "display.review.skill_patched_verbose",
    "display.review.skill_changed_verbose", "display.review.skill_message_verbose",
    "display.review.skill_action", "display.review.label_updated", "display.review.skill_result",
    *(f"display.review.skill_verb.{verb}" for verb in
      ("created", "rewritten", "patched", "written", "removed", "deleted")),
    "display.review.summary_cli", "display.review.summary_callback",
)


def _translations() -> dict[str, str]:
    """Capture the pinned en strings once; injected into every case as facts."""
    return {key: real_t(key) for key in _I18N_KEYS}


def _make_t(table: dict[str, str]):
    def fake_t(key: str, **kwargs) -> str:
        template = table.get(key, key)
        return template.format(**kwargs) if kwargs else template

    return fake_t


# ---- deterministic execution of the real helpers ---------------------------


def _task_block(cfg):
    return br._task_block(cfg)


def _task_config(inp, cfg):
    with patch("hermes_cli.config.load_config_readonly", return_value=cfg):
        return br._background_review_task_config(inp["task_cfg"])


def _input_budget(inp, cfg, task):
    with patch.object(br, "_background_review_task_config", return_value=task):
        return br._review_input_token_budget(
            inp["task_cfg"],
            SimpleNamespace(context_compressor=SimpleNamespace(
                context_length=inp["context_window"])),
        )


def _context_budget(inp):
    return br._context_derived_review_input_budget(
        SimpleNamespace(context_compressor=SimpleNamespace(
            context_length=inp["context_window"])))


def _settings(inp, cfg):
    def load():
        if inp["config_read_fails"]:
            raise RuntimeError("injected config read failure")
        return cfg

    with patch("agent.safe_worker_policy.safe_worker_enabled", return_value=inp["safe_worker"]), \
            patch("gateway.session_finite.finite_turn_required", return_value=inp["finite_turn"]), \
            patch("hermes_cli.config.load_config_readonly", side_effect=load):
        return br.load_background_review_settings()


def _routing(inp, cfg, task):
    parent = inp["parent"]
    rt = {
        "api_key": parent["runtime_api_key"], "base_url": parent["runtime_base_url"],
        "api_mode": parent["api_mode"], "credential_pool": parent["runtime_credential_pool"],
        "request_overrides": copy.deepcopy(parent["request_overrides"]),
        "max_tokens": parent["max_tokens"], "command": parent["acp_command"],
        "args": copy.deepcopy(parent["acp_args"]),
    }
    agent = SimpleNamespace(
        provider=parent["provider"], model=parent["model"], acp_command=parent["acp_command"],
        acp_args=parent["acp_args"], max_tokens=parent["max_tokens"],
        _current_main_runtime=lambda: rt,
    )
    for key in ("provider", "model", "base_url", "reasoning_config", "ephemeral_system_prompt",
                "prefill_messages", "enabled_toolsets", "disabled_toolsets"):
        setattr(agent, key, parent.get(key))
    for key in br._PROVIDER_PIN_ATTRS:
        setattr(agent, key, parent.get(key))
    agent._credential_pool = parent["runtime_credential_pool"]
    agent.request_overrides = copy.deepcopy(parent["request_overrides"])

    def resolve(**kwargs):
        if not inp["runtime_resolve_ok"]:
            raise RuntimeError("injected route resolution failure")
        return copy.deepcopy(inp["routed_runtime"])

    with patch.object(br, "_background_review_task_config", return_value=task), \
            patch("hermes_cli.runtime_provider.resolve_runtime_provider", side_effect=resolve), \
            patch.object(br, "_warn_review_routing_fallback", return_value=None):
        runtime = br._resolve_review_runtime(agent, inp["task_cfg"])
    return runtime, agent


def _can_emit(inp):
    parent = inp["parent"]
    client = None
    if parent["client_present"]:
        cls = type("_FakeClient", (), {
            "SUPPORTS_HERMES_TOOL_CALLS": parent["client_type_supports"],
        })
        client = cls()
        if parent["client_supports"] is not None:
            client.SUPPORTS_HERMES_TOOL_CALLS = parent["client_supports"]
    return br._parent_can_emit_tool_calls(SimpleNamespace(client=client))


def _whitelist(inp, task, review_memory):
    agent = SimpleNamespace(
        _memory_enabled=inp["parent"]["memory_enabled"],
        _user_profile_enabled=inp["parent"]["user_profile_enabled"],
    )

    def defs(*, enabled_toolsets=None, quiet_mode=True):
        names = (inp["tool_names_memory_skills"] if enabled_toolsets == ["memory", "skills"]
                 else inp["tool_names_skills"])
        return [{"function": {"name": name}} for name in names]

    with patch.object(br, "_background_review_task_config", return_value=task), \
            patch("model_tools.get_tool_definitions", side_effect=defs):
        allowed, extra = br._review_tool_whitelist(agent, inp["task_cfg"], review_memory)
    return sorted(allowed), sorted(extra)


def _reasoning_config(inp, task):
    with patch.object(br, "_background_review_task_config", return_value=task), \
            patch("hermes_constants.parse_reasoning_effort", return_value=inp["parsed_effort"]), \
            patch.object(br, "_warn_review_routing_fallback", return_value=None), \
            patch.object(br.logger, "warning", return_value=None):
        return br._routed_reasoning_config(inp["task_cfg"])


def _fork_kwargs(inp, runtime, routed, max_iterations=br._REVIEW_MAX_ITERATIONS):
    agent = SimpleNamespace(
        model=inp["parent"]["model"], provider=inp["parent"]["provider"],
        platform=inp["parent"]["platform"], session_id=inp["parent"]["session_id"],
        enabled_toolsets=inp["parent"]["enabled_toolsets"],
        disabled_toolsets=inp["parent"]["disabled_toolsets"],
        reasoning_config=inp["parent"]["reasoning_config"],
        ephemeral_system_prompt=inp["parent"]["ephemeral_system_prompt"],
        prefill_messages=inp["parent"]["prefill_messages"],
        acp_command=inp["parent"]["acp_command"], acp_args=inp["parent"]["acp_args"],
        max_tokens=inp["parent"]["max_tokens"],
    )
    for key in br._PROVIDER_PIN_ATTRS:
        setattr(agent, key, inp["parent"].get(key))
    with patch.object(br, "_same_model_parity_kwargs", return_value=copy.deepcopy(inp["parity_kwargs"])), \
            patch.object(br, "_routed_reasoning_config",
                         return_value=inp["parsed_effort"] if routed else None):
        return br._fork_init_kwargs(agent, runtime, routed, max_iterations, inp["task_cfg"])


def _prompt(inp, verbose_map):
    name = br._PROMPT_NAME_BY_SCOPE[
        (inp["scope"]["review_memory"], inp["scope"]["review_skills"])]
    base = verbose_map.get(name, getattr(br, name))
    agent = SimpleNamespace(**{name: base})

    def target():
        return None

    agent._target = target
    with patch.object(br, "_run_review_in_thread", return_value=None):
        _target, prompt = br.spawn_background_review_thread(
            agent, [], review_memory=inp["scope"]["review_memory"],
            review_skills=inp["scope"]["review_skills"], focus=inp["focus"],
            task_cfg=inp["task_cfg"], explicit=False)
    return {"name": name, "suffix": prompt[len(base):] if prompt.startswith(base) else prompt}


def _message_view(inp, verbose_map):
    messages = inp["review_messages"]
    msg_texts = [br._msg_text(m) for m in messages]
    digest = br._digest_history(messages)
    all_ids, details = br._collect_review_call_details(messages)
    detail_list = [[tcid, details[tcid]] for tcid in sorted(details)]
    prior_ids, prior_contents = br._prior_tool_keys(inp["prior_snapshot"])
    summary = br.summarize_background_review_actions(
        messages, inp["prior_snapshot"], notification_mode=inp["notification_mode"])
    classification = br._classify_review_result(summary)
    return {
        "msg_texts": msg_texts,
        "digest": digest,
        "call_all_ids": sorted(all_ids),
        "call_details": detail_list,
        "prior_ids": sorted(prior_ids),
        "prior_contents": sorted(prior_contents),
        "summary": summary,
        "classification": classification,
    }


def _metadata(inp):
    m = inp["metadata"]

    class Agent:
        _memory_write_origin = m["write_origin"]
        _memory_write_context = m["execution_context"]
        session_id = m["session_id"]
        _parent_session_id = m["parent_session_id"]
        platform = m["platform"]

    with patch.dict(os.environ, {"HERMES_SESSION_SOURCE": m["env_source"]}):
        return br.build_memory_write_metadata(
            Agent(), task_id=m["task_id"], tool_call_id=m["tool_call_id"])


def _publish(actions):
    emitted = {}

    class Agent:
        background_review_callback = lambda self, text: emitted.setdefault("callback", text)

        def _safe_print(self, text):
            emitted.setdefault("cli", text)

    br._publish_review_summary(Agent(), actions)
    summary = " · ".join(dict.fromkeys(actions))
    return {
        "summary": summary,
        "cli": emitted.get("cli", ""),
        "callback": emitted.get("callback", ""),
    }


def _expected(inp, translations):
    fake_t = _make_t(translations)
    with patch.object(br, "t", side_effect=fake_t):
        cfg = inp["cfg"]
        task = _task_config(inp, cfg)
        routing, _agent = _routing(inp, cfg, task)
        routed = bool(routing.get("routed"))
        review_memory = inp["scope"]["review_memory"]
        allowed, extra = _whitelist(inp, task, review_memory)
        reasoning = _reasoning_config(inp, task)
        verbose_map = {}
        for name in br._PROMPT_NAME_BY_SCOPE.values():
            verbose_map[name] = getattr(br, name)
        prompt = _prompt(inp, verbose_map)
        message_view = _message_view(inp, verbose_map)
        settings_enabled, settings_task = _settings(inp, cfg)
        publish = _publish(message_view["summary"])
        extra_list = ", ".join(extra)
        result = {
            "task_block": _task_block(cfg),
            "task_config": task,
            "context_budget": _context_budget(inp),
            "input_budget": _input_budget(inp, cfg, task),
            "settings_enabled": settings_enabled,
            "settings_task": settings_task,
            "routing_routed": routed,
            "routing_runtime": routing,
            "can_emit": _can_emit(inp),
            # _run_review_in_thread: skip a fork that cannot act unless it is routed to a
            # tool-call-capable model (the routed runtime check is injected above).
            "spawn_skip": (not _can_emit(inp)) and not routed,
            "whitelist_allowed": allowed,
            "whitelist_extra": extra,
            "deny_extra": f" Configured extra tools also allowed: {extra_list}." if extra else "",
            "prompt_extra": f" Exception — these configured tools are also allowed: {extra_list}." if extra else "",
            "reasoning_config": reasoning,
            "fork_kwargs": _fork_kwargs(inp, routing, routed),
            "prompt_name": prompt["name"],
            "prompt_suffix": prompt["suffix"],
            "memory_phrase_deny": " and memory for notes (add only)" if "memory" in allowed else "",
            "memory_phrase_prompt": "memory and skill " if "memory" in allowed else "skill ",
            **message_view,
            "metadata": _metadata(inp),
            "auto_deny": br._bg_review_auto_deny("rm -rf /", "dangerous"),
            "skip_secret": br._bg_review_skip_secret("MY_KEY", "enter key"),
            "publish_summary": publish["summary"],
            "publish_cli": publish["cli"],
            "publish_callback": publish["callback"],
        }
        return result


# ---- deterministic cases ---------------------------------------------------


def _deep_update(base, overrides):
    for key, value in overrides.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            _deep_update(base[key], value)
        else:
            base[key] = copy.deepcopy(value)
    return base


def _tool_msg(tcid, content, *, success=True, extra=None):
    data = {"success": success}
    if extra:
        data.update(extra)
    message = {"role": "tool", "tool_call_id": tcid} if tcid else {"role": "tool"}
    message["content"] = content if isinstance(content, str) else json.dumps(data)
    return message


def _assistant_call(tcid, name, arguments="{}"):
    return {
        "role": "assistant",
        "tool_calls": [{"id": tcid, "function": {"name": name, "arguments": arguments}}],
    }


def _cfg(enabled=True, *, extra=None, effort=None, max_input_tokens=None):
    task = {"enabled": enabled}
    if extra is not None:
        task["extra_tools"] = extra
    if effort is not None:
        task["reasoning_effort"] = effort
    if max_input_tokens is not None:
        task["max_input_tokens"] = max_input_tokens
    return {"auxiliary": {"background_review": task}}


def _base_input():
    return {
        "cfg": _cfg(),
        "task_cfg": None,
        "context_window": 200_000,
        "safe_worker": False,
        "finite_turn": False,
        "config_read_fails": False,
        "parent": {
            "provider": "openai", "model": "gpt-4o",
            "api_mode": "chat_completions", "api_key": "sk-fake",
            "base_url": "https://api.openai.com/v1", "platform": "cli",
            "client_present": True, "client_supports": None, "client_type_supports": None,
            "runtime_api_key": "sk-fake", "runtime_base_url": None,
            "runtime_credential_pool": None, "request_overrides": {},
            "max_tokens": None, "acp_command": None, "acp_args": [],
            "enabled_toolsets": None, "disabled_toolsets": None,
            "session_id": "sess-1", "parent_session_id": "sess-0",
            "memory_enabled": True, "user_profile_enabled": False,
            "warned_routing": False, "warned_effort": False,
            "reasoning_config": None, "ephemeral_system_prompt": None,
            "prefill_messages": [],
            "providers_allowed": None, "providers_ignored": None,
            "providers_order": None, "provider_sort": None,
            "provider_require_parameters": None, "provider_data_collection": None,
        },
        "runtime_resolve_ok": True,
        "routed_runtime": {
            "provider": "nous", "model": "review-model", "api_key": None, "base_url": None,
            "api_mode": "chat_completions", "credential_pool": None, "command": None,
            "request_overrides": {}, "args": [], "routed": True,
        },
        "parsed_effort": None,
        "scope": {"review_memory": False, "review_skills": True},
        "focus": "",
        "tool_names_skills": ["skill_view", "skills_list", "skill_manage"],
        "tool_names_memory_skills": ["memory", "skill_view", "skills_list", "skill_manage"],
        "review_messages": [],
        "prior_snapshot": [],
        "notification_mode": "on",
        "translations": {},
        "metadata": {
            "write_origin": None, "execution_context": None,
            "session_id": "sess-1", "parent_session_id": "sess-0",
            "platform": "cli", "env_source": "cli",
            "task_id": None, "tool_call_id": None,
        },
        "parity_kwargs": {},
    }


def case(name, **overrides):
    return _deep_update({"name": name, "input": _base_input()}, {"input": overrides})


_MEMORY_PAYLOAD = json.dumps({
    "success": True, "target": "memory",
    "message": "Memory updated",
    "operations": [{"action": "add", "content": "Use the review model for cold caches"}],
})
_SKILL_PAYLOAD = json.dumps({
    "success": True, "operations_applied": True,
    "results": [{"success": True, "action": "patch", "name": "review-skill",
                 "file_path": None}],
})
_PATCH_PAYLOAD = json.dumps({
    "success": True, "target": "skill",
    "_change": {"old": "old line", "new": "new line"},
})

CASES = [
    # 1. Defaults: same-model (unrouted), skills-only, no activity, metadata fallbacks.
    case("default_skills_only"),
    # 2. Combined review (memory + skills) enables the memory tool and prompt wording.
    case("combined_review_memory_tool", scope={"review_memory": True, "review_skills": True},
         tool_names_skills=["skill_view", "skills_list", "skill_manage"],
         tool_names_memory_skills=["memory", "skill_view", "skills_list", "skill_manage"]),
    # 3. Routed to a different model: routing decision flips and reasoning effort pin is honored.
    case("routed_different_model",
         cfg=_cfg(effort="high"),
         task_cfg={"provider": "nous", "model": "review-model", "reasoning_effort": "high"},
         parsed_effort={"enabled": True, "effort": "high"},
         scope={"review_memory": True, "review_skills": True}, focus="fix the cache rule"),
    # 4. Auto route ("auto") never routes.
    case("auto_provider_no_route", cfg=_cfg(), task_cfg={"provider": "auto", "model": "x"}),
    # 5. Same provider/model as parent never routes.
    case("same_model_as_parent_no_route",
         task_cfg={"provider": "openai", "model": "gpt-4o"}),
    # 6. Route resolution failure falls back to the parent runtime.
    case("route_resolution_failure", runtime_resolve_ok=False,
         task_cfg={"provider": "nous", "model": "review-model"}),
    # 7-9. Input-token budget: explicit, disabled (<=0), malformed -> derived.
    case("explicit_input_budget", cfg=_cfg(max_input_tokens=250_000)),
    case("disabled_input_budget", cfg=_cfg(max_input_tokens=0)),
    case("malformed_input_budget_derived", cfg=_cfg(max_input_tokens="n/a"), context_window=400_000),
    # 10. Unknown context window -> conservative fallback.
    case("unknown_context_window", context_window="unknown"),
    # 11. Bool context window is not an int (Python bool-is-int guard).
    case("bool_context_window", context_window=True),
    # 12-14. Settings gate: safe worker, finite gateway turn, fail-open config read.
    case("safe_worker_disables", safe_worker=True),
    case("finite_turn_disables", finite_turn=True),
    case("config_read_fails_open", config_read_fails=True),
    # 15. Explicit disabled flag in config.
    case("explicitly_disabled", cfg=_cfg(enabled=False)),
    # 16. Parent client cannot emit tool calls -> spawn gate skips (unless routed).
    case("no_tool_call_support", parent={"client_supports": False}),
    # 17. Class-level support flag wins when instance flag absent.
    case("class_level_tool_call_support", parent={"client_type_supports": True}),
    # 18. Configured extra tools admitted to the whitelist (sorted, deterministic).
    case("extra_tools_whitelisted", cfg=_cfg(extra=["zeta_tool", "alpha_tool", " read_file "]),
         task_cfg={"extra_tools": ["zeta_tool", "alpha_tool", " read_file "]},
         scope={"review_memory": False, "review_skills": True}),
    # 19. Focus text appended to the chosen prompt.
    case("focus_appended", focus="  prioritize the cache rule  ",
         scope={"review_memory": True, "review_skills": False}),
    # 20. Memory-only prompt selection.
    case("memory_only_prompt", scope={"review_memory": True, "review_skills": False}),
    # 21. Neither scope -> skill prompt default.
    case("no_scope_defaults_to_skill", scope={"review_memory": False, "review_skills": False}),
    # 22. Action summary: memory add + skill patch + verbose previews + prior dedupe.
    case("action_summary_mixed",
         review_messages=[
             _assistant_call("c1", "memory", '{"action":"add","target":"memory","content":"persisted fact"}'),
             _assistant_call("c2", "skill_manage", '{"action":"patch","name":"skill-x"}'),
             _tool_msg("c1", _MEMORY_PAYLOAD),
             {"role": "tool", "content": _PATCH_PAYLOAD},
             _tool_msg("c2", _SKILL_PAYLOAD),
         ],
         prior_snapshot=[{"role": "tool", "tool_call_id": "old1", "content": "skipped"}],
         notification_mode="verbose"),
    # 23. Generic (non-verbose) summary with inherited tool rows suppressed by content.
    case("summary_generic_prior_suppressed",
         review_messages=[_tool_msg(None, _MEMORY_PAYLOAD)],
         prior_snapshot=[{"role": "tool", "content": _MEMORY_PAYLOAD}]),
    # 24. Notification off -> no actions, classification none, empty publish.
    case("notifications_off", review_messages=[_tool_msg("c1", _MEMORY_PAYLOAD)],
         notification_mode="OFF"),
    # 25. Digest path (>24 msgs): tool-first keep extension, older-turn digest lines and the
    #     user/assistant/tool message-text forms. The kept tail starts on a tool row, so the
    #     tail grows by one before the digest is built.
    case("digest_tool_first_keep", context_window=300_000, runtime_resolve_ok=True,
         task_cfg={"provider": "nous", "model": "review-model"},
         review_messages=[
             {"role": "user", "content": [{"type": "text", "text": "old question"}, {"ignored": 1}]},
             {"role": "assistant", "content": "  answer with\nnewline  ",
              "tool_calls": [{"function": {"name": "read_file"}}, {"function": {"name": "x"}}]},
             {"role": "user", "content": "second question"},
             *[{"role": "tool", "content": f"kept result {i}"} for i in range(24)],
         ]),
]


def main() -> None:
    translations = _translations()
    cases = []
    with patch.object(br, "logger"):  # deterministic: no log lines from the real helpers
        for source in CASES:
            inp = copy.deepcopy(source["input"])
            inp["translations"] = translations
            # `parsed_effort` is the real pure `parse_reasoning_effort` result, injected as a
            # fact; the Rust port never calls it (it belongs to hermes_constants, a sibling slice).
            effort = ((inp["task_cfg"] or {}).get("reasoning_effort")
                      if isinstance(inp["task_cfg"], dict) else None)
            inp["parsed_effort"] = parse_reasoning_effort(effort)
            expected = _expected(inp, translations)
            cases.append({"name": source["name"], "input": inp, "expected": expected})
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
