"""Record deterministic init-time Ollama num_ctx decisions from the pinned Python.

F4 agent-init port of the CPU-bound decision layer of ``agent/agent_init_ollama.py``:
the explicit ``model.ollama_num_ctx`` override, the local-server ``/api/show`` probe, the
``model.context_length`` VRAM cap, the info-log source label and the compressor clamp to the
served window. Every read is injected as a literal fact — no clock, env, filesystem, network,
config, lock, agent or LLM read.

The REAL functions are imported from the real source file and *executed* on injected facts:

* ``_configure_ollama_num_ctx`` (``agent/agent_init_ollama.py:10-48``).
* ``_clamp_compressor_to_ollama_num_ctx`` (``:51-68``).

Their side-effecting boundaries (``_ra`` logger, ``is_local_server``, ``query_ollama_num_ctx``
and ``context_compressor.update_model``) are replaced with recording fakes before each call, so
the recorded expectations come from the real Python bodies rather than a re-implementation. The
three imported dependency modules are stubbed only at import time; all three globals are patched
during every call, so this changes none of the decisions under test and keeps fixture generation
dependency-free.

The Rust replay is ``rust/hermes_core/tests/agent_init_ollama_parity.rs``

Run with the pinned test python:
  <test python> migration/gen_agent_init_ollama_fixtures.py
"""

from __future__ import annotations

import importlib.util
import json
import sys
import types
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "agent_init_ollama.json"


