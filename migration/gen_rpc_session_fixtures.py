"""Generate golden wire fixtures for the Rust session/agent RPC handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_session_fixtures.py

The payloads are ``model_dump_json(by_alias=True)`` of the Pydantic result
models in ``tui_gateway.contracts`` — Python is the wire source of truth.
``by_alias`` is required because ``SessionListRow`` puts ``_lineage_root_id``
on the wire, exactly as ``methods_session._session_row_summary`` emits it.
The Rust dispatcher's row structs must reproduce these bytes unchanged.

``migration/test_rpc_session_fixtures.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed files (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"

# Read-only session/agent methods implemented in Rust (F6-RPC-A).
IMPLEMENTED_METHODS = (
    "agents.list",
    "session.active_list",
    "session.list",
    "session.most_recent",
    "session.status",
)

# Python `tui_gateway.session_registry._sess_nowait` / `server._err` wire.
SESSION_NOT_FOUND_ERROR = {
    "jsonrpc": "2.0",
    "id": 7,
    "error": {"code": 4001, "message": "session not found"},
}


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> str:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return _compact(json.loads(model.model_dump_json(by_alias=True)))


def build_fixtures() -> dict[str, str]:
    """Return {filename: exact file text} without touching the filesystem."""
    from tui_gateway.contracts.registry import METHODS
    from tui_gateway.contracts.sessions import (
        SessionActiveItem,
        SessionActiveListResult,
        SessionListResult,
        SessionListRow,
        SessionMostRecentResult,
        SessionStatusResult,
    )
    from tui_gateway.contracts.tools_commands import AgentProcessRow, AgentsListResult

    for name in IMPLEMENTED_METHODS:
        if name not in METHODS:
            raise RuntimeError(f"{name} is not in the pinned method catalog")

    rows = [
        SessionListRow.model_validate({
            "id": "20261118_101530_ab12cd",
            "title": "Migration planning",
            "preview": "Draft the RPC parity tests",
            "started_at": 1763458530.0,
            "message_count": 12,
            "source": "tui",
        }),
        SessionListRow.model_validate({
            "id": "20261117_091200_ef34gh",
            "resolved_id": "20261117_091200_ef34gh",
            "title": "Rust rewrite",
            "preview": "Port the dispatcher",
            "started_at": 1763371200.0,
            "message_count": 7,
            "live_message_count": 9,
            "source": "tui",
            "_lineage_root_id": "20261116_root_0001",
        }),
    ]
    active = [
        SessionActiveItem.model_validate({
            "current": True,
            "id": "20261118_101530_ab12cd",
            "last_active": 1763458600.0,
            "message_count": 12,
            "model": "zai/glm-5.3",
            "preview": "Draft the RPC parity tests",
            "session_key": "default",
            "started_at": 1763458530.0,
            "status": "working",
            "title": "Migration planning",
        })
    ]
    processes = [
        AgentProcessRow.model_validate({
            "session_id": "20261118_101530_ab12cd",
            "command": "hermes --tui",
            "status": "running",
            "uptime": 3600,
        }),
        AgentProcessRow.model_validate({
            "session_id": "20261117_091200_ef34gh",
            "command": "cargo test -p hermes_contracts",
            "status": "exited",
            "uptime": 120,
        }),
    ]

    return {
        "rpc_session_list_result.json": _wire(SessionListResult(sessions=rows)),
        "rpc_session_list_empty.json": _wire(SessionListResult(sessions=[])),
        "rpc_session_active_list_result.json": _wire(
            SessionActiveListResult(sessions=active)
        ),
        "rpc_session_active_list_empty.json": _wire(
            SessionActiveListResult(sessions=[])
        ),
        "rpc_session_most_recent_result.json": _wire(
            SessionMostRecentResult(
                session_id="20261118_101530_ab12cd",
                title="Migration planning",
                started_at=1763458530.0,
                source="tui",
            )
        ),
        "rpc_session_most_recent_empty.json": _wire(
            SessionMostRecentResult(session_id=None)
        ),
        "rpc_session_status_result.json": _wire(
            SessionStatusResult(
                output="Hermes TUI Status\nSession: 20261118_101530_ab12cd"
            )
        ),
        "rpc_session_not_found_error.json": _compact(SESSION_NOT_FOUND_ERROR),
        "rpc_agents_list_result.json": _wire(AgentsListResult(processes=processes)),
        "rpc_agents_list_empty.json": _wire(AgentsListResult(processes=[])),
    }


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    for name, text in build_fixtures().items():
        (OUT / name).write_text(text, encoding="utf-8", newline="\n")
        print(f"wrote {name} ({len(text)} bytes)")


if __name__ == "__main__":
    main()
