"""Record deterministic F3 auxiliary-hook PURE decisions from pinned Python.

Every case drives a REAL helper from ``agent/auxiliary_hooks.py`` with all impure
facts injected: the hook registry (``_has_hook``), the event bus (``_fire``), the
wall clock (``time.time``), the parent-turn contextvar (``_parent_turn_identity``)
and any observer failure. Nothing reads a real event bus, env, filesystem, clock,
network or credentials. This is the fixture source for the Rust port in
``rust/hermes_providers/src/aux_hooks.rs``.

Pinned Python helpers actually used (no invented API):

* ``agent/auxiliary_hooks.py::start_aux_call_hooks`` — the pure emission decision
  ``if not (has_pre or has_post): return None`` plus the emitted event order.
* ``_AuxCallHooks.__init__`` — task-tag classification (aux_task / api_request_id,
  retry_count -> api_call_count, plugin_id presence, message_count).
* ``_AuxCallHooks.pre`` — ``if not _has_hook(PRE): return`` and its metrics
  (``_system_prompt``, total_chars//4, tool_count, max_tokens fallback).
* ``_AuxCallHooks.post`` — ``if not _has_hook(POST): return`` and the
  ``error or streaming -> zeroed`` branch; when neither, the real
  ``_first_choice_message`` supplies finish_reason / content / tool calls.
* ``agent/auxiliary_hooks.py::begin_loop_aux_attempt`` / ``end_loop_aux_attempt``
  — the main-loop-hook suppression check (``_loop_aux_task`` present means the
  request reports through aux events, so turn-scoped ``pre/post_api_request``
  must NOT fire) and the idempotent close guard.
* ``agent/auxiliary_hooks.py::_fire`` — observer-only, fail-open dispatch: a
  raising subscriber is logged, never propagated.

`_system_prompt` and `_field` are exercised through the real pre/post payloads.
Cross-module response normalization (`_usage_summary`) is injected as a plain
dict because it belongs to ``agent.usage_pricing.normalize_usage`` (already
ported in ``hermes_providers::usage_ledger``), not to the hook decision layer.

Run with the pinned test python:
    <test python> migration/gen_aux_hooks_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_hooks as ah  # noqa: E402
import hermes_cli.lifecycle as lifecycle  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_hooks.json"

PRE = ah.PRE_AUXILIARY_CALL
POST = ah.POST_AUXILIARY_CALL

# Injected, deterministic external facts.
NOW = 1000.0
BASE_KEYS = (
    "aux_task",
    "api_request_id",
    "retry_count",
    "api_call_count",
    "model",
    "provider",
    "base_url",
    "api_mode",
    "streaming",
    "message_count",
    "plugin_id",
)
PRE_KEYS = ("total_chars", "approx_input_tokens", "tool_count", "max_tokens", "system_prompt")

CLIENT = SimpleNamespace(base_url="https://api.example.test")
RESPONSE = {
    "model": "aux-model",
    "choices": [
        {
            "message": {"role": "assistant", "content": "hello", "tool_calls": [{"id": "c1"}]},
            "finish_reason": "stop",
        }
    ],
}
USAGE = {"prompt_tokens": 7, "total_tokens": 11}


@contextmanager
def _hook_ctx(*, pre: bool, post: bool, observer_raises: bool = False):
    """Inject the registry, event bus, clock and parent-turn identity.

    Yields ``(fired, warnings)``; ``fired`` records each ``_fire`` event name in
    order and ``warnings`` counts logged observer failures. This replaces the
    real event bus with a recorder, so no plugin callback ever runs.
    """
    fired: list[str] = []
    warnings: list[str] = []

    def has_hook(name: str) -> bool:
        return pre if name == PRE else post

    def fire(name: str, **payload) -> None:
        fired.append(name)
        if observer_raises:
            raise RuntimeError("injected observer failure")

    def warn(*args, **kwargs) -> None:
        warnings.append(str(args[0]) if args else "")

    with (
        patch.object(ah, "_has_hook", has_hook),
        patch.object(ah, "_fire", fire),
        patch.object(ah.time, "time", lambda: NOW),
        patch.object(ah, "_parent_turn_identity", lambda: {"session_id": "", "task_id": "", "turn_id": "", "platform": ""}),
        patch.object(ah.logger, "warning", warn),
    ):
        yield fired, warnings


def _start(**overrides):
    """Build a real hooks handle through ``start_aux_call_hooks``."""
    kw = dict(
        aux_task="titling",
        metadata={"api_request_id": "req-1", "retry_count": 2},
        client=CLIENT,
        kwargs={"messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "abcd"}]},
        provider="prov",
        model="model-x",
        api_mode="chat_completions",
        streaming=False,
    )
    kw.update(overrides)
    return ah.start_aux_call_hooks(**kw)


def _verdict_for(fired: list[str]) -> str:
    fired_pre = PRE in fired
    fired_post = POST in fired
    return {
        (False, False): "suppress",
        (True, False): "emit_pre",
        (False, True): "emit_post",
        (True, True): "emit_pre_and_post",
    }[(fired_pre, fired_post)]


def _pre_payload(facts: dict) -> dict:
    captured: dict = {}

    def fire(name: str, **payload) -> None:
        if name == PRE:
            captured.clear()
            captured.update(payload)

    kwargs = facts["kwargs"]
    with _hook_ctx(pre=True, post=True):
        hooks = _start(kwargs=kwargs, metadata=facts["metadata"], aux_task=facts["aux_task"], streaming=False)
        with patch.object(ah, "_fire", fire):
            hooks.pre()
    return captured


def _post_payload(facts: dict) -> dict:
    captured: dict = {}

    def fire(name: str, **payload) -> None:
        if name == POST:
            captured.clear()
            captured.update(payload)

    with _hook_ctx(pre=True, post=True):
        hooks = _start(streaming=facts["streaming"])
        if facts.get("normalize_from_response"):
            # `_usage_summary` is a cross-module normalization seam; inject it.
            with patch.object(ah, "_usage_summary", lambda _response: dict(USAGE)), patch.object(ah, "_fire", fire):
                hooks.post(RESPONSE)
        else:
            with patch.object(ah, "_fire", fire):
                hooks.post(RESPONSE)
    return captured


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── event emission decisions (4) ────────────────────────────────────────────
    start_cases = []
    for pre, post, name in [
        (False, False, "no_subscribers_suppress"),
        (True, False, "pre_only"),
        (False, True, "post_only"),
        (True, True, "pre_and_post"),
    ]:
        with _hook_ctx(pre=pre, post=post) as (fired, _warnings):
            hooks = _start()
            handle = hooks is not None
            if handle:
                ah.finish_aux_call_hooks(hooks, RESPONSE)
        start_cases.append(
            {
                "name": name,
                "facts": {"pre_subscriber": pre, "post_subscriber": post},
                "expected": {"verdict": _verdict_for(fired), "handle": handle, "fired": fired},
            }
        )
    f["start_decision"] = start_cases

    # ── pre() / post() emission guards (2 + 2) ──────────────────────────────────
    pre_decision = []
    for subscribed, name in [(False, "no_pre_subscriber"), (True, "pre_subscriber")]:
        with _hook_ctx(pre=True, post=True):
            hooks = _start()
            captured: list[str] = []
            with patch.object(ah, "_has_hook", lambda n: subscribed if n == PRE else True), patch.object(
                ah, "_fire", lambda n, **kw: captured.append(n)
            ):
                hooks.pre()
        pre_decision.append(
            {
                "name": name,
                "facts": {"pre_subscriber": subscribed},
                "expected": {"verdict": "emit_pre" if captured else "suppress", "fired": captured},
            }
        )
    f["pre_decision"] = pre_decision

    post_decision = []
    for subscribed, name in [(False, "no_post_subscriber"), (True, "post_subscriber")]:
        with _hook_ctx(pre=True, post=True):
            hooks = _start()
            captured = []
            with patch.object(ah, "_has_hook", lambda n: subscribed if n == POST else True), patch.object(
                ah, "_fire", lambda n, **kw: captured.append(n)
            ):
                hooks.post(RESPONSE)
        post_decision.append(
            {
                "name": name,
                "facts": {"post_subscriber": subscribed},
                "expected": {"verdict": "emit_post" if captured else "suppress", "fired": captured},
            }
        )
    f["post_decision"] = post_decision

    # ── main-loop-hook suppression (2 + 2) ──────────────────────────────────────
    loop_cases = []
    for present, name in [(True, "loop_aux_task_present"), (False, "normal_agent")]:
        agent = SimpleNamespace(client=CLIENT, provider="p", model="m", api_mode="cc")
        if present:
            agent._loop_aux_task = ("titling", {"retry_count": 0})
        with patch.object(ah, "start_aux_call_hooks", lambda **kw: "HANDLE"), patch.object(
            ah, "end_loop_aux_attempt", lambda *a, **kw: None
        ):
            started = ah.begin_loop_aux_attempt(agent, {}, "req-1")
        loop_cases.append(
            {
                "name": name,
                "facts": {"loop_aux_task_present": present},
                "expected": {
                    "verdict": "loop_aux_suppress_main" if started else "main_loop",
                    "main_loop_api_request_allowed": not started,
                },
            }
        )
    f["loop_aux_decision"] = loop_cases

    close_cases = []
    for open_hooks, name in [(True, "open_pair_closed"), (False, "no_open_pair")]:
        agent = SimpleNamespace()
        if open_hooks:
            agent._loop_aux_hooks = "HANDLE"
        with patch.object(ah, "finish_aux_call_hooks") as fin:
            ah.end_loop_aux_attempt(agent)
        closed = getattr(agent, "_loop_aux_hooks", None) is None and fin.called
        close_cases.append(
            {"name": name, "facts": {"open_hooks": open_hooks}, "expected": {"closed": closed}}
        )
    f["close_loop_aux"] = close_cases

    # ── observer-only fail-open (3) ─────────────────────────────────────────────
    # Exercise the real `_fire` with the real `invoke_hook` binding replaced by a
    # deterministic recorder/raiser. `call_proceeds` is always True (fail-open).
    fire_cases = []
    for verdict, raises, name in [
        ("emit_pre", False, "observer_ok"),
        ("emit_pre", True, "observer_raises"),
        ("suppress", True, "no_dispatch_observer_raises"),
    ]:
        event = PRE if verdict != "suppress" else None
        raised_out = False
        warnings: list[str] = []
        if event is not None:
            def invoke(_name, **_payload):
                if raises:
                    raise RuntimeError("injected observer failure")

            with patch.object(lifecycle, "invoke_hook", invoke), patch.object(ah.logger, "warning", lambda *a, **kw: warnings.append("warn")):
                try:
                    ah._fire(event, aux_task="titling")
                except Exception:
                    raised_out = True
        fire_cases.append(
            {
                "name": name,
                "facts": {"verdict": verdict, "observer_raises": raises},
                "expected": {
                    "propagated": raised_out,
                    "warning_logged": bool(warnings),
                    "call_proceeds": True,
                },
            }
        )
    f["dispatch_fail_open"] = fire_cases

    # ── system prompt extraction (4) ───────────────────────────────────────────
    sp_inputs = [
        ("system_kwarg", [], {"system": "SYS"}),
        ("instructions_kwarg", [], {"instructions": "INST"}),
        ("first_message", [{"role": "system", "content": "FIRST"}, {"role": "user", "content": "u"}], {}),
        ("none", [{"role": "user", "content": "u"}], {}),
    ]
    f["system_prompt"] = [
        {
            "name": name,
            "facts": {"messages": messages, "kwargs": kwargs},
            "expected": {"value": ah._system_prompt(messages, kwargs)},
        }
        for name, messages, kwargs in sp_inputs
    ]

    # ── task-tag classification in the base payload (2) ────────────────────────
    base_defaults = {
        "base_url": "https://api.example.test",
        "model": "model-x",
        "provider": "prov",
        "api_mode": "chat_completions",
        "streaming": False,
    }
    base_cases = [
        {
            "name": "plugin_initiated_call",
            "facts": {
                **base_defaults,
                "aux_task": "titling",
                "metadata": {"api_request_id": "req-9", "retry_count": 2, "plugin_id": "plug-7"},
                "kwargs": {"messages": [{"role": "user", "content": "x"}]},
            },
        },
        {
            "name": "default_metadata",
            "facts": {
                **base_defaults,
                "aux_task": "",
                "metadata": {},
                "kwargs": {"input": [{"role": "user", "content": "y"}]},
            },
        },
    ]
    f["base_payload"] = []
    for case in base_cases:
        p = _pre_payload(case["facts"])
        base = {k: p.get(k) for k in BASE_KEYS}
        f["base_payload"].append({**case, "expected": {"base": base}})

    # ── pre payload metrics (2) ─────────────────────────────────────────────────
    metric_cases = [
        {
            "name": "messages_and_tools",
            "facts": {
                "aux_task": "titling",
                "metadata": {"api_request_id": "req-1", "retry_count": 0},
                "kwargs": {
                    "messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "abcd"}],
                    "tools": [{"name": "a"}, {"name": "b"}],
                    "max_tokens": 128,
                },
            },
        },
        {
            "name": "input_fallback_max_completion_tokens",
            "facts": {
                "aux_task": "compression",
                "metadata": {"retry_count": 0},
                "kwargs": {"input": [{"role": "user", "content": "12345678"}], "max_completion_tokens": 64},
            },
        },
    ]
    f["pre_metrics"] = []
    for case in metric_cases:
        p = _pre_payload(case["facts"])
        expected = {
            "total_chars": sum(len(str((m.get("content") if isinstance(m, dict) else None) or "")) for m in case["facts"]["kwargs"].get("messages") or case["facts"]["kwargs"].get("input") or []),
            "approx_input_tokens": p.get("approx_input_tokens"),
            "tool_count": p.get("tool_count"),
            "max_tokens": p.get("max_tokens"),
            "system_prompt": p.get("system_prompt"),
        }
        f["pre_metrics"].append({**case, "expected": expected})

    # ── post payload branch (2) ─────────────────────────────────────────────────
    post_cases = [
        {
            "name": "streaming_zeroed",
            "facts": {"streaming": True, "error_present": False, "response": RESPONSE, "normalize_from_response": False},
        },
        {
            "name": "from_response",
            "facts": {"streaming": False, "error_present": False, "response": RESPONSE, "normalize_from_response": True},
        },
    ]
    f["post_branch"] = []
    for case in post_cases:
        p = _post_payload(case["facts"])
        f["post_branch"].append(
            {
                **case,
                "expected": {
                    "shape": "zeroed" if p.get("usage") is None else "from_response",
                    "finish_reason": p.get("finish_reason"),
                    "response_model": p.get("response_model"),
                    "assistant_content_chars": p.get("assistant_content_chars"),
                    "assistant_tool_call_count": p.get("assistant_tool_call_count"),
                    "usage_is_none": p.get("usage") is None,
                    "response_is_none": p.get("response") is None,
                },
            }
        )

    total = sum(len(v) for v in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
