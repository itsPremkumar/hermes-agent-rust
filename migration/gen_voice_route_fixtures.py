"""Record deterministic voice-turn-route **pure** outcomes from the pinned Python.

F8 voice-turn-route port. The real source is ``agent/voice_turn_route.py``. The genuinely
pure helpers in that module are imported and CALLED DIRECTLY below, with only their
lazily-imported, fact-supplying collaborators replaced by injected stubs:

* ``_route_target``  -> ``route_target``  (which entry to bind, or ``None``)
* ``_fits``          -> ``fits``          (does the voice model fit the context window)
* ``_lowest_effort`` -> ``lowest_effort`` (static reasoning-floor knowledge)
* ``_voice_reasoning`` -> ``voice_reasoning`` (reasoning-OFF -> lowest valid level)
* ``_SessionRuntimeView.__init__`` -> ``session_own_fields`` (what surfaces report)

``begin_voice_turn_route`` itself is impure (it binds a route, mutates the agent, logs and
commits a credential-pool choice). Its *decision* — unmarked / no-route / effort-only /
bound / bind-failed-fallback / context-too-large-fallback — is mirrored in ``_decide``
below by following its source lines verbatim, but that mirror calls the five real helpers
above for every sub-decision.

No clock, env var, socket, filesystem user state or network call is made by this module.
All facts are injected; no real audio, model or audio device is involved.

Run with the pinned test python:
    <test python> migration/gen_voice_route_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from contextlib import contextmanager
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "voice_route.json"

from unittest.mock import patch  # noqa: E402

import agent.voice_turn_route as vtr  # noqa: E402

# Constants mirrored from the pinned Python sources (asserted by the freshness test).
TASK = vtr.TASK  # "voice_chat"
from agent.auxiliary_reasoning_floor import REASONING_FLOOR_EFFORT  # noqa: E402  ("low")

REASON_PROVIDER_NOT_CONFIGURED = "provider not configured"
REASON_CONTEXT_TOO_LARGE = "the conversation is larger than its context window"


def _mod(name: str, **attrs) -> types.ModuleType:
    """A minimal stand-in module for a lazily-imported, fact-supplying collaborator."""
    module = types.ModuleType(name)
    module.__dict__.update(attrs)
    return module


@contextmanager
def _voice_stubs(f: dict):
    """Inject every fact the pure helpers' lazy imports need, then yield a fake agent.

    Each stub returns the corresponding injected fact verbatim; it never reads config,
    an env var, a clock, a catalog or the network.
    """
    agent = types.SimpleNamespace(
        provider=f["agent_provider"],
        base_url=f["agent_base_url"],
        model=f["agent_model"],
        api_mode=f["api_mode"],
        tools=None,
        context_compressor=types.SimpleNamespace(threshold_tokens=f["threshold_tokens"]),
    )

    aux_client = _mod(
        "agent.auxiliary_client",
        _get_aux_model_for_provider=lambda provider, *, prefer_fast=False: f["aux_model_for_provider"],
    )
    runtime_custom = _mod(
        "hermes_cli.runtime_provider_custom",
        expand_direct_api_alias=lambda provider, base: (f["expanded_provider"], f["expanded_base_url"]),
    )
    model_metadata = _mod(
        "agent.model_metadata",
        estimate_request_tokens_rough=lambda messages, **kwargs: f["estimated_tokens"],
    )

    off = {"enabled": False}

    def known_reasoning_floor(reasoning_config, provider, base_url, model, task=None):
        # `_lowest_effort` checks `... is not off`: a *different* dict means "known to refuse".
        return {"enabled": False} if f["reasoning_floor_known"] else reasoning_config

    reasoning_floor = _mod(
        "agent.auxiliary_reasoning_floor",
        REASONING_FLOOR_EFFORT=REASONING_FLOOR_EFFORT,
        known_reasoning_floor=known_reasoning_floor,
    )
    codex_adapter = _mod(
        "agent.codex_responses_adapter",
        classify_responses_route=lambda a: types.SimpleNamespace(
            is_codex_backend=False, is_xai_responses=False
        ),
    )
    codex = _mod(
        "agent.transports.codex",
        _resolve_reasoning=lambda model, route: (f["codex_resolved_effort"], None),
    )
    anthropic = _mod(
        "agent.anthropic_adapter",
        _MANDATORY_THINKING_CLAUDE_SUBSTRINGS=("claude-",),
        _model_matches=lambda model, substrings: f["mandatory_thinking"],
    )
    transports_pkg = _mod("agent.transports")

    with patch.dict(sys.modules, {
        "agent.auxiliary_client": aux_client,
        "hermes_cli.runtime_provider_custom": runtime_custom,
        "agent.model_metadata": model_metadata,
        "agent.auxiliary_reasoning_floor": reasoning_floor,
        "agent.codex_responses_adapter": codex_adapter,
        "agent.transports": transports_pkg,
        "agent.transports.codex": codex,
        "agent.anthropic_adapter": anthropic,
    }):
        yield agent


def _facts(**overrides) -> dict:
    """A complete injected-fact bundle; cases override only what they exercise."""
    base = {
        # `begin_voice_turn_route`
        "voice_turn_pending": True,
        "has_cached_prompt": False,
        # `_route_target`
        "cfg_provider": "auto",
        "cfg_model": "",
        "cfg_base_url": "",
        "agent_provider": "openai",
        "agent_model": "gpt-main",
        "agent_base_url": "",
        "aux_model_for_provider": "gpt-4.1-mini",
        "expanded_provider": "openai",
        "expanded_base_url": "",
        # `_fits`
        "threshold_tokens": 0,
        "estimated_tokens": 0,
        # `_lowest_effort`
        "api_mode": "chat_completions",
        "reasoning_floor_known": False,
        "codex_resolved_effort": None,
        "mandatory_thinking": False,
        # `begin_voice_turn_route` effort + bind outcome
        "effort": None,
        "bind_ok": True,
    }
    base.update(overrides)
    return base


# ── mirrors that call the REAL pinned pure helpers ────────────────────────────

def _route_target_of(f: dict):
    """Call the real ``agent.voice_turn_route._route_target`` on injected facts."""
    with _voice_stubs(f) as agent:
        cfg = {"provider": f["cfg_provider"], "model": f["cfg_model"], "base_url": f["cfg_base_url"]}
        target = vtr._route_target(agent, cfg)
    if target is None:
        return None
    # The impure caller carries the rest of `cfg` through unchanged; the pure core decides
    # exactly these three routing fields.
    return {k: target[k] for k in ("provider", "model", "base_url")}


def _fits_of(f: dict) -> bool:
    """Call the real ``agent.voice_turn_route._fits`` on injected facts."""
    with _voice_stubs(f) as agent:
        return vtr._fits(agent, [], "")


def _lowest_effort_of(f: dict):
    """Call the real ``agent.voice_turn_route._lowest_effort`` on injected facts."""
    with _voice_stubs(f) as agent:
        return vtr._lowest_effort(agent)


def _voice_reasoning_of(f: dict, effort):
    """Call the real ``agent.voice_turn_route._voice_reasoning`` on injected facts."""
    with _voice_stubs(f) as agent:
        return vtr._voice_reasoning(agent, effort)


def _session_own_of(state: dict) -> dict:
    """Call the real ``agent.voice_turn_route._SessionRuntimeView.__init__``."""
    view = vtr._SessionRuntimeView(types.SimpleNamespace(), state)
    return view.__dict__["_own"]


def _decide(f: dict) -> dict:
    """Pure decision core of ``begin_voice_turn_route`` (source lines 137-173).

    The five real helpers above supply every sub-decision; only the impure glue
    (bind / warn / pool commit / prompt rewrite / cached-prompt choice) is mirrored.
    """
    if not f["voice_turn_pending"]:
        return {"verdict": "unmarked", "target": None, "reason": "",
                "reasoning_config": None, "use_cached_prompt": False}

    target = _route_target_of(f)
    effort = f["effort"]
    if target is None and effort is None:
        return {"verdict": "no_route_no_effort", "target": None, "reason": "",
                "reasoning_config": None, "use_cached_prompt": False}

    reason = ""
    verdict = "effort_only"
    if target is not None:
        if not f["bind_ok"]:
            reason = REASON_PROVIDER_NOT_CONFIGURED
            verdict = "fallback_provider_not_configured"
        elif not _fits_of(f):
            reason = REASON_CONTEXT_TOO_LARGE
            verdict = "fallback_context_too_large"
        else:
            verdict = "bound"

    # The fallback branch returns before effort is applied; bound/effort-only apply it.
    shaped = _voice_reasoning_of(f, effort) if (not reason and effort is not None) else None
    return {"verdict": verdict, "target": target, "reason": reason,
            "reasoning_config": shaped, "use_cached_prompt": bool(f["has_cached_prompt"])}


# ── cases ─────────────────────────────────────────────────────────────────────

def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict, expected) -> None:
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── route target (6) ───────────────────────────────────────────────────────
    f = _facts()
    add("route_target", "route_auto_no_model_none", f, _route_target_of(f))

    f = _facts(cfg_model="voice-small")
    add("route_target", "route_auto_model_inherits_agent", f, _route_target_of(f))

    f = _facts(cfg_model="local-voice", cfg_base_url="https://local/v1",
               expanded_provider="custom", expanded_base_url="https://local/v1")
    add("route_target", "route_auto_base_url_custom", f, _route_target_of(f))

    f = _facts(cfg_provider="gemini", cfg_model="", aux_model_for_provider="gemini-3.6-flash",
               expanded_provider="gemini")
    add("route_target", "route_provider_pinned_uses_aux", f, _route_target_of(f))

    f = _facts(cfg_provider="openai", cfg_model="gpt-main")
    add("route_target", "route_same_as_main_none", f, _route_target_of(f))

    f = _facts(cfg_provider="openai", cfg_model="gpt-audio",
               expanded_provider="custom", expanded_base_url="https://proxy.example/v1")
    add("route_target", "route_openai_alias_expand", f, _route_target_of(f))

    # ── fits (3) ───────────────────────────────────────────────────────────────
    f = _facts()
    add("fits", "fits_no_threshold_true", f, _fits_of(f))

    f = _facts(threshold_tokens=1000, estimated_tokens=999)
    add("fits", "fits_under_limit_true", f, _fits_of(f))

    f = _facts(threshold_tokens=1000, estimated_tokens=1000)
    add("fits", "fits_at_limit_false", f, _fits_of(f))

    # ── lowest effort (5) ──────────────────────────────────────────────────────
    f = _facts()
    add("lowest_effort", "lowest_default_none", f, _lowest_effort_of(f))

    f = _facts(reasoning_floor_known=True)
    add("lowest_effort", "lowest_floor_known_low", f, _lowest_effort_of(f))

    f = _facts(api_mode="codex_responses", codex_resolved_effort=None)
    add("lowest_effort", "lowest_codex_none_none", f, _lowest_effort_of(f))

    f = _facts(api_mode="codex_responses", codex_resolved_effort="medium")
    add("lowest_effort", "lowest_codex_medium", f, _lowest_effort_of(f))

    f = _facts(api_mode="anthropic_messages", mandatory_thinking=True)
    add("lowest_effort", "lowest_anthropic_mandatory_low", f, _lowest_effort_of(f))

    # ── voice reasoning shaping (3) ────────────────────────────────────────────
    f = _facts(effort={"enabled": True, "effort": "high"})
    add("voice_reasoning", "reason_enabled_passthrough", f, _voice_reasoning_of(f, f["effort"]))

    f = _facts(effort={"enabled": False}, reasoning_floor_known=True)
    add("voice_reasoning", "reason_disabled_lifted_to_floor", f, _voice_reasoning_of(f, f["effort"]))

    f = _facts(effort={"enabled": False})
    add("voice_reasoning", "reason_disabled_no_floor_passthrough", f, _voice_reasoning_of(f, f["effort"]))

    # ── session runtime view shaping (2) ───────────────────────────────────────
    full = {
        "model": "gpt-main", "provider": "openai", "requested_provider": "auto",
        "base_url": "", "api_mode": "chat_completions", "anthropic_base_url": "https://anthropic/v1",
    }
    add("session_view", "session_view_full_snapshot",
        {"snapshot": full, "reasoning_config": {"enabled": True, "effort": "low"}},
        _session_own_of({"snapshot": full, "reasoning_config": {"enabled": True, "effort": "low"}}))

    partial = {"model": "gpt-main", "provider": "openai"}
    add("session_view", "session_view_partial_null_effort",
        {"snapshot": partial, "reasoning_config": None},
        _session_own_of({"snapshot": partial, "reasoning_config": None}))

    # ── begin-turn decision (6) ────────────────────────────────────────────────
    f = _facts(voice_turn_pending=False)
    add("decide", "decide_unmarked", f, _decide(f))

    f = _facts(aux_model_for_provider="", cfg_provider="auto")
    add("decide", "decide_no_route_no_effort", f, _decide(f))

    f = _facts(aux_model_for_provider="", cfg_provider="auto",
               effort={"enabled": True, "effort": "high"})
    add("decide", "decide_effort_only", f, _decide(f))

    f = _facts(cfg_model="voice-small", effort={"enabled": False}, reasoning_floor_known=True,
               has_cached_prompt=True)
    add("decide", "decide_bound_effort_shaped", f, _decide(f))

    f = _facts(cfg_model="voice-small", bind_ok=False)
    add("decide", "decide_fallback_bind_failed", f, _decide(f))

    f = _facts(cfg_model="voice-small", threshold_tokens=1000, estimated_tokens=5000)
    add("decide", "decide_fallback_context_too_large", f, _decide(f))

    return cases


def _build() -> dict:
    return {
        "schema": {
            "task": TASK,
            "reasoning_floor_effort": REASONING_FLOOR_EFFORT,
            "reason_provider_not_configured": REASON_PROVIDER_NOT_CONFIGURED,
            "reason_context_too_large": REASON_CONTEXT_TOO_LARGE,
            "source": "agent/voice_turn_route.py",
            "helpers": [
                "_route_target", "_fits", "_lowest_effort", "_voice_reasoning",
                "_SessionRuntimeView.__init__",
            ],
            "note": "All facts injected; real pure helpers called directly. No clock/env/audio/network.",
        },
        "cases": _cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
