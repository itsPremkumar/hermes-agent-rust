"""Record deterministic F1 config-effective PURE-helper cases from pinned Python.

Source of truth (all calls are side-effect-free with the impure inputs injected):

* ``hermes_cli/config_effective.py::_effective`` — user layer ``${VAR}`` expansion,
  managed overlay, root model-key canonicalization (NO DEFAULT_CONFIG merge).
* ``hermes_cli/cli_config_load.py::_merge_file_config`` — CLI defaults overlay
  (string/dict model promotion, deep-merge of sections, legacy root ``max_turns``).
* ``hermes_cli/cli_config_load.py::_resolve_prefill_messages_file`` — env > top-level
  > legacy ``agent.*`` precedence.
* ``hermes_cli/cli_config_load.py::_parse_service_tier_config`` /
  ``_parse_reasoning_config`` — accepted/refused value verdicts (``None`` = unset).
* ``hermes_cli/config.py::_expand_env_vars`` / ``_deep_merge`` and
  ``hermes_cli/config_model_section.py::_normalize_root_model_keys`` — the real
  helpers ``_effective`` composes.

The managed layer is injected by patching ``load_managed_config``; environment reads
are injected by patching ``os.environ`` (only private ``TESTCFG_*`` names and
``HERMES_PREFILL_MESSAGES_FILE`` are used). No filesystem, clock, network, real
secrets or user state. Log warnings emitted for unknown values are not part of the
returned value and therefore not recorded.

``effective_verdict`` cases also record the ``fail_closed`` root-mapping verdict of
``load_user_config_effective``: a non-mapping YAML root raises
``TypeError("config.yaml root is not a mapping")`` there; the Rust verdict carries
that refusal as ``fail_closed_error`` instead of raising.
"""

from __future__ import annotations

import copy
import json
import os
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import hermes_cli.cli_config_load as ccl
import hermes_cli.config as hc
import hermes_cli.config_effective as ce
from hermes_cli import managed_scope

OUT = Path(__file__).resolve().parent / "fixtures" / "config_effective.json"

NO_ENV: dict[str, str] = {"HERMES_PREFILL_MESSAGES_FILE": ""}


@contextmanager
def injected_env(env: dict[str, str]):
    """Pin the only env names a case may read; never inherit an ambient prefill path."""
    clean = dict(NO_ENV)
    clean.update(env)
    with patch.dict(os.environ, clean, clear=False):
        yield


@contextmanager
def injected_managed(managed: dict):
    """Replace the managed-scope file read with the case's injected mapping."""
    with patch.object(managed_scope, "load_managed_config", lambda: managed):
        yield


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def effective_of(raw, managed=None, env=None):
    with injected_env(env or {}), injected_managed(managed or {}):
        return ce._effective(raw)


