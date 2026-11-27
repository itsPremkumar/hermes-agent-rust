"""Record deterministic gateway-transport wire cases for the Rust skeleton.

The fixture is derived *read-only* from the two canonical wire sources:

* ``apps/shared/src/gateway-contract.openrpc.json`` — method names, param/result
  schema refs, and the ordered property lists of the result shapes;
* ``tui_gateway/contracts/*.py`` — the Pydantic classes behind those schemas,
  read with :mod:`ast` (no import, no pydantic, no gateway process).

Python's stdlib ``hashlib``/``base64`` supply the *pinned* RFC 6455 vectors that
``rust/hermes_backend/src/gateway_transport.rs`` must reproduce with its own
SHA-1 and Base64. Every frame is a pure byte string: no socket is opened, no
ticket is redeemed, no config/session service is consulted.

Writes ``migration/fixtures/gateway_transport.json``. The Rust replay lives in
``rust/hermes_backend/tests/gateway_transport_parity.rs``; the freshness guard
is ``migration/test_gateway_transport_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_gateway_transport_fixtures.py
"""

from __future__ import annotations

import ast
import base64
import hashlib
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OPENRPC = _REPO / "apps" / "shared" / "src" / "gateway-contract.openrpc.json"
CONTRACTS = _REPO / "tui_gateway" / "contracts"
FIXTURE = _REPO / "migration" / "fixtures" / "gateway_transport.json"

JSONRPC = "2.0"
GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
KEY = "dGhlIHNhbXBsZSBub25jZQ=="  # RFC 6455 §1.3 sample nonce (16 bytes)
PROTOCOL = "hermes-gateway-v1"
MASK = b"\x01\x02\x03\x04"
FRAME_SEPARATORS = (",", ":")

# method -> (contract module, result class, openrpc result schema)
RESULT_SOURCES = {
    "ping": ("liveness.py", "PingResult", "PingResult"),
    "config.get": ("config_free_tier_control.py", "ConfigGetResult", "ConfigGetResult"),
    "tools.list": ("tools_mcp_plugins.py", "ToolsetsListResult", "ToolsetsListResult"),
    "session.list": ("sessions.py", "SessionListResult", "SessionListResult"),
    "client.capabilities": ("liveness.py", "ClientCapabilitiesResult", "ClientCapabilitiesResult"),
    "gateway.capabilities": ("liveness.py", "GatewayCapabilitiesResult", "GatewayCapabilitiesResult"),
}
# Row classes whose field order must match the Rust builders.
ROW_SOURCES = {
    "ToolsetRow": ("tools_mcp_plugins.py", "ToolsetRow", "ToolsetRow"),
    "SessionListRow": ("sessions.py", "SessionListRow", "SessionListRow"),
}
# The skeleton's requested spelling plus the pinned wire spelling.
METHODS = [
    "ping",
    "config.get",
    "tools.list",
    "sessions.list",
    "session.list",
    "client.capabilities",
    "gateway.capabilities",
    "gateway.ping",
]


def _class_fields(module: str, class_name: str) -> list[str]:
    """Annotated fields declared directly on a contract class (no import).

    Pydantic aliases such as ``lineage_root_id = Field(alias="_lineage_root_id")``
    are resolved to their *wire* name so the list matches the OpenRPC properties.
    """
    tree = ast.parse((CONTRACTS / module).read_text(encoding="utf-8"), filename=module)
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == class_name:
            fields: list[str] = []
            for stmt in node.body:
                if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
                    continue
                wire_name = stmt.target.id
                if isinstance(stmt.value, ast.Call):
                    for keyword in stmt.value.keywords:
                        if keyword.arg == "alias" and isinstance(keyword.value, ast.Constant):
                            wire_name = keyword.value.value
                fields.append(wire_name)
            return fields
    raise AssertionError(f"{module}: class {class_name} not found")


def _schema_properties(schemas: dict[str, Any], name: str) -> list[str]:
    schema = schemas[name]
    assert schema.get("type") == "object", name
    return list(schema.get("properties", {}))


