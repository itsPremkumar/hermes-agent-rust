"""Record deterministic ACP JSON-RPC request/response frames for the F6 runtime.

Uses only the pinned Python result models (``acp.schema`` + the ``acp_adapter``
skeleton builders reused from :mod:`gen_acp_contract_fixtures`) and the pinned
connection's ``RequestError.method_not_found`` error object. No server, no
transport, no live client, no credentials and no user state: the agent version,
session id, provider/model identity, modes and slash commands are the same
sentinels recorded in ``acp_contract.json``. Frames are serialized the way the
pinned ``acp.task.sender`` writes them (compact separators + trailing newline).

Writes ``migration/fixtures/acp_runtime.json``. The Rust replay lives in
``rust/hermes_backend/tests/acp_runtime_parity.rs``; the freshness guard is
``migration/test_acp_runtime_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_acp_runtime_fixtures.py
"""

from __future__ import annotations

import importlib
import json
import os
import sys
import tempfile
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "acp_runtime.json"
CONTRACT_FIXTURE = _REPO / "migration" / "fixtures" / "acp_contract.json"

JSONRPC = "2.0"
FRAME_SEPARATORS = (",", ":")
FRAME_TERMINATOR = "\n"
CWD = "<cwd>"

# Methods with a deterministic, state-free result built from injected facts.
SUPPORTED_METHODS = [
    "initialize",
    "authenticate",
    "session/new",
    "session/load",
    "session/list",
    "session/set_mode",
    "session/set_model",
    "session/set_config_option",
    "session/prompt",
]

# Everything else becomes the pinned JSON-RPC -32601 error frame. The reason
# is recorded so the Rust mirrored table can be cross-checked.
UNSUPPORTED_METHODS = [
    ("ping", "liveness probe outside the 22-method ACP mirror"),
    ("session/close", "agent-side method whose handler is the inherited protocol stub"),
    ("terminal/create", "client-side method the agent never serves"),
]


def _frame(payload: dict[str, Any]) -> str:
    """The pinned ``acp.task.sender`` frame for one JSON-RPC payload."""
    return json.dumps(payload, separators=FRAME_SEPARATORS) + FRAME_TERMINATOR


def _session_facts(contract: dict[str, Any]) -> dict[str, Any]:
    """The runtime facts the Rust dispatcher receives, all deterministic."""
    gen = importlib.import_module("gen_acp_contract_fixtures")
    return {
        "session_id": gen.SESSION_ID,
        "agent_version": gen.AGENT_VERSION,
        "provider": gen.PROVIDER,
        "current_model": gen.CURRENT_MODEL,
        "current_mode_id": "default",
        "modes": [
            {
                "id": mode["id"],
                "name": mode["name"],
                "description": mode["description"],
            }
            for mode in contract["modes"]
        ],
        "available_commands": [
            {
                "name": command["name"],
                "description": command["description"],
                "hint": (command.get("input") or {}).get("hint"),
            }
            for command in contract["available_commands_update_skeleton"]["availableCommands"]
        ],
        "sessions": [{"cwd": CWD, "sessionId": gen.SESSION_ID}],
    }


def _results(contract: dict[str, Any]) -> dict[str, Any]:
    """Deterministic result dicts from the pinned Pydantic result models."""
    gen = importlib.import_module("gen_acp_contract_fixtures")
    from acp.schema import (
        ForkSessionResponse,
        ListSessionsResponse,
        LoadSessionResponse,
        ResumeSessionResponse,
        SessionInfo,
        SessionModeState,
        SessionModelState,
    )

    dump = gen.RESP_DUMP
    modes_state = SessionModeState.model_validate(contract["session_mode_state_skeleton"])
    model_state = SessionModelState.model_validate(contract["session_model_state_skeleton"])

    return {
        "initialize": contract["initialize_response"],
        "authenticate": contract["authenticate_response_skeleton"],
        "session/new": contract["new_session_response_skeleton"],
        "session/load": LoadSessionResponse(models=model_state, modes=modes_state).model_dump(**dump),
        "session/list": ListSessionsResponse(
            sessions=[SessionInfo(session_id=gen.SESSION_ID, cwd=CWD)]
        ).model_dump(**dump),
        "session/set_mode": contract["set_session_mode_response_skeleton"],
        "session/set_model": contract["set_session_model_response_skeleton"],
        "session/set_config_option": contract["set_session_config_option_response_skeleton"],
        "session/prompt": contract["prompt_response_skeleton"],
    }


