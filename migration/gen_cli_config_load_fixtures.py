"""Record deterministic CLI-config-load PURE/decision-core cases from pinned Python.

Source of truth: ``hermes_cli/cli_config_load.py`` (the real defs, found by grep):

* ``_cli_config_defaults`` — the built-in CLI defaults dict. The two impure inputs
  (``cfg_get(DEFAULT_CONFIG, ...)`` and ``DEFAULT_SANDBOX_IMAGE``) are injected by
  patching their source modules; the helper body itself is called unchanged.
* ``_load_prefill_messages`` — a file-reading helper, replayed as a **decision core**:
  path / existence / parsed JSON are injected; no real file is opened.
* ``_mirror_config_to_env`` — an ``os.environ``-writing helper, replayed as a decision
  core: injected env state, cwd and ``sys.modules`` gate; the writes are recorded as an
  ordered ``(key, value)`` list and the in-place mutation of ``defaults`` is captured.
* ``load_cli_config`` — the composed pipeline (defaults → file merge → ``${VAR}``
  expansion → managed overlay → env mirroring). Every impure input (config existence,
  parsed file doc, env, managed doc, cwd, gateway marker) is injected; the real sibling
  helpers from ``hermes_cli.config`` / ``hermes_cli.managed_scope`` are still called.

NOT re-recorded here: ``_merge_file_config``, ``_resolve_prefill_messages_file``,
``_parse_reasoning_config`` and ``_parse_service_tier_config`` already have pinned
fixtures in ``config_effective.json`` and a Rust port in ``hermes_config::config_effective``.
``_init_logging_and_display_from_config`` is pure side effects (logging / skin / display)
and has no decision value to replay — honestly out of scope.

Every case carries the same ``facts`` bundle (``FACT_KEYS``) and the same ``expected``
shape (``VERDICT_KEYS``); the freshness test asserts both allowlists. Log warnings,
relative-path ``base_dir`` joins and real process state are never recorded.
"""

from __future__ import annotations

import copy
import json
import os
import sys
import types
from pathlib import Path
from unittest.mock import patch

import hermes_cli.cli_config_load as ccl
import hermes_cli.config as hc
import hermes_cli.config_defaults as hcd
from hermes_cli import managed_scope

OUT = Path(__file__).resolve().parent / "fixtures" / "cli_config_load.json"

FACT_KEYS = (
    "agent_max_turns",
    "delegation_max_iterations",
    "sandbox_image",
    "ignore_user_config",
    "config_exists",
    "file_config",
    "env",
    "managed",
    "cwd",
    "is_gateway",
    "env_present",
    "prefill_path",
    "prefill_exists",
    "prefill_parsed",
    "prefill_parse_error",
)

VERDICT_KEYS = (
    "defaults",
    "prefill",
    "loaded",
    "config",
    "mirror_writes",
    "file_has_terminal_config",
)

DEFAULT_SANDBOX_IMAGE = "nousresearch/hermes-sandbox:desktop"


class _RecordingEnv(dict):
    """``os.environ`` stand-in that records ``__setitem__`` in call order."""

    def __init__(self, initial: dict[str, str]) -> None:
        super().__init__(initial)
        self.writes: list[dict[str, str]] = []

    def __setitem__(self, key: str, value: str) -> None:
        self.writes.append({"key": key, "value": value})
        super().__setitem__(key, value)


class _FakePath:
    """The subset of ``pathlib.Path`` ``_load_prefill_messages`` touches."""

    def __init__(self, text: str, exists: bool) -> None:
        self._text = text
        self._exists = exists

    def expanduser(self) -> "_FakePath":
        return self

    def is_absolute(self) -> bool:
        return True

    def exists(self) -> bool:
        return self._exists

    def __str__(self) -> str:
        return self._text


def facts(
    name: str,
    *,
    agent_max_turns=None,
    delegation_max_iterations=250,
    sandbox_image: str = DEFAULT_SANDBOX_IMAGE,
    ignore_user_config: bool = True,
    config_exists: bool = False,
    file_config=None,
    env: dict[str, str] | None = None,
    managed: dict | None = None,
    cwd: str = "C:/work",
    is_gateway: bool = False,
    env_present: list[str] | None = None,
    prefill_path: str = "",
    prefill_exists: bool = False,
    prefill_parsed=None,
    prefill_parse_error: bool = False,
) -> dict:
    """One case with the complete, uniform fact bundle."""
    return {
        "name": name,
        "facts": {
            "agent_max_turns": agent_max_turns,
            "delegation_max_iterations": delegation_max_iterations,
            "sandbox_image": sandbox_image,
            "ignore_user_config": ignore_user_config,
            "config_exists": config_exists,
            "file_config": {} if file_config is None else file_config,
            "env": {} if env is None else env,
            "managed": {} if managed is None else managed,
            "cwd": cwd,
            "is_gateway": is_gateway,
            "env_present": [] if env_present is None else env_present,
            "prefill_path": prefill_path,
            "prefill_exists": prefill_exists,
            "prefill_parsed": [] if prefill_parsed is None else prefill_parsed,
            "prefill_parse_error": prefill_parse_error,
        },
    }


