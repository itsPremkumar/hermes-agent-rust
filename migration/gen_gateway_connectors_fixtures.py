"""Record deterministic CONNECTORS / live-tool-registry decisions from the pinned sources.

Source of truth (read with :mod:`ast`, never imported — no service, config,
socket, env or filesystem state is touched):

  * `tools/connectors/contract.py` — `TargetState`, `Actor`, `SettleReason`,
    `RESOLVED_STATES`, the `TRANSITIONS` table and `resolves()` / `allowed()`.
  * `tools/connectors/live.py` / `operation.py` / `run.py` — op ids, profile-keyed
    open operations, reissue refusal reasons, the operation deadline.
  * `tools/connectors/targets.py` — the per-kind action verbs and alias shape.
  * `tools/connectors/gateway/names.py` / `wire.py` / `config.py` — the
    `connectors__` name ownership, the six gateway connection states and the
    dispatch cap.
  * `tui_gateway/methods_connectors.py` / `connector_payload.py` /
    `connector_refusals.py` / `contracts/connectors.py` — the RPC lifecycle,
    owner checks, error codes and secret-key redaction.
  * `apps/desktop/src/store/connection-request.ts` — `op_id` / `seq` frame gating.
  * `hermes_cli/config_env_routing.py` — the UPPER_SNAKE env-key shape.

The native core is `rust/hermes_backend/src/gateway_connectors.rs`; its byte
replay is `rust/hermes_backend/tests/gateway_connectors_parity.rs`; the freshness
guard is `migration/test_gateway_connectors_parity.py`.

Run with the pinned test python (stdlib only):
    python migration/gen_gateway_connectors_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CONTRACT = _REPO / "tools" / "connectors" / "contract.py"
_TARGETS = _REPO / "tools" / "connectors" / "targets.py"
_RUN = _REPO / "tools" / "connectors" / "run.py"
_OPERATION = _REPO / "tools" / "connectors" / "operation.py"
_LIVE = _REPO / "tools" / "connectors" / "live.py"
_NAMES = _REPO / "tools" / "connectors" / "gateway" / "names.py"
_WIRE = _REPO / "tools" / "connectors" / "gateway" / "wire.py"
_GATEWAY_CONFIG = _REPO / "tools" / "connectors" / "gateway" / "config.py"
_METHODS = _REPO / "tui_gateway" / "methods_connectors.py"
_PAYLOAD = _REPO / "tui_gateway" / "connector_payload.py"
_REFUSALS = _REPO / "tui_gateway" / "connector_refusals.py"
_CONTRACTS = _REPO / "tui_gateway" / "contracts" / "connectors.py"
_ENV_ROUTING = _REPO / "hermes_cli" / "config_env_routing.py"
_DESKTOP_STORE = _REPO / "apps" / "desktop" / "src" / "store" / "connection-request.ts"
_TUI_AGENTS = _REPO / "tui_gateway" / "AGENTS.md"
OUT = _REPO / "migration" / "fixtures" / "gateway_connectors.json"

MODULE = "gateway_connectors"

DISCOVERY_FACT_KEYS = ("available", "requested", "rows")
ROW_FACT_KEYS = (
    "connector",
    "enabled",
    "connected",
    "connection_status",
    "status_reason",
    "gateway_disabled_tools",
    "tools",
)
TRANSITION_FACT_KEYS = ("kind", "from", "to", "actor", "deadline_reached", "targets")
TARGET_FACT_KEYS = ("name", "kind", "state")
FRAME_FACT_KEYS = (
    "action",
    "current_op_id",
    "current_seq",
    "settled",
    "frame_op_id",
    "frame_seq",
    "has_op_id",
    "has_tool_call_id",
    "deadline_at",
    "target_count",
    "has_display",
)
OWNERSHIP_FACT_KEYS = (
    "connectors_available",
    "compute_host",
    "owner_finalized",
    "owner_session_id",
    "caller_session_id",
    "origin_matches",
    "owner_profile_key",
    "caller_profile_key",
)
NAME_FACT_KEYS = ("names", "connector", "tool")
REDACTION_FACT_KEYS = ("fields", "registered_env_names", "env_keys")
FIELD_FACT_KEYS = ("key", "is_bool", "has_secret_keyword")

DISCOVERY_FIELDS = ("decision", "code", "connectors", "count")
PROJECTION_FIELDS = (
    "connector",
    "enabled",
    "credential_status",
    "connected",
    "available_tools",
    "status_reason",
)
TRANSITION_FIELDS = (
    "allowed_actor",
    "permitted",
    "from_resolved",
    "to_resolved",
    "all_resolved",
    "settle",
)
FRAME_FIELDS = ("decision", "reason", "effective_seq")
OWNERSHIP_FIELDS = ("decision", "reason", "code", "bound_profile_key")
NAME_CLASS_FIELDS = ("name", "is_connector", "parsed_connector", "parsed_tool", "valid")
NAME_FIELDS = ("classified", "formatted", "vendor_candidates", "batch_sentinel")
FIELD_DECISION_FIELDS = ("key", "action")
REDACTION_FIELDS = ("decisions", "env_settings")


# --------------------------------------------------------------------------- #
# AST reads + import-time allowlist assertions
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assigned_value(tree: ast.Module, name: str) -> ast.expr:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            if any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
                return node.value
        elif isinstance(node, ast.AnnAssign):
            if isinstance(node.target, ast.Name) and node.target.id == name and node.value is not None:
                return node.value
    raise AssertionError(f"missing assignment for {name}")


def _literal(tree: ast.Module, name: str) -> Any:
    return ast.literal_eval(_assigned_value(tree, name))


def _regex_pattern(tree: ast.Module, name: str) -> str:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Call), (name, type(node))
    assert isinstance(node.func, ast.Attribute) and node.func.attr == "compile", name
    return ast.literal_eval(node.args[0])


def _function(tree: ast.Module, name: str) -> ast.FunctionDef | ast.AsyncFunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _str_constant(node: ast.expr) -> str:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Attribute):
        return node.attr
    if isinstance(node, ast.Name):
        return node.id
    raise AssertionError(f"not a string-ish node: {ast.dump(node)}")


def _enum_values(tree: ast.Module, cls: str) -> dict[str, str]:
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == cls:
            values: dict[str, str] = {}
            for stmt in node.body:
                if isinstance(stmt, ast.Assign) and isinstance(stmt.value, ast.Constant):
                    if isinstance(stmt.value.value, str):
                        for target in stmt.targets:
                            if isinstance(target, ast.Name):
                                values[target.id] = stmt.value.value
            return values
    raise AssertionError(f"missing enum {cls}")


def _frozenset_literal(tree: ast.Module, name: str) -> tuple[str, ...]:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Call) and isinstance(node.func, ast.Name), name
    assert node.func.id == "frozenset", name
    arg = node.args[0]
    assert isinstance(arg, (ast.Set, ast.Tuple, ast.List)), name
    values = arg.elts if isinstance(arg, ast.Set) else arg.elts
    return tuple(_str_constant(element) for element in values)


def _literal_union(tree: ast.Module, name: str) -> tuple[str, ...]:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Subscript), (name, type(node))
    assert isinstance(node.value, ast.Name) and node.value.id == "Literal", name
    slice_node = node.slice
    assert isinstance(slice_node, ast.Tuple), name
    return tuple(ast.literal_eval(element) for element in slice_node.elts)


def _enum_set(tree: ast.Module, name: str) -> tuple[str, ...]:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Call) and isinstance(node.func, ast.Name), name
    assert node.func.id == "frozenset", name
    arg = node.args[0]
    assert isinstance(arg, ast.Set), name
    return tuple(_str_constant(element) for element in arg.elts)


def _transition_table(tree: ast.Module) -> dict[tuple[str, str], dict[str, str]]:
    node = _assigned_value(tree, "TRANSITIONS")
    assert isinstance(node, ast.Dict), type(node)
    table: dict[tuple[str, str], dict[str, str]] = {}
    for key, value in zip(node.keys, node.values):
        assert isinstance(key, ast.Tuple) and len(key.elts) == 2
        assert isinstance(value, ast.Dict)
        edges = {
            _str_constant(to): _str_constant(actor)
            for to, actor in zip(value.keys, value.values)
        }
        table[(_str_constant(key.elts[0]), _str_constant(key.elts[1]))] = edges
    return table


def _set_in_function(tree: ast.Module, name: str) -> set[str]:
    fn = _function(tree, name)
    for node in ast.walk(fn):
        if isinstance(node, ast.Set):
            return {_str_constant(element) for element in node.elts}
    raise AssertionError(f"no set literal in {name}")


def _tuple_head(tree: ast.Module, name: str) -> int:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Tuple) and node.elts, name
    head = node.elts[0]
    assert isinstance(head, ast.Constant) and isinstance(head.value, int), name
    return head.value


def _annotated_pattern(tree: ast.Module, name: str) -> str:
    node = _assigned_value(tree, name)
    for child in ast.walk(node):
        if isinstance(child, ast.Constant) and isinstance(child.value, str) and child.value.startswith("^"):
            return child.value
    raise AssertionError(f"no pattern in {name}")


_CONTRACT_TREE = _module(_CONTRACT)
_TARGETS_TREE = _module(_TARGETS)
_RUN_TREE = _module(_RUN)
_OPERATION_TREE = _module(_OPERATION)
_NAMES_TREE = _module(_NAMES)
_WIRE_TREE = _module(_WIRE)
_GATEWAY_CONFIG_TREE = _module(_GATEWAY_CONFIG)
_METHODS_TREE = _module(_METHODS)
_PAYLOAD_TREE = _module(_PAYLOAD)
_REFUSALS_TREE = _module(_REFUSALS)
_CONTRACTS_TREE = _module(_CONTRACTS)
_ENV_ROUTING_TREE = _module(_ENV_ROUTING)

TARGET_STATE = _enum_values(_CONTRACT_TREE, "TargetState")
ACTOR = _enum_values(_CONTRACT_TREE, "Actor")
SETTLE_REASON = _enum_values(_CONTRACT_TREE, "SettleReason")
KINDS = _literal(_CONTRACT_TREE, "KINDS")
RESOLVED_STATES = _enum_set(_CONTRACT_TREE, "RESOLVED_STATES")
TRANSITIONS = _transition_table(_CONTRACT_TREE)

CONNECTOR_ACTIONS = _literal(_TARGETS_TREE, "CONNECTOR_ACTIONS")
MCP_ACTIONS = _literal(_TARGETS_TREE, "MCP_ACTIONS")
ALIAS_PATTERN = _literal(_TARGETS_TREE, "ALIAS_PATTERN")
TARGET_FIELDS = _frozenset_literal(_TARGETS_TREE, "_TARGET_FIELDS")

REISSUE_REASONS = (
    _literal(_RUN_TREE, "UNKNOWN_TARGET"),
    _literal(_RUN_TREE, "MIXED_KINDS"),
    _literal(_RUN_TREE, "LINK_STILL_VALID"),
    _literal(_RUN_TREE, "SETTLED"),
    _literal(_RUN_TREE, "NOT_ALLOWED"),
    _literal(_RUN_TREE, "REFUSED"),
)
WATCH_INTERVAL_SECONDS = int(_literal(_RUN_TREE, "WATCH_INTERVAL_SECONDS"))
OPERATION_DEADLINE_SECONDS = int(_literal(_OPERATION_TREE, "OPERATION_DEADLINE_SECONDS"))

CONNECTOR_NAME_PREFIX = _literal(_NAMES_TREE, "CONNECTOR_NAME_PREFIX")
CONNECTOR_BATCH_SENTINEL = _literal(_NAMES_TREE, "CONNECTOR_BATCH_SENTINEL")
CONNECTION_STATUSES = _literal_union(_WIRE_TREE, "ConnectionStatus")
CONNECTOR_RETURN_TARGETS = _literal_union(_WIRE_TREE, "ConnectorReturnTarget")
CONNECTOR_INITIATORS = _literal_union(_WIRE_TREE, "ConnectorInitiator")
EXECUTE_ERROR_CODES = _literal(_WIRE_TREE, "EXECUTE_ERROR_CODES")
MAX_CALLS_PER_DISPATCH = _literal(_GATEWAY_CONFIG_TREE, "MAX_CALLS_PER_DISPATCH")
FALSE_STRINGS = _frozenset_literal(_GATEWAY_CONFIG_TREE, "_FALSE_STRINGS")

CONNECTOR_RPC_METHODS = tuple(sorted(_frozenset_literal(_METHODS_TREE, "_CONNECTOR_RPC_METHODS")))
ACCOUNT_CREATES_GUEST = _literal(_METHODS_TREE, "_ACCOUNT_CREATES_GUEST")
REDACT_EXACT_KEYS = tuple(sorted(_set_in_function(_PAYLOAD_TREE, "connector_ui_payload")))
ERROR_INVALID_PARAMS = _tuple_head(_REFUSALS_TREE, "INVALID_PARAMS")
ERROR_INVALID_ANSWER = _tuple_head(_REFUSALS_TREE, "INVALID_ANSWER")
ERROR_UNKNOWN_OPERATION = _tuple_head(_REFUSALS_TREE, "UNKNOWN_OPERATION")
ERROR_REASONS = _enum_values(_CONTRACTS_TREE, "ConnectorErrorReason")
CONNECTOR_NAME_PATTERN = _annotated_pattern(_CONTRACTS_TREE, "ConnectorSlug")
ENV_SHAPE_PATTERN = _regex_pattern(_ENV_ROUTING_TREE, "_ENV_SHAPE_RE")

# The loop at the foot of contract.py copies every mcp edge to plugin/skill.
_contract_text = _CONTRACT.read_text(encoding="utf-8")
assert 'for _kind in ("plugin", "skill"):' in _contract_text
for (_kind, _from), _edges in list(TRANSITIONS.items()):
    if _kind == "mcp":
        for _copy_kind in ("plugin", "skill"):
            TRANSITIONS[(_copy_kind, _from)] = dict(_edges)

# The allowlists are load-bearing: a drift changes what the core permits, so
# refuse to generate silently.
assert tuple(TARGET_STATE.values()) == (
    "pending", "initiated", "connected", "skipped", "failed", "expired", "not_connected"
), TARGET_STATE
assert tuple(ACTOR.values()) == ("user", "backend_watcher", "clock"), ACTOR
assert tuple(SETTLE_REASON.values()) == (
    "all_resolved", "continue", "deadline", "interrupt"
), SETTLE_REASON
assert KINDS == ("connector", "mcp", "plugin", "skill"), KINDS
assert RESOLVED_STATES == ("connected", "skipped"), RESOLVED_STATES
assert TRANSITIONS == {
    ("connector", "pending"): {
        "initiated": "backend_watcher", "failed": "backend_watcher", "skipped": "user"
    },
    ("connector", "initiated"): {
        "connected": "backend_watcher", "failed": "backend_watcher",
        "expired": "clock", "skipped": "user",
    },
    ("connector", "failed"): {"initiated": "user", "skipped": "user"},
    ("connector", "expired"): {"initiated": "user", "skipped": "user"},
    ("mcp", "pending"): {"initiated": "backend_watcher", "failed": "backend_watcher", "skipped": "user"},
    ("mcp", "initiated"): {
        "connected": "backend_watcher", "failed": "backend_watcher", "skipped": "user"
    },
    ("mcp", "failed"): {"initiated": "user", "skipped": "user"},
    ("plugin", "pending"): {"initiated": "backend_watcher", "failed": "backend_watcher", "skipped": "user"},
    ("plugin", "initiated"): {
        "connected": "backend_watcher", "failed": "backend_watcher", "skipped": "user"
    },
    ("plugin", "failed"): {"initiated": "user", "skipped": "user"},
    ("skill", "pending"): {"initiated": "backend_watcher", "failed": "backend_watcher", "skipped": "user"},
    ("skill", "initiated"): {
        "connected": "backend_watcher", "failed": "backend_watcher", "skipped": "user"
    },
    ("skill", "failed"): {"initiated": "user", "skipped": "user"},
}, TRANSITIONS
assert CONNECTOR_ACTIONS == ("display", "status", "connect", "reconnect", "rename"), CONNECTOR_ACTIONS
assert MCP_ACTIONS == ("install", "enable", "authorize"), MCP_ACTIONS
assert ALIAS_PATTERN == r"^[a-z0-9][a-z0-9-]{0,31}$", ALIAS_PATTERN
assert TARGET_FIELDS == ("name", "mcp", "alias", "to"), TARGET_FIELDS
assert REISSUE_REASONS == (
    "unknown_target", "mixed_kinds", "link_still_valid", "settled", "not_allowed", "refused"
), REISSUE_REASONS
assert WATCH_INTERVAL_SECONDS == 5, WATCH_INTERVAL_SECONDS
assert OPERATION_DEADLINE_SECONDS == 600, OPERATION_DEADLINE_SECONDS
assert CONNECTOR_NAME_PREFIX == "connectors__", CONNECTOR_NAME_PREFIX
assert CONNECTOR_BATCH_SENTINEL == "connectors__execute", CONNECTOR_BATCH_SENTINEL
assert CONNECTION_STATUSES == (
    "pending", "active", "failed", "expired", "revoked", "inactive"
), CONNECTION_STATUSES
assert CONNECTOR_RETURN_TARGETS == ("hermes-desktop", "hermes-desktop-dev", "portal")
assert CONNECTOR_INITIATORS == ("agent_tool", "desktop_page", "card_retry")
assert EXECUTE_ERROR_CODES["CONNECTION_REQUIRED"] == ("product", 409), EXECUTE_ERROR_CODES
assert MAX_CALLS_PER_DISPATCH == 10, MAX_CALLS_PER_DISPATCH
assert FALSE_STRINGS == ("false", "0", "no", "off", ""), FALSE_STRINGS
assert CONNECTOR_RPC_METHODS == (
    "connection.respond", "connectors.connect", "connectors.list"
), CONNECTOR_RPC_METHODS
assert ACCOUNT_CREATES_GUEST == {"status": False, "connect": True}, ACCOUNT_CREATES_GUEST
assert REDACT_EXACT_KEYS == (
    "authorization", "cookie", "credentials", "proxy-authorization", "set-cookie"
), REDACT_EXACT_KEYS
assert (ERROR_INVALID_PARAMS, ERROR_INVALID_ANSWER, ERROR_UNKNOWN_OPERATION) == (4000, 4002, 4004)
assert ERROR_REASONS["not_owner"] == "NOT_OWNER", ERROR_REASONS
assert ERROR_REASONS["unsupported_runtime"] == "UNSUPPORTED_RUNTIME", ERROR_REASONS
assert CONNECTOR_NAME_PATTERN == r"^[a-z0-9][a-z0-9_-]*$", CONNECTOR_NAME_PATTERN
assert ENV_SHAPE_PATTERN == r"^[A-Z][A-Z0-9_]*$", ENV_SHAPE_PATTERN

# The op lives in live.py, keyed by (profile_key, session_key); the card must
# never park the tool thread, and tui_gateway owns the owner/runtime refusals.
_live_text = " ".join(_LIVE.read_text(encoding="utf-8").split())
assert "def _key(session_key: str, profile_home" in _live_text
assert "operation.op_id == op_id" in _live_text
assert "and not operation.settled" in _live_text
_methods_text = " ".join(_METHODS.read_text(encoding="utf-8").split())
assert '4001, ConnectorErrorReason.not_owner' in _methods_text
assert '5033, ConnectorErrorReason.unsupported_runtime' in _methods_text
assert '4004, ConnectorErrorReason.unknown_operation' in _methods_text
assert "@method(\"connectors.operation.status\")" in _methods_text
assert "@method(\"connection.respond\")" in _methods_text
_desktop_text = " ".join(_DESKTOP_STORE.read_text(encoding="utf-8").split())
assert "status.op_id !== request.opId || status.seq <= request.seq" in _desktop_text
assert "update.op_id !== request.opId || request.settled" in _desktop_text
_agents_text = " ".join(_TUI_AGENTS.read_text(encoding="utf-8").split())
assert "connection.request" in _agents_text
assert "connection.respond {op_id}" in _agents_text
assert "connectors.operation.status" in _agents_text
assert "the card never parks the tool thread" in _agents_text.lower()

_ERROR_NOT_OWNER = 4001
_ERROR_UNSUPPORTED_RUNTIME = 5033
_ERROR_CONNECTORS_UNAVAILABLE = 4031
_ERROR_REQUEST_FAILED = 5034
_REDACTED_KEYS = set(REDACT_EXACT_KEYS)
_CONNECT_URL_KEY = "connect_url"
_ENV_SHAPE_RE = re.compile(ENV_SHAPE_PATTERN)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_connectors.rs
# --------------------------------------------------------------------------- #

def connector_row(
    connector: str,
    *,
    enabled: bool = True,
    connected: bool = False,
    connection_status: str | None = None,
    status_reason: str | None = None,
    gateway_disabled_tools: list[str] | None = None,
    tools: list[str] | None = None,
) -> dict:
    result = {
        "connector": connector,
        "enabled": enabled,
        "connected": connected,
        "connection_status": connection_status,
        "status_reason": status_reason,
        "gateway_disabled_tools": list(gateway_disabled_tools or []),
        "tools": list(tools or []),
    }
    assert tuple(result) == ROW_FACT_KEYS
    return result


def discovery_facts(
    rows: list[dict],
    *,
    available: bool = True,
    requested: list[str] | None = None,
) -> dict:
    result = {"available": available, "requested": list(requested or []), "rows": list(rows)}
    assert tuple(result) == DISCOVERY_FACT_KEYS
    return result


def target_fact(name: str, kind: str, state: str) -> dict:
    result = {"name": name, "kind": kind, "state": state}
    assert tuple(result) == TARGET_FACT_KEYS
    return result


def transition_facts(
    kind: str,
    from_: str,
    to: str,
    actor: str,
    *,
    deadline_reached: bool = False,
    targets: list[dict] | None = None,
) -> dict:
    result = {
        "kind": kind,
        "from": from_,
        "to": to,
        "actor": actor,
        "deadline_reached": deadline_reached,
        "targets": list(targets or []),
    }
    assert tuple(result) == TRANSITION_FACT_KEYS
    return result


def frame_facts(
    action: str,
    *,
    current_op_id: str = "op-one",
    current_seq: int = 0,
    settled: bool = False,
    frame_op_id: str = "",
    frame_seq: int = 0,
    has_op_id: bool = True,
    has_tool_call_id: bool = True,
    deadline_at: int = 600,
    target_count: int = 1,
    has_display: bool = False,
) -> dict:
    result = {
        "action": action,
        "current_op_id": current_op_id,
        "current_seq": current_seq,
        "settled": settled,
        "frame_op_id": frame_op_id,
        "frame_seq": frame_seq,
        "has_op_id": has_op_id,
        "has_tool_call_id": has_tool_call_id,
        "deadline_at": deadline_at,
        "target_count": target_count,
        "has_display": has_display,
    }
    assert tuple(result) == FRAME_FACT_KEYS
    return result


def ownership_facts(
    *,
    connectors_available: bool = True,
    compute_host: bool = False,
    owner_finalized: bool = False,
    owner_session_id: str = "s1",
    caller_session_id: str = "s1",
    origin_matches: bool = True,
    owner_profile_key: str = "home-one",
    caller_profile_key: str | None = "home-one",
) -> dict:
    result = {
        "connectors_available": connectors_available,
        "compute_host": compute_host,
        "owner_finalized": owner_finalized,
        "owner_session_id": owner_session_id,
        "caller_session_id": caller_session_id,
        "origin_matches": origin_matches,
        "owner_profile_key": owner_profile_key,
        "caller_profile_key": caller_profile_key,
    }
    assert tuple(result) == OWNERSHIP_FACT_KEYS
    return result


def name_facts(names: list[str], connector: str = "gmail", tool: str = "GMAIL_SEND_MAIL") -> dict:
    result = {"names": list(names), "connector": connector, "tool": tool}
    assert tuple(result) == NAME_FACT_KEYS
    return result


def field_fact(key: str, *, is_bool: bool = False, has_secret_keyword: bool = False) -> dict:
    result = {"key": key, "is_bool": is_bool, "has_secret_keyword": has_secret_keyword}
    assert tuple(result) == FIELD_FACT_KEYS
    return result


def redaction_facts(
    fields: list[dict],
    *,
    registered_env_names: list[str] | None = None,
    env_keys: list[str] | None = None,
) -> dict:
    result = {
        "fields": list(fields),
        "registered_env_names": list(registered_env_names or []),
        "env_keys": list(env_keys or []),
    }
    assert tuple(result) == REDACTION_FACT_KEYS
    return result


def allowed_actor(kind: str, from_: str, to: str) -> str:
    key = "mcp" if kind in ("plugin", "skill") else kind
    return TRANSITIONS.get((key, from_), {}).get(to, "none")


def resolves_mirror(kind: str, state: str) -> bool:
    return state in RESOLVED_STATES or (kind in ("plugin", "skill") and state == "failed")


def discovery_mirror(f: dict) -> dict:
    empty = {"decision": "", "code": 0, "connectors": [], "count": 0}
    if not f["available"]:
        return dict(empty, decision="unavailable", code=_ERROR_CONNECTORS_UNAVAILABLE)
    if any(
        row["connection_status"] is not None
        and row["connection_status"] not in CONNECTION_STATUSES
        for row in f["rows"]
    ):
        return dict(empty, decision="invalid_response", code=_ERROR_REQUEST_FAILED)
    filter_set = set(f["requested"])
    rows = [row for row in f["rows"] if not filter_set or row["connector"] in filter_set]
    rows = sorted(rows, key=lambda row: row["connector"])
    deduped: list[dict] = []
    for row in rows:
        if deduped and deduped[-1]["connector"] == row["connector"]:
            continue
        deduped.append(row)
    connectors: list[dict] = []
    for row in deduped:
        if row["connection_status"] is not None:
            status = row["connection_status"]
        elif row["connected"]:
            status = "active"
        else:
            status = "unbound"
        connected = row["enabled"] and status == "active"
        disabled = set(row["gateway_disabled_tools"])
        tools = sorted({tool for tool in row["tools"] if tool not in disabled})
        reason = row["status_reason"] if status in ("failed", "expired", "revoked") else None
        connectors.append({
            "connector": row["connector"],
            "enabled": row["enabled"],
            "credential_status": status,
            "connected": connected,
            "available_tools": tools,
            "status_reason": reason,
        })
    return {"decision": "ok", "code": 0, "connectors": connectors, "count": len(connectors)}


def transition_mirror(f: dict) -> dict:
    actor = allowed_actor(f["kind"], f["from"], f["to"])
    all_resolved = bool(f["targets"]) and all(
        resolves_mirror(target["kind"], target["state"]) for target in f["targets"]
    )
    if all_resolved:
        settle = "all_resolved"
    elif f["deadline_reached"]:
        settle = "deadline"
    else:
        settle = "none"
    return {
        "allowed_actor": actor,
        "permitted": actor != "none" and actor == f["actor"],
        "from_resolved": resolves_mirror(f["kind"], f["from"]),
        "to_resolved": resolves_mirror(f["kind"], f["to"]),
        "all_resolved": all_resolved,
        "settle": settle,
    }


def frame_mirror(f: dict) -> dict:
    def ignored(reason: str) -> dict:
        return {"decision": "ignored", "reason": reason, "effective_seq": f["current_seq"]}

    def refused(reason: str) -> dict:
        return {"decision": "refused", "reason": reason, "effective_seq": f["current_seq"]}

    action = f["action"]
    if action == "request":
        if (
            not f["has_op_id"]
            or not f["has_tool_call_id"]
            or f["deadline_at"] == 0
            or (f["target_count"] == 0 and not f["has_display"])
        ):
            return refused("missing_fields")
        return {"decision": "accepted", "reason": "ok", "effective_seq": f["frame_seq"]}
    if action in ("update", "status"):
        if f["settled"]:
            return ignored("settled")
        if f["frame_op_id"] != f["current_op_id"]:
            return ignored("foreign_operation")
        if f["frame_seq"] <= f["current_seq"]:
            return ignored("stale_frame")
        return {"decision": "accepted", "reason": "ok", "effective_seq": f["frame_seq"]}
    if action == "respond":
        if f["settled"]:
            return refused("settled")
        if f["frame_op_id"] != f["current_op_id"]:
            return refused("foreign_operation")
        return {"decision": "accepted", "reason": "ok", "effective_seq": f["current_seq"]}
    return refused("unknown_action")


def ownership_mirror(f: dict) -> dict:
    def refuse(reason: str, code: int) -> dict:
        return {"decision": "refused", "reason": reason, "code": code, "bound_profile_key": ""}

    if not f["connectors_available"]:
        return refuse("unavailable", _ERROR_CONNECTORS_UNAVAILABLE)
    if f["compute_host"]:
        return refuse("unsupported_runtime", _ERROR_UNSUPPORTED_RUNTIME)
    if f["owner_finalized"] or f["caller_session_id"] != f["owner_session_id"]:
        return refuse("not_owner", _ERROR_NOT_OWNER)
    if not f["origin_matches"]:
        return refuse("not_owner", _ERROR_NOT_OWNER)
    caller = f["caller_profile_key"]
    if caller is None:
        return refuse("unbound_profile", _ERROR_NOT_OWNER)
    if caller != f["owner_profile_key"]:
        return refuse("foreign_profile", _ERROR_NOT_OWNER)
    return {
        "decision": "bound",
        "reason": "ok",
        "code": 0,
        "bound_profile_key": caller,
    }


def name_mirror(f: dict) -> dict:
    classified: list[dict] = []
    for name in f["names"]:
        parts = name.split("__", 2)
        valid = len(parts) == 3 and parts[0] == "connectors" and bool(parts[1]) and bool(parts[2])
        classified.append({
            "name": name,
            "is_connector": name.startswith(CONNECTOR_NAME_PREFIX),
            "parsed_connector": parts[1] if valid else "",
            "parsed_tool": parts[2] if valid else "",
            "valid": valid,
        })
    vendor_prefix = f"{f['connector'].upper()}_"
    tool = f["tool"]
    stripped = tool[len(vendor_prefix):] if tool.startswith(vendor_prefix) else tool
    return {
        "classified": classified,
        "formatted": f"{CONNECTOR_NAME_PREFIX}{f['connector']}__{stripped}",
        "vendor_candidates": [f"{vendor_prefix}{tool}", tool],
        "batch_sentinel": CONNECTOR_BATCH_SENTINEL,
    }


def is_env_setting_key_mirror(key: str, registered: set[str]) -> bool:
    if "." in key:
        return False
    return bool(_ENV_SHAPE_RE.match(key)) or key.upper() in registered


def redaction_mirror(f: dict) -> dict:
    decisions: list[dict] = []
    for field in f["fields"]:
        if field["is_bool"]:
            action = "kept"
        elif field["has_secret_keyword"] or field["key"].lower() in _REDACTED_KEYS:
            action = "redacted"
        elif field["key"] == _CONNECT_URL_KEY:
            action = "kept_url"
        else:
            action = "kept"
        decisions.append({"key": field["key"], "action": action})
    registered = {name.upper() for name in f["registered_env_names"]}
    env_settings = [key for key in f["env_keys"] if is_env_setting_key_mirror(key, registered)]
    return {"decisions": decisions, "env_settings": env_settings}


# --------------------------------------------------------------------------- #
# Recorded cases
# --------------------------------------------------------------------------- #

def _discovery_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = discovery_mirror(f)
        assert tuple(expected) == DISCOVERY_FIELDS, name
        for row in expected["connectors"]:
            assert tuple(row) == PROJECTION_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    add("all_rows_projected", discovery_facts([
        connector_row("gmail", connection_status="active", tools=["send_mail", "read"],
                      gateway_disabled_tools=["read"]),
        connector_row("notion", connection_status="pending"),
        connector_row("linear", connection_status="expired", status_reason="token expired"),
    ]))
    add("slug_filter_and_sort", discovery_facts([
        connector_row("zebra", connection_status="active"),
        connector_row("gmail", connection_status="active"),
        connector_row("notion", connection_status="active"),
    ], requested=["notion", "gmail"]))
    add("unbound_account", discovery_facts([
        connector_row("gmail", connected=False, connection_status=None)
    ]))
    add("connected_without_status_defaults_active", discovery_facts([
        connector_row("gmail", connected=True, connection_status=None)
    ]))
    add("disabled_connector_is_not_connected", discovery_facts([
        connector_row("gmail", enabled=False, connection_status="active")
    ]))
    add("surface_gate_closed", discovery_facts([
        connector_row("gmail", connection_status="active")
    ], available=False))
    add("unknown_status_refused", discovery_facts([
        connector_row("gmail", connection_status="bogus")
    ]))
    add("reason_only_on_unhealthy", discovery_facts([
        connector_row("gmail", connection_status="active", status_reason="stale note"),
        connector_row("notion", connection_status="failed", status_reason="vendor 500"),
    ]))
    return recorded


def _transition_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = transition_mirror(f)
        assert tuple(expected) == TRANSITION_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    add("user_skips_pending", transition_facts("connector", "pending", "skipped", "user"))
    add("user_cannot_witness_connected", transition_facts(
        "connector", "initiated", "connected", "user"))
    add("clock_expires_link", transition_facts("connector", "initiated", "expired", "clock"))
    add("user_retries_failed_connector", transition_facts("connector", "failed", "initiated", "user"))
    add("unknown_edge_refused", transition_facts("connector", "pending", "connected", "user"))
    add("plugin_failed_row_resolves", transition_facts(
        "plugin", "failed", "skipped", "user",
        targets=[target_fact("demo", "plugin", "failed")]))
    add("mcp_failed_not_resolved", transition_facts(
        "mcp", "failed", "skipped", "user",
        targets=[target_fact("linear", "mcp", "failed")]))
    add("all_resolved_settles", transition_facts(
        "connector", "initiated", "connected", "backend_watcher",
        targets=[target_fact("gmail", "connector", "connected"),
                 target_fact("notion", "connector", "skipped")]))
    add("deadline_settles", transition_facts(
        "connector", "pending", "initiated", "backend_watcher",
        deadline_reached=True,
        targets=[target_fact("gmail", "connector", "pending")]))
    return recorded


def _frame_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = frame_mirror(f)
        assert tuple(expected) == FRAME_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    add("request_valid", frame_facts("request", frame_op_id="op-one", frame_seq=1))
    add("request_missing_op_id", frame_facts("request", has_op_id=False))
    add("request_no_targets_no_display", frame_facts("request", target_count=0))
    add("display_request_valid", frame_facts("request", target_count=0, has_display=True))
    add("update_newer_seq", frame_facts(
        "update", current_seq=4, frame_op_id="op-one", frame_seq=5))
    add("update_foreign_op_ignored", frame_facts(
        "update", current_seq=4, frame_op_id="op-two", frame_seq=9))
    add("update_stale_seq_ignored", frame_facts(
        "update", current_seq=4, frame_op_id="op-one", frame_seq=3))
    add("update_after_settled_ignored", frame_facts(
        "update", current_seq=4, frame_op_id="op-one", frame_seq=9, settled=True))
    add("respond_foreign_op_refused", frame_facts(
        "respond", current_seq=4, frame_op_id="op-two"))
    add("respond_open_op", frame_facts("respond", current_seq=4, frame_op_id="op-one"))
    add("unknown_action", frame_facts("wake"))
    return recorded


def _ownership_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = ownership_mirror(f)
        assert tuple(expected) == OWNERSHIP_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    add("same_session_same_profile_bound", ownership_facts())
    add("surface_gate_closed", ownership_facts(connectors_available=False))
    add("compute_host_refused", ownership_facts(compute_host=True))
    add("finalized_owner_refused", ownership_facts(owner_finalized=True))
    add("different_session_refused", ownership_facts(caller_session_id="s2"))
    add("origin_changed_refused", ownership_facts(origin_matches=False))
    add("unbound_profile_refused", ownership_facts(caller_profile_key=None))
    add("foreign_profile_refused", ownership_facts(caller_profile_key="home-two"))
    return recorded


def _names_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = name_mirror(f)
        assert tuple(expected) == NAME_FIELDS, name
        for row in expected["classified"]:
            assert tuple(row) == NAME_CLASS_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    add("parse_simple", name_facts(["connectors__gmail__send_mail"]))
    add("parse_internal_underscores", name_facts(["connectors__gmail__send__mail"]))
    add("batch_sentinel_not_callable", name_facts([CONNECTOR_BATCH_SENTINEL]))
    add("foreign_tool_name", name_facts(["execute_code"]))
    add("format_strips_vendor_prefix", name_facts([], tool="GMAIL_SEND_MAIL"))
    add("format_keeps_unprefixed_tool", name_facts([], tool="send_mail"))
    add("malformed_two_parts", name_facts(["connectors__gmail"]))
    add("empty_names", name_facts([]))
    return recorded


def _redaction_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = redaction_mirror(f)
        assert tuple(expected) == REDACTION_FIELDS, name
        for row in expected["decisions"]:
            assert tuple(row) == FIELD_DECISION_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    add("secret_keyword_masked", redaction_facts([
        field_fact("access_token", has_secret_keyword=True),
        field_fact("api_key", has_secret_keyword=True),
    ]))
    add("auth_header_masked", redaction_facts([
        field_fact("Authorization"), field_fact("set-cookie"), field_fact("credentials"),
    ]))
    add("connect_url_kept", redaction_facts([field_fact("connect_url")]))
    add("bool_kept", redaction_facts([
        field_fact("connected", is_bool=True, has_secret_keyword=True)
    ]))
    add("ordinary_key_kept", redaction_facts([
        field_fact("description"), field_fact("connector"),
    ]))
    add("no_secret_keyword_kept", redaction_facts([field_fact("api_key")]))
    add("env_shape_projection", redaction_facts([], env_keys=[
        "TELEGRAM_GROUP_ALLOWED_USERS", "my_flag", "tools.connectors", "discord_home_channel",
    ], registered_env_names=["DISCORD_HOME_CHANNEL"]))
    add("no_fields_no_env", redaction_facts([]))
    return recorded


def build() -> dict:
    return {
        "schema": {
            "module": MODULE,
            "connector_name_prefix": CONNECTOR_NAME_PREFIX,
            "connector_batch_sentinel": CONNECTOR_BATCH_SENTINEL,
            "connector_name_pattern": CONNECTOR_NAME_PATTERN,
            "alias_pattern": ALIAS_PATTERN,
            "env_shape_pattern": ENV_SHAPE_PATTERN,
            "target_states": list(TARGET_STATE.values()),
            "resolved_states": list(RESOLVED_STATES),
            "kinds": list(KINDS),
            "actors": list(ACTOR.values()),
            "settle_reasons": list(SETTLE_REASON.values()),
            "connector_actions": list(CONNECTOR_ACTIONS),
            "mcp_actions": list(MCP_ACTIONS),
            "connection_statuses": list(CONNECTION_STATUSES),
            "connector_return_targets": list(CONNECTOR_RETURN_TARGETS),
            "connector_initiators": list(CONNECTOR_INITIATORS),
            "redact_exact_keys": list(REDACT_EXACT_KEYS),
            "connector_rpc_methods": list(CONNECTOR_RPC_METHODS),
            "account_creates_guest": dict(ACCOUNT_CREATES_GUEST),
            "reissue_reasons": list(REISSUE_REASONS),
            "error_reasons": dict(ERROR_REASONS),
            "execute_error_codes": {k: list(v) for k, v in EXECUTE_ERROR_CODES.items()},
            "operation_deadline_seconds": OPERATION_DEADLINE_SECONDS,
            "watch_interval_seconds": WATCH_INTERVAL_SECONDS,
            "max_calls_per_dispatch": MAX_CALLS_PER_DISPATCH,
            "false_strings": list(FALSE_STRINGS),
            "error_codes": {
                "invalid_params": ERROR_INVALID_PARAMS,
                "not_owner": _ERROR_NOT_OWNER,
                "invalid_answer": ERROR_INVALID_ANSWER,
                "unknown_operation": ERROR_UNKNOWN_OPERATION,
                "connectors_unavailable": _ERROR_CONNECTORS_UNAVAILABLE,
                "unsupported_runtime": _ERROR_UNSUPPORTED_RUNTIME,
                "request_failed": _ERROR_REQUEST_FAILED,
            },
            "fact_keys": {
                "discovery": list(DISCOVERY_FACT_KEYS),
                "transition": list(TRANSITION_FACT_KEYS),
                "frame": list(FRAME_FACT_KEYS),
                "ownership": list(OWNERSHIP_FACT_KEYS),
                "name": list(NAME_FACT_KEYS),
                "redaction": list(REDACTION_FACT_KEYS),
            },
            "verdict_fields": {
                "discovery": list(DISCOVERY_FIELDS),
                "projection": list(PROJECTION_FIELDS),
                "transition": list(TRANSITION_FIELDS),
                "frame": list(FRAME_FIELDS),
                "ownership": list(OWNERSHIP_FIELDS),
                "name": list(NAME_FIELDS),
                "redaction": list(REDACTION_FIELDS),
            },
            "note": (
                "Pure decisions; injected facts only, no env/clock/fs/store/socket. "
                "No value is ever carried."
            ),
        },
        "discovery_cases": _discovery_cases(),
        "transition_cases": _transition_cases(),
        "frame_cases": _frame_cases(),
        "ownership_cases": _ownership_cases(),
        "name_cases": _names_cases(),
        "redaction_cases": _redaction_cases(),
    }


def main() -> None:
    doc = build()
    OUT.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    count = sum(len(doc[key]) for key in (
        "discovery_cases", "transition_cases", "frame_cases",
        "ownership_cases", "name_cases", "redaction_cases"
    ))
    print(f"wrote {OUT} ({count} cases)")


if __name__ == "__main__":
    main()