def _verify_shapes() -> dict[str, Any]:
    """Fail loudly if the Rust result builders drift from the pinned wire."""
    openrpc = json.loads(OPENRPC.read_text(encoding="utf-8"))
    assert openrpc["openrpc"] == "1.3.2"
    schemas: dict[str, Any] = openrpc["components"]["schemas"]
    methods = {entry["name"]: entry for entry in openrpc["methods"]}

    shapes: dict[str, Any] = {}
    for method, (module, result_class, schema_name) in RESULT_SOURCES.items():
        assert method in methods, f"OpenRPC lost {method}"
        ref = methods[method]["result"]["schema"]["$ref"]
        assert ref == f"#/components/schemas/{schema_name}", (method, ref)
        properties = _schema_properties(schemas, schema_name)
        assert properties == _class_fields(module, result_class), (
            method,
            properties,
            _class_fields(module, result_class),
        )
        shapes[method] = {"schema": schema_name, "properties": properties}
    for label, (module, result_class, schema_name) in ROW_SOURCES.items():
        properties = _schema_properties(schemas, schema_name)
        assert properties == _class_fields(module, result_class), label
        shapes[label] = {"schema": schema_name, "properties": properties}
    # `sessions.list` is a skeleton alias, not a declared wire method.
    assert "sessions.list" not in methods
    assert "session.list" in methods
    assert "session.list" in {
        entry["name"] for entry in openrpc.get("x-canonical-methods", [])
    }
    return shapes


def _frame(payload: dict[str, Any]) -> str:
    """Newline-delimited compact JSON, as the TUI/Desktop gateway writes it."""
    return json.dumps(payload, separators=FRAME_SEPARATORS) + "\n"


def _accept(key: str) -> str:
    return base64.b64encode(hashlib.sha1((key + GUID).encode()).digest()).decode()


def _client_frame(opcode: int, payload: bytes, *, fin: bool = True, masked: bool = True) -> str:
    first = (0x80 if fin else 0) | opcode
    header = bytearray([first])
    if len(payload) < 126:
        header.append((0x80 if masked else 0) | len(payload))
    elif len(payload) < 65536:
        header.append((0x80 if masked else 0) | 126)
        header.extend(len(payload).to_bytes(2, "big"))
    else:
        header.append((0x80 if masked else 0) | 127)
        header.extend(len(payload).to_bytes(8, "big"))
    if masked:
        header.extend(MASK)
        header.extend(byte ^ MASK[i % 4] for i, byte in enumerate(payload))
    else:
        header.extend(payload)
    return bytes(header).hex()


def _apply_mask(raw: bytes) -> bytes:
    return bytes(byte ^ MASK[i % 4] for i, byte in enumerate(raw))


def _config_get_result() -> dict[str, Any]:
    """Pydantic-shaped `ConfigGetResult` dump: every declared field, nulls kept."""
    return {
        "value": "gpt-test",
        "display": None,
        "tool_progress": None,
        "model": None,
        "provider": None,
        "providers": None,
        "home": None,
        "cwd": None,
        "branch": None,
        "config": None,
        "prompt": None,
        "mtime": None,
        "mcp_rev": None,
    }


def _facts() -> dict[str, Any]:
    return {
        "pong": True,
        "per_session_exclusive_submit": True,
        "server_requests": ["approval", "clarify", "sudo"],
        "declines_not_shown": True,
        "canonical_clarify_batch": False,
        "desktop_local": True,
        "config_get": [{"key": "model", "result": _config_get_result()}],
        "toolsets": [
            {
                "name": "filesystem",
                "description": "File reads",
                "tool_count": 2,
                "enabled": True,
                "tools": ["read_file", "write_file"],
            },
            {
                "name": "browser",
                "description": "Web access",
                "tool_count": 1,
                "enabled": False,
                "tools": None,
            },
        ],
        "sessions": [
            {
                "id": "s1",
                "resolved_id": None,
                "title": "morning",
                "preview": "first",
                "started_at": 1700000000.0,
                "message_count": 4,
                "live_message_count": None,
                "source": "cli",
                "lineage_root_id": None,
                "hidden": False,
            },
            {
                "id": "s2",
                "resolved_id": "s1",
                "title": "compressed",
                "preview": "second",
                "started_at": 1700000001.0,
                "message_count": 9,
                "live_message_count": 2,
                "source": "desktop",
                "lineage_root_id": "s0",
                "hidden": True,
            },
        ],
    }