def real_defaults(f: dict) -> dict:
    """Call the real ``_cli_config_defaults`` with its two impure inputs injected."""
    with (
        patch.object(hc, "cfg_get", side_effect=lambda cfg, section, key: {
            ("agent", "max_turns"): f["agent_max_turns"],
            ("delegation", "max_iterations"): f["delegation_max_iterations"],
        }[(section, key)]),
        patch.object(hcd, "DEFAULT_SANDBOX_IMAGE", f["sandbox_image"]),
    ):
        return ccl._cli_config_defaults()


def real_prefill(f: dict) -> dict:
    """Replay ``_load_prefill_messages`` through injected path/JSON facts."""
    with (
        patch.object(ccl, "Path", lambda text: _FakePath(text, f["prefill_exists"])),
        patch.object(ccl.json, "load", side_effect=_prefill_loader(f)),
        patch("builtins.open", lambda *a, **k: _NullContext()),
        patch.dict(sys.modules, {"cli": types.SimpleNamespace(_hermes_home=Path("C:/fake-home"))}),
    ):
        messages = ccl._load_prefill_messages(f["prefill_path"])
    reasons = ("empty_path", "missing", "ok", "not_array", "parse_error")
    if not f["prefill_path"]:
        reason = "empty_path"
    elif not f["prefill_exists"]:
        reason = "missing"
    elif f["prefill_parse_error"]:
        reason = "parse_error"
    elif not isinstance(f["prefill_parsed"], list):
        reason = "not_array"
    else:
        reason = "ok"
    assert reason in reasons
    return {"messages": messages, "reason": reason}


class _NullContext:
    def __enter__(self) -> "_NullContext":
        return self

    def __exit__(self, *exc) -> bool:
        return False


def _prefill_loader(f: dict):
    def loader(_handle):
        if f["prefill_parse_error"]:
            raise ValueError("injected parse failure")
        return f["prefill_parsed"]

    return loader


def real_load(f: dict, defaults: dict) -> tuple[dict, dict, bool, list]:
    """Replay the composed ``load_cli_config`` stages with injected facts."""
    merged = copy.deepcopy(defaults)
    file_has_terminal = False
    if not f["ignore_user_config"] and f["config_exists"]:
        try:
            from hermes_cli.config import _normalize_root_model_keys

            file_config = _normalize_root_model_keys(copy.deepcopy(f["file_config"]))
            file_has_terminal = "terminal" in file_config
            ccl._merge_file_config(merged, file_config)
        except Exception:
            # load_cli_config catches the same exception and keeps the defaults.
            merged = copy.deepcopy(defaults)
            file_has_terminal = False

    initial = {name: "injected-present" for name in f["env_present"]}
    initial.update(f["env"])
    with patch.object(os, "environ", dict(initial)):
        expanded = hc._expand_env_vars(merged)
    with patch.object(managed_scope, "load_managed_config", lambda: copy.deepcopy(f["managed"])):
        loaded = managed_scope.apply_managed_overlay(expanded)

    mirrored = copy.deepcopy(loaded)
    rec = _RecordingEnv(dict(initial))
    fake_cli = types.SimpleNamespace(
        _AUXILIARY_TASK_ENV=ccl._AUXILIARY_TASK_ENV,
        _CWD_PLACEHOLDERS=ccl._CWD_PLACEHOLDERS,
        _TERMINAL_ENV_MAPPINGS=ccl._TERMINAL_ENV_MAPPINGS,
        _hermes_home=Path("C:/fake-home"),
    )
    modules = dict(sys.modules)
    if f["is_gateway"]:
        modules["gateway.run"] = types.ModuleType("gateway.run")
    else:
        modules.pop("gateway.run", None)
    with (
        patch.object(ccl.os, "environ", rec),
        patch.object(ccl.os, "getcwd", lambda: f["cwd"]),
        patch.object(ccl.sys, "modules", modules),
        patch.dict(sys.modules, {"cli": fake_cli}),
    ):
        ccl._mirror_config_to_env(mirrored, file_has_terminal)
    return loaded, mirrored, file_has_terminal, rec.writes


