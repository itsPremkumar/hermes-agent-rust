"""Record the F5 slash-command dispatch contract from pinned Python.

The Rust backend has no REPL, so a slash command is never *executed* here. A
curated read-only subset renders exact caller-supplied lines from injected
facts under a ``slash:<name>`` key (bare ``/name`` form only); every other
entry in the mirrored 105-command registry stays status-only ``NotImplemented``
with no output and no side effects, even when facts are injected.

Source: ``hermes_cli.commands.COMMAND_REGISTRY``. The generator re-checks that
every curated name is still catalogued so a registry change fails the freshness
guard until this fixture is regenerated. No credentials, network, browser,
chat, prompt mutation or GUI state is touched. Run with the pinned test python:
  <test python> migration/gen_cli_slash_f5_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "cli_slash_f5.json"

# Canonical slash command -> why its bare form is a safe read-only projection.
# Mirrored by SLASH_FACT_COMMANDS in rust/hermes_backend/src/cli.rs and replayed
# by cli_slash_f5_parity.rs.
FACT_BACKED: dict[str, str] = {
    "bundles": "Read-only bundled-plugin listing; never installs a bundle.",
    "commands": "Read-only command catalog/help; never runs a command.",
    "config": "Read-only config projection; never writes config.yaml or .env.",
    "context": "Read-only context view; never mutates the conversation.",
    "debug": "Read-only diagnostics; never uploads anything.",
    "help": "Read-only help text; never executes a command.",
    "insights": "Read-only analytics projection; caller supplies every line.",
    "memory": "Read-only memory/pending view; never approves or rejects.",
    "model": "Read-only current-model view; never switches a model.",
    "platforms": "Read-only platform/gateway listing; never pairs a channel.",
    "plugins": "Read-only plugin listing; never updates or installs a plugin.",
    "profile": "Read-only profile listing; never creates or deletes a profile.",
    "sessions": "Read-only session listing; never starts or deletes a session.",
    "skills": "Read-only skill listing; never installs or reloads a skill.",
    "status": "Read-only status projection; never changes agent state.",
    "toolsets": "Read-only toolset listing; never enables or disables a toolset.",
    "tools": "Read-only tool listing; never enables or disables a tool.",
    "usage": "Read-only usage projection; caller supplies every number.",
    "version": "Read-only version projection; never runs an updater.",
    "whoami": "Read-only identity projection; never changes credentials.",
}

# Stateful/interactive commands probed explicitly: even with facts injected and
# even though they are catalogued, they must stay status-only.
STATUS_ONLY_PROBES: dict[str, list[str]] = {
    "steer": ["steer", "change direction"],
    "compress": ["compress", "here"],
    "login": ["login", "--provider", "openai"],
    "browser": ["browser", "connect"],
    "goal": ["goal", "ship it"],
    "quit": ["quit", "--delete"],
}

# Live-only names the contract calls out that the mirrored slash registry does
# not actually catalogue. They must stay typed UnknownCommand errors (never a
# fabricated status outcome) even when facts are injected.
UNCATALOGUED_PROBES: dict[str, list[str]] = {
    "chat": ["chat", "hello"],
    "gui": ["gui", "--source"],
    "setup": ["setup", "model"],
    "logout": ["logout"],
    "whatsapp": ["whatsapp", "--passkey-browser"],
    "desktop": ["desktop", "--build-only"],
    # Read-only *top-level* commands that are not slash commands at all; they
    # stay UnknownCommand here rather than being fabricated status outcomes.
    "logs": ["logs"],
    "doctor": ["doctor"],
    "completion": ["completion", "bash"],
}


def main() -> dict:
    from hermes_cli.commands import COMMAND_REGISTRY

    names = {cmd.name for cmd in COMMAND_REGISTRY}
    missing = sorted(set(FACT_BACKED) - names)
    if missing:
        raise RuntimeError(f"slash commands no longer catalogued in Python: {missing}")
    missing_probes = sorted(set(STATUS_ONLY_PROBES) - names)
    if missing_probes:
        raise RuntimeError(
            f"status-only probe commands no longer catalogued: {missing_probes}"
        )
    catalogued_extra = sorted(set(UNCATALOGUED_PROBES) & names)
    if catalogued_extra:
        raise RuntimeError(
            f"probes expected to be uncatalogued are now listed: {catalogued_extra}"
        )
    probe_names = set(STATUS_ONLY_PROBES) | set(UNCATALOGUED_PROBES)
    overlap = sorted(set(FACT_BACKED) & probe_names)
    if overlap:
        raise RuntimeError(f"probe commands must not be fact-backed: {overlap}")

    fact_cases = [
        {
            "name": name,
            "facts_key": f"slash:{name}",
            "served_args": [name],
            "probe_args": [name, "extra"],
            "note": FACT_BACKED[name],
        }
        for name in sorted(FACT_BACKED)
    ]
    status_only = sorted(names - set(FACT_BACKED))

    payload = {
        "schema": "hermes-cli-slash-f5-v1",
        "recorded_by": "migration/gen_cli_slash_f5_fixtures.py",
        "registry_count": len(COMMAND_REGISTRY),
        "fact_backed_count": len(fact_cases),
        "status_only_count": len(status_only),
        "fact_backed": fact_cases,
        "status_only": status_only,
        "status_only_probes": [
            {"name": name, "args": STATUS_ONLY_PROBES[name], "catalogued": True}
            for name in sorted(STATUS_ONLY_PROBES)
        ],
        "uncatalogued_probes": [
            {"name": name, "args": UNCATALOGUED_PROBES[name]}
            for name in sorted(UNCATALOGUED_PROBES)
        ],
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fact_cases)} fact-backed, {len(status_only)} status-only")
    return payload


if __name__ == "__main__":
    main()