def _request(method: str, params: dict[str, Any] | None = None, ident: Any = 1) -> dict[str, Any]:
    return {"jsonrpc": JSONRPC, "id": ident, "method": method, "params": params or {}}


def _success(ident: Any, result: Any) -> dict[str, Any]:
    return {"jsonrpc": JSONRPC, "id": ident, "result": result}


def _error(ident: Any, code: int, message: str) -> dict[str, Any]:
    return {"jsonrpc": JSONRPC, "id": ident, "error": {"code": code, "message": message}}


def _rpc_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, request: dict[str, Any], response: dict[str, Any], *, supported: bool) -> None:
        cases.append(
            {
                "name": name,
                "request": request,
                "request_frame": _frame(request),
                "response": response,
                "response_frame": _frame(response),
                "supported": supported,
            }
        )

    add("ping", _request("ping"), _success(1, {"pong": True}), supported=True)
    add(
        "config.get",
        _request("config.get", {"key": "model"}),
        _success(1, _config_get_result()),
        supported=True,
    )
    add(
        "config.get/unknown-key",
        _request("config.get", {"key": "nope"}),
        _error(1, -32602, "Invalid params: unknown config key: nope"),
        supported=True,
    )
    add(
        "tools.list",
        _request("tools.list", {"session_id": None}),
        _success(
            1,
            {
                "toolsets": [
                    {
                        "name": "filesystem",
                        "description": "File reads",
                        "tool_count": 2,
                        "enabled": True,
                        "tools": ["read_file", "write_file"],
                    },
                    {
                        "name": "browser",
                        "description": "Web access",
                        "tool_count": 1,
                        "enabled": False,
                        "tools": None,
                    },
                ]
            },
        ),
        supported=True,
    )
    add(
        "sessions.list/alias",
        _request("sessions.list", {"limit": 1}),
        _success(
            1,
            {
                "sessions": [
                    {
                        "id": "s1",
                        "resolved_id": None,
                        "title": "morning",
                        "preview": "first",
                        "started_at": 1700000000.0,
                        "message_count": 4,
                        "live_message_count": None,
                        "source": "cli",
                        "_lineage_root_id": None,
                    }
                ]
            },
        ),
        supported=True,
    )
    add(
        "session.list/include-hidden",
        _request("session.list", {"include_hidden": True}, ident="req-2"),
        _success(
            "req-2",
            {
                "sessions": [
                    {
                        "id": "s1",
                        "resolved_id": None,
                        "title": "morning",
                        "preview": "first",
                        "started_at": 1700000000.0,
                        "message_count": 4,
                        "live_message_count": None,
                        "source": "cli",
                        "_lineage_root_id": None,
                    },
                    {
                        "id": "s2",
                        "resolved_id": "s1",
                        "title": "compressed",
                        "preview": "second",
                        "started_at": 1700000001.0,
                        "message_count": 9,
                        "live_message_count": 2,
                        "source": "desktop",
                        "_lineage_root_id": "s0",
                    },
                ]
            },
        ),
        supported=True,
    )
    add(
        "client.capabilities",
        _request("client.capabilities", {"server_requests": True}),
        _success(
            1,
            {
                "server_requests": ["approval", "clarify", "sudo"],
                "declines_not_shown": True,
                "canonical_clarify_batch": False,
                "desktop_local": True,
            },
        ),
        supported=True,
    )
    add(
        "gateway.capabilities",
        _request("gateway.capabilities"),
        _success(1, {"per_session_exclusive_submit": True}),
        supported=True,
    )
    add(
        "unknown-method",
        _request("does.not.exist"),
        _error(1, -32601, "Method not found: does.not.exist"),
        supported=False,
    )
    return cases