def record(case: dict) -> dict:
    f = case["facts"]
    assert tuple(f) == FACT_KEYS, case["name"]
    defaults = real_defaults(f)
    prefill = real_prefill(f)
    loaded, config, file_has_terminal, writes = real_load(f, defaults)
    expected = {
        "defaults": defaults,
        "prefill": prefill,
        "loaded": loaded,
        "config": config,
        "mirror_writes": writes,
        "file_has_terminal_config": file_has_terminal,
    }
    assert tuple(expected) == VERDICT_KEYS, case["name"]
    return {"name": case["name"], "facts": f, "expected": expected}


def main() -> None:
    cases = [
        # Defaults + prefill decision core.
        facts("defaults_baseline"),
        facts("prefill_valid", prefill_path="prefill.json", prefill_exists=True,
              prefill_parsed=[{"role": "user", "content": "hi"}, {"role": "assistant", "content": "yo"}]),
        facts("prefill_empty_path"),
        facts("prefill_missing_file", prefill_path="gone.json"),
        facts("prefill_not_array", prefill_path="bad.json", prefill_exists=True,
              prefill_parsed={"role": "user"}),
        facts("prefill_parse_error", prefill_path="broken.json", prefill_exists=True,
              prefill_parse_error=True),
        facts("prefill_empty_array", prefill_path="empty.json", prefill_exists=True,
              prefill_parsed=[]),
        # merge_file_config (string/dict model, deep sections, legacy root max_turns).
        facts("merge_string_model", ignore_user_config=False, config_exists=True,
              file_config={"model": "openai/gpt-4o"}),
        facts("merge_dict_model", ignore_user_config=False, config_exists=True,
              file_config={"model": {"model": "new-id", "provider": "custom"}, "agent": {"verbose": True}}),
        facts("merge_sections", ignore_user_config=False, config_exists=True,
              file_config={"display": {"compact": True}, "max_turns": 42, "custom_root": "kept"}),
        facts("merge_none_section", ignore_user_config=False, config_exists=True,
              file_config={"agent": None, "display": None}),
        facts("merge_legacy_max_turns", ignore_user_config=False, config_exists=True,
              file_config={"max_turns": 77, "agent": {"max_turns": 3}}),
        facts("non_mapping_file_refused", ignore_user_config=False, config_exists=True,
              file_config=["not", "a", "mapping"]),
        # ${VAR} expansion + managed overlay.
        facts("env_expansion", ignore_user_config=False, config_exists=True,
              file_config={"model": {"default": "${TESTCFG_MODEL}"},
                           "display": {"skin": "pre-${TESTCFG_SKIN}-post"}},
              env={"TESTCFG_MODEL": "provider/model-x", "TESTCFG_SKIN": "ares"}),
        facts("managed_overlay", ignore_user_config=False, config_exists=True,
              file_config={"model": "user-model", "display": {"skin": "default"}},
              managed={"model": "pinned/model", "display": {"compact": True}}),
        facts("ignore_user_config", config_exists=True,
              file_config={"model": "should-be-ignored", "display": {"compact": True}}),
        # mirror_config_to_env decision core.
        facts("terminal_backend_override", ignore_user_config=False, config_exists=True,
              file_config={"terminal": {"backend": "docker", "cwd": "auto",
                                        "docker_forward_env": ["A", "B"], "timeout": 45}}),
        facts("terminal_local_cwd", ignore_user_config=False, config_exists=True,
              file_config={"terminal": {"cwd": "D:/explicit"}}, cwd="C:/from-getcwd"),
        facts("gateway_no_terminal_cwd", is_gateway=True, ignore_user_config=False,
              config_exists=True, file_config={"terminal": {"cwd": "auto"}}),
        facts("env_wins_without_file", env_present=["TERMINAL_LIFETIME_SECONDS", "TERMINAL_ENV"],
              file_config={"terminal": {"lifetime_seconds": 900, "env_type": "local"}}),
        facts("auxiliary_bridge", ignore_user_config=False, config_exists=True,
              file_config={"auxiliary": {"vision": {"provider": "custom", "model": "v1",
                                                    "api_key": "fake-key"},
                                         "approval": {"provider": "auto", "model": "appr"}}}),
        facts("security_sessions_browser", ignore_user_config=False, config_exists=True,
              file_config={"security": {"redact_secrets": True},
                           "sessions": {"search_slow_ms": 250},
                           "browser": {"inactivity_timeout": 99}}),
    ]
    assert 15 <= len(cases) <= 25, len(cases)
    assert len({c["name"] for c in cases}) == len(cases)
    recorded = [record(case) for case in cases]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": recorded}, indent=2, ensure_ascii=False) + "\n",
                   encoding="utf-8")
    print(f"wrote {OUT} ({len(recorded)} cases)")


if __name__ == "__main__":
    main()
