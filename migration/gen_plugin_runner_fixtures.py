"""Record the F8-Plugin runner / install-plan contract from pinned Python helpers.

This is a **read-only** generator: no module loading, no Python-plugin execution,
no host process, no filesystem/network writes and no user-state access. Every
input is a literal fact; the Python helpers below model the Rust host skeleton
in ``rust/hermes_backend/src/plugin_host.rs`` so the two agree byte-for-byte.

Writes ``migration/fixtures/plugin_runner.json``. Its Rust replay is
``rust/hermes_backend/tests/plugin_runner_parity.rs``; the freshness guard is
``migration/test_plugin_runner_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_plugin_runner_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "plugin_runner.json"

# The five canonical `kind:` strings Python accepts; used as the default
# runnable-kind set for an injected plugin that does not pin one.
CANONICAL_KINDS: tuple[str, ...] = (
    "standalone",
    "backend",
    "exclusive",
    "platform",
    "model-provider",
)

# The injected loaded-plugin registry. `capabilities` / `runnable_kinds` are
# supplied as facts; no plugin is loaded or imported by this generator.
REGISTRY: tuple[dict[str, Any], ...] = (
    {
        "manifest": {
            "name": "web-brave-free",
            "version": "1.0.0",
            "kind": "backend",
            "capabilities": ["web_search"],
        },
        "enabled": True,
        "capabilities": ["web_search", "hooks"],
        "runnable_kinds": ["backend", "standalone"],
    },
    {
        "manifest": {"name": "disabled-plugin", "version": "2.0.0", "kind": "backend"},
        "enabled": False,
        "capabilities": ["tools"],
        "runnable_kinds": ["backend"],
    },
    {
        "manifest": {"name": "exclusive-gadget", "version": "1.2.0", "kind": "exclusive"},
        "enabled": True,
        "capabilities": ["hooks"],
        # `exclusive` is absent -> UnsupportedKind on dispatch.
        "runnable_kinds": ["backend", "standalone"],
    },
    {
        "manifest": {"name": "capability-probe", "version": "3.0.0", "kind": "standalone"},
        "enabled": True,
        "capabilities": ["hooks", "tools"],
        # runnable_kinds omitted -> defaults to the five canonical kinds.
    },
)


def error(code: str, detail: str | None = None) -> dict[str, Any]:
    payload: dict[str, Any] = {"code": code}
    if detail is not None:
        payload["detail"] = detail
    return {"error": payload}


def ok(name: str) -> dict[str, Any]:
    return {"ok": name}


def _fact_bool(record: dict[str, Any], field: str) -> bool:
    value = record.get(field)
    return value if isinstance(value, bool) else False


def python_dispatch(registry: list[dict[str, Any]], name: str, request: dict[str, Any]) -> dict[str, Any]:
    """Model Rust `dispatch_to_plugin`: known -> enabled -> runnable -> caps."""
    query = name.strip()
    plugin = next(
        (p for p in registry if p["manifest"]["name"] == query),
        None,
    )
    if plugin is None:
        return error("unknown_plugin", query)
    if not _fact_bool(plugin, "enabled"):
        return error("disabled", query)
    kind = plugin["manifest"].get("kind") or "standalone"
    runnable = plugin.get("runnable_kinds")
    if runnable is None:
        runnable = list(CANONICAL_KINDS)
    if kind not in runnable:
        return error("unsupported_kind", kind)
    required = request.get("capabilities")
    if required is not None:
        if not isinstance(required, list):
            return error("invalid_request", "capabilities")
        present = plugin.get("capabilities") or []
        for capability in required:
            if capability not in present:
                return error("missing_capability", capability)
    return ok(plugin["manifest"]["name"])


def python_sink(runner_name: str, kind: str, request: dict[str, Any]) -> dict[str, Any]:
    """Deterministic replay envelope; bytes must equal Rust `SinkPluginRunner`."""
    return {"runner": runner_name, "kind": kind, "request": request}


def python_resolve_install_state(installed: list[dict[str, Any]], name: str) -> dict[str, Any]:
    """Mirror Rust `resolve_install_state`: last record wins, disable wins."""
    query = name.strip()
    state: dict[str, Any] = {
        "installed": False,
        "enabled": False,
        "disabled": False,
        "version": "",
    }
    for record in installed:
        raw_name = record.get("name")
        if not isinstance(raw_name, str) or raw_name != query:
            continue
        state["installed"] = True
        version = record.get("version")
        state["version"] = version if isinstance(version, str) else ""
        state["disabled"] = _fact_bool(record, "disabled")
        state["enabled"] = _fact_bool(record, "enabled") and not state["disabled"]
    return state


def python_plan_install(
    installed: list[dict[str, Any]], requested: list[dict[str, Any]]
) -> list[dict[str, Any]]:
    """Model Rust `plan_install`: removals first (name order), then requested.

    No filesystem/network/catalog writes. A version decision is encoded by
    `version_from` / `version_to`; `None` means "no version recorded".
    """
    wants: list[dict[str, Any]] = []
    for record in requested:
        raw_name = record.get("name")
        name = raw_name.strip() if isinstance(raw_name, str) else ""
        if not name:
            continue
        version = record.get("version")
        wants.append(
            {
                "name": name,
                "version": version if isinstance(version, str) else "",
                "enabled": _fact_bool(record, "enabled"),
                "disabled": _fact_bool(record, "disabled"),
            }
        )
    wants.sort(key=lambda want: want["name"])
    desired_names = {want["name"] for want in wants}

    installed_names = sorted(
        {
            raw_name.strip()
            for record in installed
            if isinstance((raw_name := record.get("name")), str) and raw_name.strip()
        }
    )

    steps: list[dict[str, Any]] = []
    for name in installed_names:
        if name in desired_names:
            continue
        state = python_resolve_install_state(installed, name)
        steps.append(
            {
                "name": name,
                "operation": "remove",
                "version_from": state["version"] or None,
                "version_to": None,
                "enable": "no_change",
            }
        )

    for want in wants:
        state = python_resolve_install_state(installed, want["name"])
        want_enabled = want["enabled"] and not want["disabled"]
        if not state["installed"]:
            steps.append(
                {
                    "name": want["name"],
                    "operation": "add",
                    "version_from": None,
                    "version_to": want["version"] or None,
                    "enable": "enable" if want_enabled else "no_change",
                }
            )
        else:
            if want_enabled and not state["enabled"]:
                enable = "enable"
            elif not want_enabled and state["enabled"]:
                enable = "disable"
            else:
                enable = "no_change"
            steps.append(
                {
                    "name": want["name"],
                    "operation": "keep",
                    "version_from": state["version"] or None,
                    "version_to": want["version"] or None,
                    "enable": enable,
                }
            )
    return steps


def build_cases() -> list[dict[str, Any]]:
    """Twelve deterministic cases spanning dispatch, runners and install plans."""
    registry = [dict(row) for row in REGISTRY]
    return [
        {
            "id": "dispatch_hit_enabled",
            "kind": "dispatch",
            "registry": registry,
            "name": "web-brave-free",
            "request": {"op": "ping"},
            "expected": ok("web-brave-free"),
        },
        {
            "id": "dispatch_unknown",
            "kind": "dispatch",
            "registry": registry,
            "name": "not-installed",
            "request": {},
            "expected": error("unknown_plugin", "not-installed"),
        },
        {
            "id": "dispatch_disabled",
            "kind": "dispatch",
            "registry": registry,
            "name": "disabled-plugin",
            "request": {},
            "expected": error("disabled", "disabled-plugin"),
        },
        {
            "id": "dispatch_unsupported_kind",
            "kind": "dispatch",
            "registry": registry,
            "name": "exclusive-gadget",
            "request": {},
            "expected": error("unsupported_kind", "exclusive"),
        },
        {
            "id": "dispatch_capability_ok",
            "kind": "dispatch",
            "registry": registry,
            "name": "capability-probe",
            "request": {"capabilities": ["hooks", "tools"], "op": "ping"},
            "expected": ok("capability-probe"),
        },
        {
            "id": "dispatch_missing_capability",
            "kind": "dispatch",
            "registry": registry,
            "name": "capability-probe",
            "request": {"capabilities": ["hooks", "vault"], "op": "ping"},
            "expected": error("missing_capability", "vault"),
        },
        {
            "id": "sink_echo_simple",
            "kind": "sink",
            "runner": {"name": "sink", "kind": "backend"},
            "request": {"op": "echo", "value": 42},
            "expected": python_sink("sink", "backend", {"op": "echo", "value": 42}),
        },
        {
            "id": "sink_echo_nested",
            "kind": "sink",
            "runner": {"name": "sink", "kind": "standalone"},
            "request": {
                "op": "batch",
                "items": [1, "two", {"nested": True}],
                "flag": False,
                "nothing": None,
            },
            "expected": python_sink(
                "sink",
                "standalone",
                {
                    "op": "batch",
                    "items": [1, "two", {"nested": True}],
                    "flag": False,
                    "nothing": None,
                },
            ),
        },
        {
            "id": "no_runner_fail_closed",
            "kind": "no_runner",
            "request": {"op": "anything"},
            "expected": error("no_runner"),
        },
        {
            "id": "plan_add",
            "kind": "plan",
            "installed": [],
            "requested": [
                {"name": "web-brave-free", "version": "1.0.0", "enabled": True},
                {"name": "gemini-provider", "version": "2.0.0", "enabled": False},
            ],
            "expected_plan": python_plan_install(
                [],
                [
                    {"name": "web-brave-free", "version": "1.0.0", "enabled": True},
                    {"name": "gemini-provider", "version": "2.0.0", "enabled": False},
                ],
            ),
        },
        {
            "id": "plan_remove",
            "kind": "plan",
            "installed": [
                {"name": "old-plugin", "version": "0.9.0", "enabled": True},
                {"name": "keep-plugin", "version": "1.0.0", "enabled": True},
            ],
            "requested": [{"name": "keep-plugin", "version": "1.0.0", "enabled": True}],
            "expected_plan": python_plan_install(
                [
                    {"name": "old-plugin", "version": "0.9.0", "enabled": True},
                    {"name": "keep-plugin", "version": "1.0.0", "enabled": True},
                ],
                [{"name": "keep-plugin", "version": "1.0.0", "enabled": True}],
            ),
        },
        {
            "id": "plan_version_and_toggle",
            "kind": "plan",
            "installed": [
                {"name": "alpha", "version": "1.0.0", "enabled": True},
                {"name": "beta", "version": "2.0.0", "enabled": False},
                {"name": "gamma", "version": "3.0.0", "enabled": True, "disabled": True},
                {"name": "obsolete", "version": "0.5.0", "enabled": False},
                {"name": "epsilon", "version": "1.0.0", "enabled": True},
            ],
            "requested": [
                {"name": "alpha", "version": "1.1.0", "enabled": True},
                {"name": "beta", "version": "2.0.0", "enabled": True},
                {"name": "gamma", "version": "3.0.0", "enabled": True},
                {"name": "delta", "version": "4.0.0", "enabled": False},
                {"name": "epsilon", "version": "1.0.0", "enabled": False},
            ],
            "expected_plan": python_plan_install(
                [
                    {"name": "alpha", "version": "1.0.0", "enabled": True},
                    {"name": "beta", "version": "2.0.0", "enabled": False},
                    {"name": "gamma", "version": "3.0.0", "enabled": True, "disabled": True},
                    {"name": "obsolete", "version": "0.5.0", "enabled": False},
                    {"name": "epsilon", "version": "1.0.0", "enabled": True},
                ],
                [
                    {"name": "alpha", "version": "1.1.0", "enabled": True},
                    {"name": "beta", "version": "2.0.0", "enabled": True},
                    {"name": "gamma", "version": "3.0.0", "enabled": True},
                    {"name": "delta", "version": "4.0.0", "enabled": False},
                    {"name": "epsilon", "version": "1.0.0", "enabled": False},
                ],
            ),
        },
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": "hermes-plugin-runner-v1",
        "partial": "no module loading, no Python execution, no filesystem/network writes",
        "canonical_kinds": list(CANONICAL_KINDS),
        "cases": build_cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
