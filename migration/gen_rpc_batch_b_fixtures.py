"""Generate golden wire fixtures for the F6-RPC-B read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_b_fixtures.py

``migration/fixtures/contracts/rpc_batch_b.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_b_parity.py``
and the Rust byte-parity gate in ``rpc_batch_b_parity.rs``.

Every payload is a real Python output, never hand-written JSON:

* ``ping`` / ``gateway.capabilities`` — the build's real liveness/exclusive-submit
  constants (``PingResult`` / ``GatewayCapabilitiesResult``).
* ``i18n.languages`` / ``mcp.catalog`` — the static install-tree catalogs,
  evaluated against a fresh temporary Hermes home so the result is hermetic.
* the remaining methods — the canonical empty / fail-open / zero state their
  handlers emit when there is nothing live to report, modelled by the pinned
  Pydantic classes. No live session, account, or process state is invented.

``migration/test_rpc_batch_b_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
import tempfile
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_b.json"

# Read-only catalog methods implemented in Rust (F6-RPC-B).
IMPLEMENTED_METHODS = (
    "approval.pending",
    "gateway.capabilities",
    "i18n.languages",
    "mcp.catalog",
    "onboarding.state",
    "ping",
    "plugins.list",
    "process.list",
    "session.usage",
    "usage.bars",
)


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


def _fresh_home_catalogs() -> dict:
    """Static catalogs that a profile would otherwise overlay: pin a clean home."""
    from hermes_constants import reset_hermes_home_override, set_hermes_home_override
    from tui_gateway.contracts.i18n import I18nLanguagesResult
    from tui_gateway.contracts.tools_mcp_plugins import McpCatalogEntry, McpCatalogResult

    with tempfile.TemporaryDirectory(prefix="hermes-rpc-b-") as home:
        token = set_hermes_home_override(home)
        try:
            from agent import i18n
            from agent.i18n_languages import language_options

            import hermes_cli.mcp_catalog as mcp_catalog

            i18n.reset_language_cache()
            languages = I18nLanguagesResult(languages=language_options())

            servers = []
            for entry in mcp_catalog.list_catalog():
                requires = [str(key) for key in (getattr(entry, "env_keys", None) or [])]
                transport = getattr(entry, "transport", None)
                servers.append(
                    McpCatalogEntry(
                        name=entry.name,
                        description=getattr(entry, "description", "") or "",
                        connector_slug=getattr(entry, "connector_slug", None),
                        installed=bool(mcp_catalog.is_installed(entry.name)),
                        enabled=bool(mcp_catalog.is_enabled(entry.name)),
                        requires=requires,
                        transport=str(getattr(transport, "kind", "") or transport or "stdio"),
                    )
                )
            return {
                "i18n.languages": _wire(languages),
                "mcp.catalog": _wire(McpCatalogResult(servers=servers)),
            }
        finally:
            reset_hermes_home_override(token)
            i18n.reset_language_cache()


def build_fixtures() -> dict[str, str]:
    """Return {filename: exact file text} without touching the filesystem."""
    from hermes_cli.active_sessions import PER_SESSION_EXCLUSIVE_SUBMIT
    from tui_gateway.contracts.billing_delegation_pets import UsageModel
    from tui_gateway.contracts.liveness import GatewayCapabilitiesResult, PingResult
    from tui_gateway.contracts.profiles_vault_complete_foreign_subagents import (
        OnboardingRunStateResult,
    )
    from tui_gateway.contracts.prompt_voice import ApprovalPendingResult
    from tui_gateway.contracts.registry import METHODS
    from tui_gateway.contracts.sessions import SessionUsageResult
    from tui_gateway.contracts.tools_commands import ProcessListResult
    from tui_gateway.contracts.tools_mcp_plugins import PluginsListResult

    for name in IMPLEMENTED_METHODS:
        if name not in METHODS:
            raise RuntimeError(f"{name} is not in the pinned method catalog")

    payloads = {
        "ping": _wire(PingResult(pong=True)),
        "gateway.capabilities": _wire(
            GatewayCapabilitiesResult(
                per_session_exclusive_submit=bool(PER_SESSION_EXCLUSIVE_SUBMIT)
            )
        ),
        "approval.pending": _wire(ApprovalPendingResult(approvals=[])),
        "usage.bars": _wire(UsageModel(available=False)),
        "session.usage": _wire(SessionUsageResult()),
        "plugins.list": _wire(PluginsListResult(plugins=[])),
        "onboarding.state": _wire(OnboardingRunStateResult(run=False, eligible=False)),
        "process.list": _wire(ProcessListResult(processes=[])),
    }
    payloads.update(_fresh_home_catalogs())

    missing = set(IMPLEMENTED_METHODS) - set(payloads)
    if missing:
        raise RuntimeError(f"no golden payload for {sorted(missing)}")
    return {FIXTURE: _compact(payloads)}


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    for name, text in build_fixtures().items():
        (OUT / name).write_text(text, encoding="utf-8", newline="\n")
        print(f"wrote {name} ({len(text)} bytes)")


if __name__ == "__main__":
    main()