def _upgrade_section() -> dict[str, Any]:
    accept = _accept(KEY)
    raw = (
        f"GET /api/ws?ticket=abc123 HTTP/1.1\r\n"
        f"Host: 127.0.0.1:8642\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: keep-alive, Upgrade\r\n"
        f"Sec-WebSocket-Key: {KEY}\r\n"
        f"Sec-WebSocket-Version: 13\r\n"
        f"Sec-WebSocket-Protocol: {PROTOCOL}, hermes-gateway-ticket.abc123\r\n"
        f"\r\n"
    )
    accepted = (
        "HTTP/1.1 101 Switching Protocols\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        f"Sec-WebSocket-Accept: {accept}\r\n"
        f"Sec-WebSocket-Protocol: {PROTOCOL}\r\n"
        "\r\n"
    )

    def reject(name: str, raw_request: str, status: int, phrase: str) -> dict[str, Any]:
        return {
            "name": name,
            "raw": raw_request,
            "status": status,
            "response": (
                f"HTTP/1.1 {status} {phrase}\r\n"
                "Connection: close\r\n"
                "Content-Length: 0\r\n"
                "\r\n"
            ),
        }

    head = raw.split("\r\n\r\n")[0]
    return {
        "accept": {
            "key": KEY,
            "accept_key": accept,
            "raw": raw,
            "response": accepted,
            "query_ticket": "abc123",
        },
        "rejects": [
            reject(
                "missing-key",
                "\r\n".join(line for line in head.split("\r\n") if "Sec-WebSocket-Key" not in line)
                + "\r\n\r\n",
                400,
                "Bad Request",
            ),
            reject(
                "missing-upgrade",
                "\r\n".join(line for line in head.split("\r\n") if line != "Upgrade: websocket")
                + "\r\n\r\n",
                400,
                "Bad Request",
            ),
            reject(
                "wrong-version",
                head.replace("Sec-WebSocket-Version: 13", "Sec-WebSocket-Version: 12") + "\r\n\r\n",
                400,
                "Bad Request",
            ),
            reject(
                "bad-key",
                head.replace(KEY, "abc") + "\r\n\r\n",
                400,
                "Bad Request",
            ),
            reject(
                "wrong-path",
                head.replace("/api/ws?ticket=abc123", "/api/other") + "\r\n\r\n",
                404,
                "Not Found",
            ),
            reject(
                "wrong-method",
                head.replace("GET ", "POST ") + "\r\n\r\n",
                405,
                "Method Not Allowed",
            ),
        ],
    }


def _frames_section() -> dict[str, Any]:
    text = _frame({"jsonrpc": JSONRPC, "id": 1, "method": "ping", "params": {}}).rstrip("\n")
    text_hex = _client_frame(0x1, text.encode())
    ping_hex = _client_frame(0x9, b"hi")
    close_hex = _client_frame(0x8, (1000).to_bytes(2, "big") + b"bye")
    long_text = "x" * 200
    extended_hex = _client_frame(0x1, long_text.encode())
    response_hex = (
        b"\x81"
        + bytes([len(text)])
        + text.encode()
    ).hex()

    def error(name: str, raw: bytes | str, expected: str) -> dict[str, Any]:
        hex_value = raw if isinstance(raw, str) else raw.hex()
        return {"name": name, "hex": hex_value, "error": expected}

    huge = b"\x82\xff" + (2**64 - 1).to_bytes(8, "big") + MASK
    return {
        "text": {"hex": text_hex, "text": text, "server_hex": response_hex},
        "extended": {"hex": extended_hex, "text": long_text},
        "ping": {"hex": ping_hex, "pong_hex": (b"\x8a\x02hi").hex()},
        "close": {
            "hex": close_hex,
            "code": 1000,
            "reason": "bye",
            "echo_hex": _client_frame_query_close(),
        },
        "errors": [
            error("truncated", b"\x81", "Truncated"),
            error("fragmented", bytes([0x01, 0x80]) + MASK + _apply_mask(b"x"), "Fragmented"),
            error("unmasked", b"\x81\x02{}", "UnmaskedClientFrame"),
            error("binary", _client_frame(0x2, b"raw"), "UnsupportedOpcode"),
            error("invalid-utf8", _client_frame(0x1, b"\xff"), "InvalidUtf8"),
            error("invalid-close", _client_frame(0x8, b"\x03"), "InvalidCloseCode"),
            error("too-large", huge, "TooLarge"),
        ],
    }


def _client_frame_query_close() -> str:
    """Unmasked close echo the server emits for code=1000, reason='bye'."""
    return (b"\x88\x05" + (1000).to_bytes(2, "big") + b"bye").hex()