def build_fixture() -> dict[str, Any]:
    """Collect the fixture without touching the real home or opening a client."""
    from acp.exceptions import RequestError

    gen = importlib.import_module("gen_acp_contract_fixtures")
    contract = gen.collect()
    results = _results(contract)
    cases: list[dict[str, Any]] = []
    request_id = 1

    for method in SUPPORTED_METHODS:
        request = {"jsonrpc": JSONRPC, "id": request_id, "method": method, "params": {}}
        response = {"jsonrpc": JSONRPC, "id": request_id, "result": results[method]}
        cases.append(
            {
                "name": method,
                "method": method,
                "supported": True,
                "request": request,
                "request_frame": _frame(request),
                "response": response,
                "response_frame": _frame(response),
            }
        )
        request_id += 1

    for method, reason in UNSUPPORTED_METHODS:
        request = {"jsonrpc": JSONRPC, "id": request_id, "method": method, "params": {}}
        error = RequestError.method_not_found(method).to_error_obj()
        response = {"jsonrpc": JSONRPC, "id": request_id, "error": error}
        cases.append(
            {
                "name": method,
                "method": method,
                "supported": False,
                "reason": reason,
                "request": request,
                "request_frame": _frame(request),
                "response": response,
                "response_frame": _frame(response),
            }
        )
        request_id += 1

    # session/fork and session/resume are implemented by the Rust dispatcher
    # even though no recorded frame exercises them; mark them supported too.
    supported = set(SUPPORTED_METHODS) | {"session/fork", "session/resume"}
    methods = [
        {
            "method": record["method"],
            "side": record["side"],
            "kind": record["kind"],
            "served_by_hermes": record["served_by_hermes"],
            "runtime_supported": record["method"] in supported,
        }
        for record in contract["methods"]
    ]
    # Not exercised in the 12 frames, but implemented by the Rust table so the
    # coverage test can assert every contract method is present.
    extra_implemented = ["session/fork", "session/resume"]

    return {
        "meta": {
            "protocol_version": contract["meta"]["protocol_version"],
            "acp_package_version": contract["meta"]["acp_package_version"],
            "acp_schema_ref": contract["meta"]["acp_schema_ref"],
            "jsonrpc_version": JSONRPC,
            "frame_separators": list(FRAME_SEPARATORS),
            "frame_terminator": FRAME_TERMINATOR,
            "resp_dump": gen.RESP_DUMP,
            "sources": [
                "acp_adapter/server.py",
                "acp_adapter/auth.py",
                "acp_adapter/commands.py",
                "acp_adapter/modes.py",
                "acp_adapter/model_catalog.py",
                "pinned agent-client-protocol package",
            ],
            "gaps": [
                "No stdio server or transport: only the JSON-RPC frames are recorded.",
                "No live client/session state: all runtime facts are the sentinels in "
                "acp_contract.json, injected into the Rust dispatcher by the parity test.",
                "session/prompt is the deterministic end_turn + zero-usage skeleton; a "
                "real turn needs a live agent and is out of scope for this slice.",
                "Unsupported methods use RequestError.method_not_found(method).to_error_obj() "
                "verbatim, serialized as the pinned acp connection serializes errors.",
            ],
        },
        "session": _session_facts(contract),
        "methods": methods,
        "extra_implemented": extra_implemented,
        "cases": cases,
        "counts": {
            "supported": len(SUPPORTED_METHODS),
            "not_implemented": len(UNSUPPORTED_METHODS),
            "total": len(cases),
        },
    }


def main() -> None:
    # Isolate any import-time home lookup in a throwaway directory; no real user
    # state is read or written, and no ACP client/server is started.
    previous_home = os.environ.get("HERMES_HOME")
    with tempfile.TemporaryDirectory(prefix="hermes-acp-runtime-fixtures-") as temp_home:
        os.environ["HERMES_HOME"] = temp_home
        try:
            fixture = build_fixture()
        finally:
            if previous_home is None:
                os.environ.pop("HERMES_HOME", None)
            else:
                os.environ["HERMES_HOME"] = previous_home
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n"
    )
    print(
        f"wrote {FIXTURE} ({fixture['counts']['total']} frames, "
        f"{fixture['counts']['supported']} supported, "
        f"{fixture['counts']['not_implemented']} NotImplemented)"
    )


if __name__ == "__main__":
    main()
