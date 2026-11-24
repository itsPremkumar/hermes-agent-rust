"""Record deterministic F1 config-runtime-keys PURE-helper cases from pinned Python.

Source of truth (all impure inputs injected; no filesystem, env, clock, network or
real secrets):

* ``hermes_cli/config_runtime_keys.py::_covered`` — exact/`path.`-prefix match.
* ``hermes_cli/config_runtime_keys.py::_in_default_config`` — dot-path walk of a
  ``DEFAULT_CONFIG`` mapping (the real global is injected with ``patch.object``).
* ``hermes_cli/config_runtime_keys.py::plugin_declared_config_keys`` — declared
  plugin ``config_keys`` minus paths ``DEFAULT_CONFIG`` already defines. The impure
  manifest discovery/gating (``_active_manifests``) is injected with fake manifests.
* ``hermes_cli/moa_config.py::is_preset_field_path`` — the MoA preset-field verdict.
* ``tools/tool_backend_helpers.py::selection_config_keys`` — core selection keys.
* ``hermes_cli/config_runtime_keys.py::is_runtime_read_key`` — the OR of the four
  owners; recorded together as a full ``RuntimeKeyVerdict``-shaped expectation.
"""

from __future__ import annotations

import json
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config as hc
import hermes_cli.config_runtime_keys as crk
import hermes_cli.moa_config as moa
import tools.tool_backend_helpers as tbh

OUT = Path(__file__).resolve().parent / "fixtures" / "config_runtime_keys.json"

# A synthetic DEFAULT_CONFIG. Only harmless config keys/values; never real secrets.
DEFAULT: dict = {
    "model": {"provider": "auto", "default": "gpt-4o-mini"},
    "agent": {"max_turns": 12},
    "browser": {"cloud_provider": "local"},
    "memory": {"provider": "none"},
}


class _Manifest:
    """Minimal stand-in for the manifests ``_active_manifests`` would yield."""

    def __init__(self, name: str, config_keys: list[str]) -> None:
        self.name = name
        self.config_keys = config_keys


@contextmanager
def injected(default_config: dict, declared: list[list[str]]):
    """Pin DEFAULT_CONFIG and the active manifests for the duration of a case."""
    manifests = [_Manifest(f"plugin-{i}", keys) for i, keys in enumerate(declared)]
    with (
        patch.object(hc, "DEFAULT_CONFIG", default_config),
        patch.object(crk, "_active_manifests", lambda: iter(manifests)),
    ):
        yield


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def verdict_of(parts: list[str], default_config: dict, declared: list[list[str]]) -> dict:
    """Record every sub-decision of the real ``is_runtime_read_key`` pipeline."""
    dotted = ".".join(parts)
    with injected(default_config, declared):
        plugin_keys = sorted(crk.plugin_declared_config_keys())
        return {
            "dotted": dotted,
            "is_preset_field": moa.is_preset_field_path(list(parts)),
            "in_selection_keys": dotted in tbh.selection_config_keys(),
            "in_core_runtime_keys": crk._covered(dotted, crk.CORE_RUNTIME_KEYS),
            "in_default_config": crk._in_default_config(dotted),
            "plugin_declared_config_keys": plugin_keys,
            "in_plugin_declared": crk._covered(dotted, plugin_keys),
            "is_runtime_read_key": crk.is_runtime_read_key(list(parts)),
        }


def main() -> None:
    cases: list[dict] = []

    # ── _covered: exact path or `path.` prefix ───────────────────────────────────────────
    for key, paths in (
        ("browser.cloud_provider", ["browser"]),
        ("browserX.cloud_provider", ["browser"]),
        ("dashboard.kanban.tabs", ["dashboard.kanban"]),
        ("stt.provider", ["stt.provider", "tts.provider"]),
    ):
        cases.append(case("covered", key=key, paths=paths, expected=crk._covered(key, paths)))

    # ── _in_default_config: dot-path walk over the injected DEFAULT_CONFIG ───────────────
    for path in ("model.provider", "memory.retaindb", "model.default.x"):
        with injected(DEFAULT, []):
            cases.append(case(
                "in_default_config", default_config=DEFAULT, path=path,
                expected=crk._in_default_config(path),
            ))

    # ── plugin_declared_config_keys: declared minus DEFAULT_CONFIG paths ────────────────
    for default_config, declared in (
        (DEFAULT, [["memory.retaindb"], ["model.provider"],
                   ["companion.tone", "companion.tone.nested"]]),
        ({}, [["a", "a.b", "a"]]),
    ):
        with injected(default_config, declared):
            cases.append(case(
                "plugin_declared_config_keys", default_config=default_config, declared=declared,
                expected=sorted(crk.plugin_declared_config_keys()),
            ))

    # ── moa_config.is_preset_field_path ──────────────────────────────────────────────────
    for parts in (
        ["moa", "presets", "review", "fanout"],
        ["moa", "presets", "review", "aggregator", "provider"],
        ["moa", "presets", "review", "aggregator", "junk"],
        ["moa", "presets", " review ", "enabled"],
        ["moa", "presets", "review", "unknown_field"],
        ["model", "provider"],
    ):
        cases.append(case(
            "is_preset_field_path", parts=parts,
            expected=moa.is_preset_field_path(list(parts)),
        ))

    # ── tool_backend_helpers.selection_config_keys (static table) ────────────────────────
    cases.append(case("selection_config_keys", expected=sorted(tbh.selection_config_keys())))

    # ── is_runtime_read_key: full verdict over injected facts ───────────────────────────
    runtime_cases = (
        (["moa", "presets", "review", "fanout"], DEFAULT, []),                 # preset
        (["browser", "cloud_provider"], DEFAULT, []),                          # selection
        (["stt", "provider"], DEFAULT, []),                                    # selection
        (["computer_use", "backend"], DEFAULT, []),                            # core runtime key
        (["dashboard", "kanban", "tabs"], DEFAULT, []),                        # core descendant
        (["memory", "retaindb"], DEFAULT, [["memory.retaindb"]]),              # plugin declared
        (["memory", "provider"], DEFAULT, [["memory.provider"]]),              # declared, but in DEFAULT
        (["totally", "unknown"], DEFAULT, [["memory.retaindb"]]),              # refused
    )
    for parts, default_config, declared in runtime_cases:
        cases.append(case(
            "is_runtime_read_key", parts=parts, default_config=default_config,
            declared=declared, expected=verdict_of(parts, default_config, declared),
        ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