def _load_real_module() -> types.ModuleType:
    """Load the real ``agent_init_ollama.py`` source with its three boundary imports stubbed.

    ``_ra`` (logger access), ``query_ollama_num_ctx`` (HTTP probe) and ``is_local_server``
    (endpoint classification) are the only imports the two helpers use; the generator replaces
    all three with injected fakes before calling them. Stubbing them at import time avoids pulling
    in the full agent dependency tree and performs no network, env, clock or filesystem read
    beyond loading the source file itself.
    """
    stubs: dict[str, types.ModuleType] = {}
    for name, attrs in (
        ("agent", {}),
        (
            "agent.agent_runtime_helpers",
            {"_ra": lambda: None},
        ),
        (
            "agent.model_metadata",
            {"query_ollama_num_ctx": lambda *args, **kwargs: None},
        ),
        (
            "agent.process_transport",
            {"is_local_server": lambda *args, **kwargs: False},
        ),
    ):
        module = types.ModuleType(name)
        if name == "agent":
            module.__path__ = [str(_REPO / "agent")]
        for attr, value in attrs.items():
            setattr(module, attr, value)
        stubs[name] = module

    saved = {name: sys.modules.get(name) for name in stubs}
    try:
        sys.modules.update(stubs)
        spec = importlib.util.spec_from_file_location(
            "agent_init_ollama_under_test", _REPO / "agent" / "agent_init_ollama.py"
        )
        if spec is None or spec.loader is None:
            raise RuntimeError("cannot load agent/agent_init_ollama.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module
    finally:
        for name, previous in saved.items():
            if previous is None:
                sys.modules.pop(name, None)
            else:
                sys.modules[name] = previous


_real_module = _load_real_module()


# ---- recording fakes for the side-effecting boundaries ----------------------


class _FakeLogger:
    def __init__(self) -> None:
        self.records: list[tuple[str, str, tuple[object, ...]]] = []

    def debug(self, msg: str, *args: object) -> None:
        self.records.append(("debug", msg, args))

    def info(self, msg: str, *args: object) -> None:
        self.records.append(("info", msg, args))


class _FakeCompressor:
    def __init__(self, window: int) -> None:
        self.context_length = window
        self.calls: list[dict[str, object]] = []

    def update_model(self, **kwargs: object) -> None:
        self.calls.append(kwargs)


class _FakeAgent:
    def __init__(self, facts: dict) -> None:
        self.base_url = facts["base_url"]
        self.provider = facts["provider"]
        self.model = facts["model"]
        self.api_mode = facts["api_mode"]
        self.quiet_mode = facts["quiet_mode"]
        # :23 — a non-string key (callable token provider) is coerced to "" by the real helper.
        self.api_key = (
            facts["api_key"] if facts["api_key_is_string"] else (lambda: "not-a-string-key")
        )
        self.context_compressor = _FakeCompressor(facts["compressor_context_length"])


# ---- expected verdict, produced by executing the REAL functions -------------


def _expected(facts: dict) -> dict:
    """Run both real helpers on injected facts and observe their decisions and log branches."""
    logger = _FakeLogger()
    calls: list[tuple[object, ...]] = []

    def detector(model: str, base_url: str, api_key: str = "") -> int:
        calls.append(("query_ollama_num_ctx", model, base_url, api_key))
        if facts["detection_raises"]:
            raise RuntimeError("detector failed")
        return facts["detected_num_ctx"]

    def local(base_url: str, provider: str) -> bool:
        calls.append(("is_local_server", base_url, provider))
        return facts["is_local_server"]

    agent = _FakeAgent(facts)
    model_cfg = {} if facts["override"] is None else {"ollama_num_ctx": facts["override"]}
    with (
        patch.object(_real_module, "_ra", lambda: types.SimpleNamespace(logger=logger)),
        patch.object(_real_module, "is_local_server", local),
        patch.object(_real_module, "query_ollama_num_ctx", detector),
    ):
        _real_module._configure_ollama_num_ctx(
            agent, model_cfg, facts["config_context_length"]
        )
        num_ctx = agent._ollama_num_ctx
        _real_module._clamp_compressor_to_ollama_num_ctx(agent)
        updates = agent.context_compressor.calls

    def args_for(level: str, msg: str) -> tuple[object, ...] | None:
        return next(
            (args for log_level, log_msg, args in logger.records if log_level == level and log_msg == msg),
            None,
        )

    cap_args = args_for("info", "Ollama num_ctx capped: %d -> %d (model.context_length override)")
    info_args = args_for("info", "Local server num_ctx: will request %d tokens (%s)")
    clamp_args = args_for("info", "Compressor window clamped to Ollama num_ctx: %d -> %d")
    probe_calls = [call for call in calls if call[0] == "query_ollama_num_ctx"]

    # The update_model arguments are pure pass-through of injected facts (:65-68); assert their
    # exact shape here so the real call is pinned even though the Rust layer reports only the
    # clamp decision.
    if updates:
        assert updates[0] == {
            "model": facts["model"],
            "context_length": num_ctx,
            "base_url": facts["base_url"],
            "api_key": agent.api_key,
            "provider": facts["provider"],
            "api_mode": facts["api_mode"],
        }
        assert clamp_args == (facts["compressor_context_length"], num_ctx)
    else:
        assert clamp_args is None

    return {
        "num_ctx": {
            "num_ctx": num_ctx,
            "invalid_override_logged": args_for(
                "debug", "Invalid ollama_num_ctx config value: %r"
            )
            is not None,
            "detection_attempted": bool(probe_calls),
            "detection_api_key": probe_calls[0][3] if probe_calls else None,
            "detection_accepted": (
                bool(probe_calls)
                and not facts["detection_raises"]
                and facts["detected_num_ctx"] > 0
            ),
            "detection_failed_logged": args_for(
                "debug", "Local server num_ctx detection failed: %s"
            )
            is not None,
            "cap_applied": cap_args is not None,
            "cap_from": cap_args[0] if cap_args else None,
            "cap_to": facts["config_context_length"],
            "info_logged": info_args is not None,
            "info_source": info_args[1] if info_args else None,
        },
        "clamp": {
            "applied": bool(updates),
            "from": agent.context_compressor.context_length,
            "to": updates[0]["context_length"] if updates else 0,
        },
    }


# ---- deterministic cases ---------------------------------------------------


def facts(
    name: str,
    *,
    override: object = None,
    is_local_server: bool = False,
    api_key_is_string: bool = True,
    api_key: str = "fixture-key",
    detected_num_ctx: int = 0,
    detection_raises: bool = False,
    config_context_length: int = 0,
    quiet_mode: bool = False,
    compressor_context_length: int = 0,
    base_url: str = "http://127.0.0.1:11434",
    provider: str = "ollama",
    model: str = "fixture-model",
    api_mode: str = "chat_completions",
) -> dict:
    """No real secrets: ``api_key`` is always a literal fixture placeholder."""
    return {
        "name": name,
        "facts": {
            "override": override,
            "is_local_server": is_local_server,
            "api_key_is_string": api_key_is_string,
            "api_key": api_key,
            "detected_num_ctx": detected_num_ctx,
            "detection_raises": detection_raises,
            "config_context_length": config_context_length,
            "quiet_mode": quiet_mode,
            "compressor_context_length": compressor_context_length,
            "base_url": base_url,
            "provider": provider,
            "model": model,
            "api_mode": api_mode,
        },
    }


CASES = [
    # 1. No override, hosted endpoint: no probe, no num_ctx, no logs.
    facts("default_hosted_no_probe"),
    # 2-8. Explicit override (:14-19) blocks the probe and wins over any detected value.
    facts("override_int_wins", override=8192, is_local_server=True, detected_num_ctx=4096),
    facts("override_numeric_string", override="16384", is_local_server=True),
    facts("override_float_truncates", override=8192.9, is_local_server=True),
    facts("override_bool_true", override=True),
    facts("override_bool_false", override=False, is_local_server=True, detected_num_ctx=4096),
    facts("override_zero_blocks_probe", override=0, is_local_server=True, detected_num_ctx=32768),
    facts("override_negative_accepted", override=-1, is_local_server=True),
    # 9-10. Invalid override (:18-19) logs debug; a probe can still supply the value, but the
    # info log's source label still says "model.ollama_num_ctx" because _override is not None (:47).
    facts("override_invalid_string", override="not-a-number"),
    facts(
        "override_invalid_then_probe_success",
        override="bogus",
        is_local_server=True,
        detected_num_ctx=8192,
    ),
    # 11-16. Local-server probe (:20-28) — key coercion, falsy/negative results, raised probe.
    facts("local_probe_accepted", is_local_server=True, detected_num_ctx=8192),
    facts(
        "local_probe_non_string_api_key",
        is_local_server=True,
        api_key_is_string=False,
        detected_num_ctx=8192,
    ),
    facts(
        "local_probe_empty_api_key",
        is_local_server=True,
        api_key="",
        detected_num_ctx=8192,
    ),
    facts("local_probe_zero_rejected", is_local_server=True, detected_num_ctx=0),
    facts("local_probe_negative_rejected", is_local_server=True, detected_num_ctx=-1),
    facts("local_probe_raises", is_local_server=True, detection_raises=True),
    # 17-20. VRAM cap (:31-41) applies only to a detected value larger than context_length.
    facts("detected_capped", is_local_server=True, detected_num_ctx=65536, config_context_length=8192),
    facts("detected_equal_cap_no_change", is_local_server=True, detected_num_ctx=8192, config_context_length=8192),
    facts("override_never_capped", override=16384, config_context_length=8192),
    facts(
        "hosted_never_probed_or_capped",
        detected_num_ctx=65536,
        config_context_length=8192,
    ),
    # 21. quiet_mode suppresses only the info log (:42).
    facts("quiet_mode_suppresses_info", override=4096, quiet_mode=True),
    # 22-24. Compressor clamp (:59-68) — strictly smaller positive num_ctx and window.
    facts("clamp_to_smaller_num_ctx", override=4096, compressor_context_length=8192),
    facts("clamp_skipped_equal_window", override=4096, compressor_context_length=4096),
    facts("clamp_skipped_no_num_ctx", compressor_context_length=8192),
    # 25. Every decision at once: probe → key coercion → cap → info log → clamp.
    facts(
        "combined_detection_cap_and_clamp",
        is_local_server=True,
        api_key_is_string=False,
        detected_num_ctx=65536,
        config_context_length=8192,
        compressor_context_length=16384,
    ),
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