def _serve_section() -> dict[str, Any]:
    def plan(
        name: str,
        host: str,
        port: int,
        *,
        ticket_required: bool,
        allow_wildcard: bool,
        bind_addr: str,
        advertised: str,
        require_ticket: bool,
    ) -> dict[str, Any]:
        return {
            "name": name,
            "facts": {
                "host": host,
                "port": port,
                "ticket_required": ticket_required,
                "allow_wildcard_bind": allow_wildcard,
            },
            "plan": {
                "bind_addr": bind_addr,
                "advertised_host": advertised,
                "require_ticket": require_ticket,
                "subprotocol": PROTOCOL,
            },
        }

    def refusal(name: str, host: str, expected: str) -> dict[str, Any]:
        return {
            "name": name,
            "facts": {
                "host": host,
                "port": 8642,
                "ticket_required": False,
                "allow_wildcard_bind": False,
            },
            "refusal": expected,
        }

    return {
        "cases": [
            plan(
                "loopback",
                "127.0.0.1",
                0,
                ticket_required=False,
                allow_wildcard=False,
                bind_addr="127.0.0.1:0",
                advertised="127.0.0.1",
                require_ticket=False,
            ),
            plan(
                "loopback-ticketed",
                "127.0.0.1",
                8642,
                ticket_required=True,
                allow_wildcard=False,
                bind_addr="127.0.0.1:8642",
                advertised="127.0.0.1",
                require_ticket=True,
            ),
            plan(
                "ipv6-loopback",
                "::1",
                8642,
                ticket_required=False,
                allow_wildcard=False,
                bind_addr="::1:8642",
                advertised="::1",
                require_ticket=False,
            ),
            plan(
                "wildcard",
                "0.0.0.0",
                8642,
                ticket_required=False,
                allow_wildcard=True,
                bind_addr="0.0.0.0:8642",
                advertised="127.0.0.1",
                require_ticket=True,
            ),
            plan(
                "explicit-non-loopback",
                "192.168.1.2",
                8642,
                ticket_required=False,
                allow_wildcard=False,
                bind_addr="192.168.1.2:8642",
                advertised="127.0.0.1",
                require_ticket=True,
            ),
            refusal("empty-host", "", "EmptyHost"),
            refusal("wildcard-not-allowed", "0.0.0.0", "WildcardBindNotAllowed"),
        ],
    }


def build_fixture() -> dict[str, Any]:
    shapes = _verify_shapes()
    rpc_cases = _rpc_cases()
    return {
        "meta": {
            "source_openrpc": str(OPENRPC.relative_to(_REPO)).replace("\\", "/"),
            "source_contracts": "tui_gateway/contracts/",
            "jsonrpc": JSONRPC,
            "protocol": PROTOCOL,
            "methods": METHODS,
            "counts": {"cases": len(rpc_cases), "supported": sum(c["supported"] for c in rpc_cases)},
            "alias_note": "sessions.list is a skeleton alias; the pinned wire spells it session.list",
        },
        "shapes": shapes,
        "sha1": [
            {"input": "", "hex": hashlib.sha1(b"").hexdigest()},
            {"input": "abc", "hex": hashlib.sha1(b"abc").hexdigest()},
            {"input": "gateway", "hex": hashlib.sha1(b"gateway").hexdigest()},
        ],
        "upgrade": _upgrade_section(),
        "frames": _frames_section(),
        "rpc": {
            "facts": _facts(),
            "cases": rpc_cases,
            "parse_errors": [
                {"name": "bad-json", "text": "not json", "error": "InvalidJson"},
                {"name": "array", "text": "[]", "error": "NotObject"},
                {
                    "name": "bad-version",
                    "text": json.dumps({"jsonrpc": "1.0", "id": 1, "method": "ping"}),
                    "error": "InvalidVersion",
                },
                {
                    "name": "missing-id",
                    "text": json.dumps({"jsonrpc": JSONRPC, "method": "ping"}),
                    "error": "MissingId",
                },
            ],
            "envelopes": {
                "success": _success(1, {"pong": True}),
                "error": _error(1, -32601, "Method not found: does.not.exist"),
            },
        },
        "serve": _serve_section(),
    }


def main() -> None:
    payload = build_fixture()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(payload, indent=2, ensure_ascii=True) + "\n", encoding="utf-8"
    )
    print(f"wrote {FIXTURE.relative_to(_REPO)} ({len(payload['rpc']['cases'])} RPC cases)")


if __name__ == "__main__":
    main()
