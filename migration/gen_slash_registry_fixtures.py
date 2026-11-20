"""Record deterministic slash-registry contract cases from pinned Python.

Source: ``hermes_cli.commands`` (``resolve_command``, ``COMMAND_REGISTRY``,
``GATEWAY_KNOWN_COMMANDS`` and ``_is_gateway_available``). No credentials,
network or user state is touched; config gates are evaluated with explicit
overrides so no config file is read. Run with the pinned test python:
  <test python> migration/gen_slash_registry_fixtures.py

The committed Rust model in ``rust/hermes_backend/src/cli.rs`` reads the
mirrored catalog in ``cli_catalog.json``; this fixture pins the *Python-side*
contract the mirror has to describe (name/alias resolution, category and
gateway visibility). It records the contract only — no execution.
"""

from __future__ import annotations

import importlib.util
import json
import sys
import types
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

SOURCE = _REPO / "hermes_cli" / "commands.py"
OUT = _REPO / "migration" / "fixtures" / "slash_registry.json"

# Each entry is fed verbatim to resolve_command() (which lowercases and strips
# a leading slash). The set pins canonical names, aliases, slash/case handling,
# categories, cli/gateway-only flags, config gates and the unknown-name path.
CASES = [
    "agents",
    "tasks",
    "/COMPRESS",
    "compact",
    "new",
    "reset",
    "clear",
    "approve",
    "skills",
    "verbose",
    "quit",
    "definitely-not-a-command",
]

_MISSING = object()


def _load_commands():
    """Return the real commands module, tolerating a bare bootstrap python.

    The registry itself only needs three import-light dependencies. If the
    full environment is unavailable (``ruamel`` missing), load the same source
    file with a minimal ``utils`` stub; ``is_truthy_value`` is used solely by
    the config-reading path, which is avoided by passing explicit overrides.
    """
    try:
        from hermes_cli import commands

        return commands
    except ModuleNotFoundError:
        pass

    saved = sys.modules.get("utils", _MISSING)
    stub = types.ModuleType("utils")
    stub.is_truthy_value = lambda value, default=False: bool(value) if value is not None else default
    sys.modules["utils"] = stub
    spec_name = "slash_commands_contract"
    try:
        spec = importlib.util.spec_from_file_location(spec_name, SOURCE)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec_name] = module
        spec.loader.exec_module(module)
        return module
    finally:
        if saved is _MISSING:
            sys.modules.pop("utils", None)
        else:
            sys.modules["utils"] = saved
        sys.modules.pop(spec_name, None)


def main() -> None:
    commands = _load_commands()
    cases = []
    for query in CASES:
        cmd = commands.resolve_command(query)
        if cmd is None:
            cases.append({
                "input": query,
                "resolved": None,
                "gateway_known": query in commands.GATEWAY_KNOWN_COMMANDS,
                "gateway_visible_gate_closed": False,
                "gateway_visible_gate_open": False,
            })
            continue
        cases.append({
            "input": query,
            "resolved": {
                "name": cmd.name,
                "category": cmd.category,
                "aliases": list(cmd.aliases),
                "args_hint": cmd.args_hint,
                "cli_only": bool(cmd.cli_only),
                "gateway_only": bool(cmd.gateway_only),
                "gateway_config_gate": cmd.gateway_config_gate,
            },
            "gateway_known": cmd.name in commands.GATEWAY_KNOWN_COMMANDS,
            "gateway_visible_gate_closed": commands._is_gateway_available(cmd, set()),
            "gateway_visible_gate_open": commands._is_gateway_available(cmd, {cmd.name}),
        })

    payload = {
        "source": "hermes_cli.commands",
        "registry_size": len(commands.COMMAND_REGISTRY),
        "gateway_known_count": len(commands.GATEWAY_KNOWN_COMMANDS),
        "cases": cases,
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(cases)} cases")


if __name__ == "__main__":
    main()