def main() -> None:
    cases: list[dict] = []

    # ── CLI defaults overlay: hermes_cli/cli_config_load.py::_merge_file_config ────────────
    d = copy.deepcopy({"model": {}, "agent": {"max_turns": 10}})
    ccl._merge_file_config(d, {"model": "openai/gpt-4o"})
    cases.append(case(
        "merge_file_config",
        defaults={"model": {}, "agent": {"max_turns": 10}},
        file_config={"model": "openai/gpt-4o"},
        expected=d,
    ))
    d = copy.deepcopy({"model": {"default": "old", "provider": "auto"}, "agent": {"max_turns": 5}})
    f = {"model": {"model": "new-id", "provider": "custom"}, "agent": {"verbose": True}}
    ccl._merge_file_config(d, f)
    cases.append(case(
        "merge_file_config",
        defaults={"model": {"default": "old", "provider": "auto"}, "agent": {"max_turns": 5}},
        file_config=f,
        expected=d,
    ))
    d = copy.deepcopy({"model": {}, "agent": {"max_turns": 10}, "display": {"compact": False, "skin": "default"}})
    f = {"display": {"compact": True}, "max_turns": 42, "custom_root": "kept"}
    ccl._merge_file_config(d, f)
    cases.append(case(
        "merge_file_config",
        defaults={"model": {}, "agent": {"max_turns": 10}, "display": {"compact": False, "skin": "default"}},
        file_config=f,
        expected=d,
    ))
    d = copy.deepcopy({"model": {}, "agent": {"max_turns": 10}, "display": {"compact": True}})
    ccl._merge_file_config(d, {"agent": None, "display": None})
    cases.append(case(
        "merge_file_config",
        defaults={"model": {}, "agent": {"max_turns": 10}, "display": {"compact": True}},
        file_config={"agent": None, "display": None},
        expected=d,
    ))
    d = copy.deepcopy({"model": {}, "agent": {"max_turns": 10}})
    ccl._merge_file_config(d, {"max_turns": 77, "agent": {"max_turns": 3}})
    cases.append(case(
        "merge_file_config",
        defaults={"model": {}, "agent": {"max_turns": 10}},
        file_config={"max_turns": 77, "agent": {"max_turns": 3}},
        expected=d,
    ))

    # ── precedence: hermes_cli/config.py::_deep_merge ──────────────────────────────────────
    base = {"model": {"default": "a", "provider": "auto"}, "display": {"x": 1}}
    cases.append(case(
        "deep_merge", base=base,
        override={"model": {"default": "b"}, "display": None, "extra": True},
        expected=hc._deep_merge(copy.deepcopy(base), {"model": {"default": "b"}, "display": None, "extra": True}),
    ))
    cases.append(case(
        "deep_merge", base={"a": {"b": {"c": 1}}, "s": "old"},
        override={"a": {"b": {"d": 2}}, "s": "new"},
        expected=hc._deep_merge({"a": {"b": {"c": 1}}, "s": "old"}, {"a": {"b": {"d": 2}}, "s": "new"}),
    ))

    # ── effective-value resolution: hermes_cli/config.py::_expand_env_vars ──────────────────
    env = {"TESTCFG_TOKEN": "s3cret-value", "TESTCFG_MODEL": "provider/model-x"}
    for value in (
        {"api_key": "${TESTCFG_TOKEN}", "label": "pre-${TESTCFG_MODEL}-post"},
        {"a": "${env:TESTCFG_TOKEN}", "b": "${bitwarden:TOKEN}", "c": "${env:}"},
        {"nested": [{"k": "${TESTCFG_MISSING}"}, "${TESTCFG_TOKEN}"]},
        {"plain": 7, "flag": True, "nothing": None, "mix": "x${TESTCFG_TOKEN}y${TESTCFG_TOKEN}"},
    ):
        with injected_env(env):
            cases.append(case("expand_env_vars", value=value, env=env, expected=hc._expand_env_vars(value)))

    # ── model-key canonicalization: config_model_section._normalize_root_model_keys ────────
    for cfg in (
        {"model": "openai/gpt-4o", "provider": "openai", "base_url": "https://x/v1"},
        {"model": {"name": "claude-x", "provider": 2}, "api_base": "https://alias/v1"},
        {"model": {"default": {"model": "inner", "provider": "custom", "junk": 1}}, "context_length": 8192},
    ):
        cases.append(case("normalize_root_model_keys", config=cfg, expected=hc._normalize_root_model_keys(copy.deepcopy(cfg))))

    # ── the effective pipeline: hermes_cli/config_effective.py::_effective ──────────────────
    cases.append(case(
        "effective",
        raw={"model": "user-model", "api_key": "${TESTCFG_TOKEN}"},
        managed={}, env=env,
        expected=effective_of({"model": "user-model", "api_key": "${TESTCFG_TOKEN}"}, {}, env),
    ))
    cases.append(case(
        "effective",
        raw={"model": {"default": "user", "provider": "openai"}, "agent": {"max_turns": 9}},
        managed={"model": {"default": "pinned"}, "agent": {"verbose": True}},
        env=env,
        expected=effective_of(
            {"model": {"default": "user", "provider": "openai"}, "agent": {"max_turns": 9}},
            {"model": {"default": "pinned"}, "agent": {"verbose": True}}, env),
    ))
    cases.append(case(
        "effective",
        raw={"model": {"default": "user"}},
        managed={"model": "pinned/plain", "api_key": "${TESTCFG_TOKEN}"},
        env=env,
        expected=effective_of({"model": {"default": "user"}}, {"model": "pinned/plain", "api_key": "${TESTCFG_TOKEN}"}, env),
    ))

    # ── value verdicts: cli_config_load._resolve_prefill_messages_file / parsers ────────────
    for cfg, penv in (
        ({"prefill_messages_file": "top.json", "agent": {"prefill_messages_file": "legacy.json"}}, "env.json"),
        ({"prefill_messages_file": "top.json", "agent": "not-a-dict"}, ""),
    ):
        with injected_env({"HERMES_PREFILL_MESSAGES_FILE": penv}):
            cases.append(case(
                "resolve_prefill_messages_file", config=cfg,
                prefill_env=penv,
                expected=ccl._resolve_prefill_messages_file(cfg),
            ))

    for raw in ("fast", "garbage-tier"):
        cases.append(case("parse_service_tier", raw=raw, expected=ccl._parse_service_tier_config(raw)))
    for effort in ("high", "hgih"):
        cases.append(case("parse_reasoning_effort", effort=effort, expected=ccl._parse_reasoning_config(effort)))

    # ── top-level EffectiveVerdict over injected facts ──────────────────────────────────────
    for raw, fail_closed in (({"model": "user"}, False), (["not", "a", "mapping"], True)):
        defaults = {"model": {}, "agent": {"max_turns": 10}}
        file_config = {"model": "file-model"}
        merged = copy.deepcopy(defaults)
        ccl._merge_file_config(merged, file_config)
        with injected_env({"HERMES_PREFILL_MESSAGES_FILE": "verdict.json"}), injected_managed({}):
            expected = {
                "effective": ce._effective(raw),
                "merged": merged,
                "prefill_file": ccl._resolve_prefill_messages_file(merged),
                "reasoning": ccl._parse_reasoning_config("high"),
                "service_tier": ccl._parse_service_tier_config("fast"),
                "root_is_mapping": raw is None or isinstance(raw, dict),
                "fail_closed_error": (
                    "config.yaml root is not a mapping"
                    if fail_closed and not (raw is None or isinstance(raw, dict)) else None
                ),
            }
        cases.append(case(
            "effective_verdict",
            raw=raw, managed={}, env={"HERMES_PREFILL_MESSAGES_FILE": "verdict.json"},
            defaults=defaults, file_config=file_config,
            prefill_env="verdict.json", reasoning_effort="high", service_tier="fast",
            fail_closed=fail_closed, expected=expected,
        ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
