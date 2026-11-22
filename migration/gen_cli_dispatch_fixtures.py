"""Record the F5 CLI dispatcher contract for the remaining catalogued commands.

The 18 commands pinned here are the top-level ``hermes <command>`` names whose
Rust dispatch arms were added after the first F5 batches. The table below is
the Python-side statement of intent; the generator re-checks that every name is
still catalogued in the pinned Python CLI (``hermes_cli.main._BUILTIN_SUBCOMMANDS``)
so a registry change fails the freshness guard until this fixture is regenerated.

Two kinds are recorded:

* ``fact_backed`` — one read-only invocation renders caller-supplied
  ``injected_facts`` lines (or, for ``prompt-size``, is a pure calculation over
  injected tool specs). Every other invocation is ``NotImplemented``.
* ``status_only`` — genuinely live-only commands (auth, browser, chat/REPL,
  GUI build/launch, setup, messaging pairing). No invocation is ever executed
  or rendered; every one is ``NotImplemented`` with no output.

No credentials, network, browser, chat, setup or user state is touched. Run
with the pinned test python:
  <test python> migration/gen_cli_dispatch_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "cli_dispatch.json"

# command -> read-only contract. This is the curated Python-side declaration
# mirrored by the Rust dispatcher and replayed by cli_dispatch_f5_parity.rs.
CONTRACT: dict[str, dict] = {
    # ---- fact-backed: one read-only form, everything else NotImplemented ----
    "codex-runtime": {
        "kind": "fact_backed",
        "served_args": ["migrate", "--dry-run"],
        "facts_key": "codex-runtime",
        "probe_args": ["migrate"],
        "note": "Read-only migration projection; never writes ~/.codex/config.toml.",
    },
    "computer-use": {
        "kind": "fact_backed",
        "served_args": ["status"],
        "facts_key": "computer-use",
        "probe_args": ["install"],
        "note": "Read-only cua-driver status; never installs or grants permissions.",
    },
    "memory-graph": {
        "kind": "fact_backed",
        "served_args": ["stats"],
        "facts_key": "memory-graph",
        "probe_args": ["export"],
        "note": "Read-only stats; never exports or mutates the memory graph.",
    },
    "prompt-size": {
        "kind": "fact_backed",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["--platform", "telegram"],
        "note": "Pure calculation over injected tool_specs; no facts key. Other flags are NotImplemented.",
    },
    "clipboard": {
        "kind": "fact_backed",
        "served_args": ["image"],
        "facts_key": "clipboard",
        "probe_args": ["image", "--out", "clip.png"],
        "note": "Read-only clipboard-image projection; never writes a --out PNG file.",
    },
    "console": {
        "kind": "fact_backed",
        "served_args": [],
        "facts_key": "console",
        "probe_args": ["--help"],
        "note": "Read-only curated-command summary; never opens the console REPL.",
    },
    "import": {
        "kind": "fact_backed",
        "served_args": [],
        "facts_key": "import",
        "probe_args": ["backup.zip"],
        "note": "Read-only backup descriptor; never extracts a zip into the home.",
    },
    "pause": {
        "kind": "fact_backed",
        "served_args": [],
        "facts_key": "pause",
        "probe_args": ["--reason", "maintenance"],
        "note": "Read-only ESTOP state summary; never writes the ESTOP sentinel.",
    },
    "resume": {
        "kind": "fact_backed",
        "served_args": [],
        "facts_key": "resume",
        "probe_args": ["--force"],
        "note": "Read-only ESTOP state summary; never removes the ESTOP sentinel.",
    },
    # ---- status-only: every invocation is NotImplemented with no output -----
    "browser": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["close-profile"],
        "note": "Live-only: closing the browser holding a real profile is destructive.",
    },
    "chat": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["hello"],
        "note": "Live-only: starts an interactive agent turn; the Rust backend has no REPL/LLM loop here.",
    },
    "desktop": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["--build-only"],
        "note": "Live-only: builds and launches the Electron desktop app.",
    },
    "gui": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["--source"],
        "note": "Live-only: deprecated alias of desktop; never builds or launches a GUI.",
    },
    "login": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["--provider", "openai"],
        "note": "Live-only/deprecated auth flow; never opens a browser or exchanges tokens.",
    },
    "logout": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": [],
        "note": "Live-only: removes credentials; the Rust dispatcher never changes auth state.",
    },
    "setup": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["model"],
        "note": "Live-only interactive wizard; never writes config or env files.",
    },
    "whatsapp": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": ["--passkey-browser"],
        "note": "Live-only: Baileys QR/passkey pairing; no network or credential side effects.",
    },
    "whatsapp-cloud": {
        "kind": "status_only",
        "served_args": [],
        "facts_key": None,
        "probe_args": [],
        "note": "Live-only: Meta Cloud API setup; never configures a webhook or credentials.",
    },
}


def main(write_fixture: bool = True) -> dict:
    from hermes_cli.main import _BUILTIN_SUBCOMMANDS

    missing = sorted(set(CONTRACT) - set(_BUILTIN_SUBCOMMANDS))
    if missing:
        raise RuntimeError(f"commands no longer catalogued in Python CLI: {missing}")

    cases = []
    for name in sorted(CONTRACT):
        spec = CONTRACT[name]
        cases.append({
            "command": name,
            "kind": spec["kind"],
            "served_args": list(spec["served_args"]),
            "facts_key": spec["facts_key"],
            "probe_args": list(spec["probe_args"]),
            "note": spec["note"],
        })

    payload = {
        "schema": "hermes-cli-dispatch-f5-v1",
        "recorded_by": "migration/gen_cli_dispatch_fixtures.py",
        "catalog_count": len(_BUILTIN_SUBCOMMANDS),
        "case_count": len(cases),
        "cases": cases,
    }
    if write_fixture:
        OUT.parent.mkdir(parents=True, exist_ok=True)
        OUT.write_text(
            json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
            newline="\n",
        )
        print(f"wrote {OUT}: {len(cases)} commands")
    return payload


if __name__ == "__main__":
    main()
