"""Record deterministic gateway control-socket decisions from PINNED Python wire shapes.

The Rust port (`rust/hermes_backend/src/gateway_control.rs`) is a pure decision layer over
injected facts. This generator never imports a gateway service: it reads the real shapes with
``ast``, asserts every constant/key set the port relies on, then computes the expected reply with
a small Python MIRROR of the same decisions. Drift in either the real source or the mirror fails
generation loudly; `migration/test_gateway_control_parity.py` re-runs it as a freshness guard.

Sources asserted (all read-only):
  * ``gateway/control_socket.py`` — envelope, dispatch, identify/status payloads, `_session_ticket`
  * ``gateway/control_dispatch.py`` — scheduling is not authorization
  * ``gateway/control_resolve.py`` — strict resolve envelope + credential-free result
  * ``gateway/status.py`` — runtime status shape
  * ``gateway/runtime_bootstrap.py`` — TTL, served profiles, scopes, purpose capabilities
  * ``hermes_cli/gateway_runtime.py`` — GatewayEndpoint fields
  * ``gateway/session_identity.py`` — the structured login subject
  * ``apps/desktop/electron/local-gateway.ts`` — the Desktop request/reply and ticketScope()

Run with the pinned test python:
  <test python> migration/gen_gateway_control_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_control.json"

CONTROL_PROTOCOL_VERSION = 1
RESOLVE_PROTOCOL = 1
MAX_ID_CHARS = 128
MAX_HOME_CHARS = 4096
MAX_SUBJECT_CHARS = 256
ENVELOPE_KEYS = ("protocol", "verb", "id", "params")
DEFAULT_HANDLERS = ("identify", "status")
CONTROL_VERBS = ("identify", "resolve-profile", "session-ticket", "status")
TICKET_TTL_SECONDS = 30
TICKET_PURPOSES = ("interactive", "native-http", "native-profile-create", "native-profile-registry")
STORE_PURPOSES = TICKET_PURPOSES + ("exposure", "worker-adoption")
GATEWAY_WS_PROTOCOL = "hermes-gateway-v1"
GATEWAY_WS_TICKET_PREFIX = "hermes-gateway-ticket."
AUTH_SUBJECT_PREFIX = "auth:v1:"
_MISSING = object()

# --------------------------------------------------------------------------- source asserts ----


def _source(path: str) -> tuple[str, ast.Module]:
    text = (_REPO / path).read_text(encoding="utf-8")
    return text, ast.parse(text, filename=path)


def _literal(node: ast.AST) -> Any:
    """Safe recursive literal reader: bounded constructors/math, never eval()."""
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and len(node.args) == 1
        and not node.keywords
    ):
        constructor = {"frozenset": frozenset, "set": set, "tuple": tuple, "list": list}[
            node.func.id
        ]
        return constructor(_literal(node.args[0]))
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mult):
        return _literal(node.left) * _literal(node.right)
    if isinstance(node, ast.Dict):
        return {_literal(key): _literal(value) for key, value in zip(node.keys, node.values)}
    if isinstance(node, ast.Set):
        return {_literal(element) for element in node.elts}
    if isinstance(node, (ast.Tuple, ast.List)):
        values = [_literal(element) for element in node.elts]
        return tuple(values) if isinstance(node, ast.Tuple) else values
    return ast.literal_eval(node)


def _const(tree: ast.Module, name: str) -> Any:
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id == name for target in node.targets
        ):
            return _literal(node.value)
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and any(
            isinstance(child, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == name for t in child.targets)
            for child in node.body
        ):
            child = next(
                child
                for child in node.body
                if isinstance(child, ast.Assign)
                and any(isinstance(t, ast.Name) and t.id == name for t in child.targets)
            )
            return _literal(child.value)
    raise AssertionError(f"{name} not assigned at module level")


def _function(tree: ast.Module, name: str) -> ast.FunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"function {name} not found")


def _class(tree: ast.Module, name: str) -> ast.ClassDef:
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == name:
            return node
    raise AssertionError(f"class {name} not found")


def _segment(text: str, node: ast.AST) -> str:
    return ast.get_source_segment(text, node) or ""


def assert_source_shapes() -> None:
    """Fail here — not in a later Rust test — when a pinned source shape changes."""
    socket_text, socket_tree = _source("gateway/control_socket.py")
    assert _const(socket_tree, "CONTROL_PROTOCOL_VERSION") == CONTROL_PROTOCOL_VERSION
    assert _const(socket_tree, "_SOCKET_FILENAME") == "gateway.sock"
    assert _const(socket_tree, "_POINTER_FILENAME") == "gateway.sock.path"
    assert _const(socket_tree, "_MAX_REQUEST_BYTES") == 64 * 1024
    assert _const(socket_tree, "_MAX_RESPONSE_BYTES") == 512 * 1024

    handle = _segment(socket_text, _function(socket_tree, "handle_request_line"))
    for needle in (
        'request.get("id"), request.get("verb")',
        'f"unknown verb: {verb!r}"',
        "sorted(self._handlers)",
        '"protocol"',
        '"response_too_large"',
        'response["id"] = request_id',
    ):
        assert needle in handle, needle

    ticket_line = _segment(socket_text, _function(socket_tree, "_session_ticket"))
    for needle in (
        "authenticated runtime bootstrap unavailable",
        "invalid bootstrap envelope",
        "invalid bootstrap parameters",
        "stale runtime instance",
        "invalid bootstrap subject",
        '"restart_wait", "refuse"',
        '"expires_in_seconds": 30',
        '"runtime_protocol": 1',
        '"profile_id", "instance_id", "purpose"',
    ):
        assert needle in ticket_line, needle

    identify = _segment(socket_text, _function(socket_tree, "build_identify_payload"))
    for needle in ('"protocol"', '"kind"', '"pid"', '"start_time"', '"hermes_home"',
                   '"profile"', '"supervisor"', '"launch_supervisor"', '"served_profiles"'):
        assert needle in identify, needle
    status = _segment(socket_text, _function(socket_tree, "build_status_payload"))
    for needle in ('"protocol"', '"answered_at"', '"answering_pid"'):
        assert needle in status, needle

    dispatch_text, dispatch_tree = _source("gateway/control_dispatch.py")
    dispatch_fn = _segment(
        dispatch_text, _function(dispatch_tree, "dispatch")
    )
    assert "request.get('verb') == 'hosted-producer'" in dispatch_fn
    assert "Scheduling is not authorization" in dispatch_fn

    resolve_text, resolve_tree = _source("gateway/control_resolve.py")
    assert _const(resolve_tree, "RESOLVE_VERB") == "resolve-profile"
    assert _const(resolve_tree, "RESOLVE_PROTOCOL") == RESOLVE_PROTOCOL
    assert set(_const(resolve_tree, "_ENVELOPE_KEYS")) == set(ENVELOPE_KEYS)
    assert _const(resolve_tree, "_MAX_HOME_CHARS") == MAX_HOME_CHARS
    assert _const(resolve_tree, "_MAX_ID_CHARS") == MAX_ID_CHARS
    requested = _segment(resolve_text, _function(resolve_tree, "_requested_home"))
    for needle in ("invalid resolve envelope", "invalid resolve parameters",
                   '"id" in request', 'set(params) != {"home"}', "_plain_spelling(home)"):
        assert needle in requested, needle
    resolver = _segment(resolve_text, _function(resolve_tree, "resolve_profile"))
    for needle in ('"resolve_protocol"', '"state"', '"reason_code"', '"detail"',
                   '"attachable"', '"update_fenced"', '"control"', '"message"',
                   '"endpoint"', '"install_code_sha"', 'sorted(verdict.endpoint.capabilities)',
                   '"ticket_protocol_prefix"'):
        assert needle in resolver, needle

    status_text, status_tree = _source("gateway/status.py")
    pid_record = _segment(status_text, _function(status_tree, "_build_runtime_status_record"))
    for needle in ('"gateway_state"', '"exit_reason"', '"active_agents"', '"platforms"',
                   '"session_store"', '"updated_at"'):
        assert needle in pid_record, needle

    _, bootstrap_tree = _source("gateway/runtime_bootstrap.py")
    assert _const(_class(bootstrap_tree, "TicketStore"), "TTL_SECONDS") == TICKET_TTL_SECONDS
    assert set(_const(bootstrap_tree, "_SCOPES")) == {"profile", "host"}
    purposes = _const(bootstrap_tree, "_PURPOSE_CAPABILITIES")
    assert set(purposes) == set(STORE_PURPOSES), purposes
    assert purposes["interactive"] == frozenset({
        "session:create", "session:read", "session:submit",
        "session:control", "session:approve", "session:respond",
    })

    _, runtime_tree = _source("hermes_cli/gateway_runtime.py")
    endpoint = _class(runtime_tree, "GatewayEndpoint")
    fields = [
        node.target.id
        for node in endpoint.body
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name)
    ]
    assert fields == [
        "profile_id", "instance_id", "authority_epoch", "runtime_protocol",
        "api_origin", "supervisor", "capabilities", "control_home", "code_sha",
    ], fields

    identity_text, identity_tree = _source("gateway/session_identity.py")
    assert _const(identity_tree, "AUTH_SUBJECT_PREFIX") == AUTH_SUBJECT_PREFIX
    subject_parse = _segment(
        identity_text, _function(identity_tree, "parse_authenticated_subject")
    )
    assert "len(parts) == 3" in subject_parse and "all(isinstance(p, str)" in subject_parse

    _, contract_tree = _source("gateway/session_contract.py")
    assert _const(contract_tree, "CANONICAL_GATEWAY_PROTOCOL") == GATEWAY_WS_PROTOCOL
    _, client_tree = _source("hermes_cli/gateway_client.py")
    ticket_prefix = next(
        node
        for node in client_tree.body
        if isinstance(node, ast.Assign)
        and any(isinstance(t, ast.Name) and t.id == "GATEWAY_WS_TICKET_PREFIX" for t in node.targets)
    )
    assert ast.literal_eval(ticket_prefix.value) == GATEWAY_WS_TICKET_PREFIX

    ts = (_REPO / "apps/desktop/electron/local-gateway.ts").read_text(encoding="utf-8")
    for needle in (
        "purpose === 'interactive' ? { scope: 'host' } : {}",
        "verb: 'session-ticket'",
        "params: { profile_id: home, instance_id: endpoint.instance_id, purpose, ...ticketScope(purpose) }",
        "reply.protocol !== 1",
        "grant?.instance_id !== endpoint.instance_id",
        "grant?.profile_id !== home",
        "typeof grant?.ticket !== 'string'",
    ):
        assert needle in ts, needle

# --------------------------------------------------------------------------- Python mirror -----


def _echo_id(request_id: dict[str, Any]) -> Any:
    kind = request_id["kind"]
    if kind == "absent":
        return None
    if kind == "invalid":
        return request_id.get("echo")
    return request_id["value"]


def _supported(facts: dict[str, Any]) -> list[str]:
    return sorted(set(facts["supported_verbs"] or list(DEFAULT_HANDLERS)))


def _structured(subject: str) -> bool:
    if not subject.startswith(AUTH_SUBJECT_PREFIX):
        return False
    try:
        parts = json.loads(subject[len(AUTH_SUBJECT_PREFIX):])
    except ValueError:
        return False
    return isinstance(parts, list) and len(parts) == 3 and all(isinstance(p, str) for p in parts)


def _plain_absolute_home(home: str) -> bool:
    if not home or len(home) > MAX_HOME_CHARS or "\0" in home:
        return False
    drive, rest = _splitdrive(home)
    if not drive and not home.startswith(("/", "\\")):
        return False
    parts = _split_components(rest)
    return parts[0] == "" and all(part not in ("", ".", "..") for part in parts[1:])


def _splitdrive(home: str) -> tuple[str, str]:
    if len(home) >= 3 and home[1] == ":" and home[2] in ("/", "\\") and home[0].isalpha():
        return home[:2], home[2:]
    return "", home


def _split_components(rest: str) -> list[str]:
    import re

    return re.split(r"[\\/]", rest)


def _identify(facts: dict[str, Any]) -> dict[str, Any]:
    result: dict[str, Any] = {
        "protocol": CONTROL_PROTOCOL_VERSION,
        "kind": facts["kind"],
        "pid": facts["pid"],
        "start_time": facts["start_time"],
        "hermes_home": facts["hermes_home"],
        "profile": facts["profile_label"],
        "supervisor": facts["supervisor"],
        "launch_supervisor": facts["launch_supervisor"],
        "code_sha": facts["code_sha"],
        "code_version": facts["code_version"],
    }
    if facts["served_profiles"]:
        result["served_profiles"] = facts["served_profiles"]
    return result


def _status(facts: dict[str, Any]) -> dict[str, Any]:
    result: dict[str, Any] = {
        "gateway_running": facts["gateway_running"],
        "gateway_state": facts["gateway_state"],
        "profile_id": facts["status_profile_id"],
        "instance_id": facts["status_instance_id"],
        "capabilities": sorted(facts["status_capabilities"]),
    }
    if facts["status_served_profiles"]:
        result["served_profiles"] = facts["status_served_profiles"]
    result.update({
        "protocol": CONTROL_PROTOCOL_VERSION,
        "answered_at": facts["answered_at"],
        "answering_pid": facts["answering_pid"],
    })
    return result


def _resolve(facts: dict[str, Any]) -> tuple[dict[str, Any] | None, tuple[str, str] | None]:
    rid = facts["request_id"]
    acceptable = rid["kind"] == "int" or (
        rid["kind"] == "text" and len(rid["value"]) <= MAX_ID_CHARS
    )
    if (
        not set(facts["envelope_keys"]) <= set(ENVELOPE_KEYS)
        or not facts["protocol_is_strict_int"]
        or not facts["protocol_is_one"]
        or not acceptable
    ):
        return None, ("invalid_resolve_envelope", "PermissionError: invalid resolve envelope")
    if set(facts["params_keys"]) != {"home"} or not _plain_absolute_home(facts["requested_home"]):
        return None, ("invalid_resolve_parameters", "PermissionError: invalid resolve parameters")

    endpoint: dict[str, Any] | None = None
    if facts["endpoint_present"]:
        endpoint = {
            "profile_id": facts["endpoint_profile_id"],
            "instance_id": facts["endpoint_instance_id"],
            "authority_epoch": facts["endpoint_authority_epoch"],
            "runtime_protocol": facts["endpoint_runtime_protocol"],
            "api_origin": facts["endpoint_api_origin"],
            "supervisor": facts["endpoint_supervisor"],
            "capabilities": sorted(facts["endpoint_capabilities"]),
            "control_home": facts["endpoint_control_home"],
            "code_sha": facts["endpoint_code_sha"],
            "ws_url": facts["endpoint_ws_url"],
            "ws_protocol": GATEWAY_WS_PROTOCOL,
            "ticket_protocol_prefix": GATEWAY_WS_TICKET_PREFIX,
        }
    return {
        "resolve_protocol": RESOLVE_PROTOCOL,
        "state": facts["resolve_state"],
        "reason_code": facts["resolve_reason_code"],
        "detail": facts["resolve_detail"],
        "attachable": facts["resolve_attachable"],
        "update_fenced": facts["resolve_update_fenced"],
        "control": facts["resolve_control"],
        "message": facts["resolve_message"],
        "endpoint": endpoint,
        "install_code_sha": facts["install_code_sha"],
    }, None


def _effective_scope(facts: dict[str, Any]) -> str:
    if facts["ticket_scope_present"]:
        return facts["ticket_scope"]
    return facts["ticket_scope"] or "profile"


def _ticket(facts: dict[str, Any]) -> tuple[dict[str, Any] | None, tuple[str, str] | None]:
    peer = facts["peer_subject"] or ""
    if not peer or not facts["authority_available"]:
        return None, (
            "authenticated_runtime_unavailable",
            "PermissionError: authenticated runtime bootstrap unavailable",
        )
    if not set(facts["envelope_keys"]) <= set(ENVELOPE_KEYS) or not facts["protocol_is_one"]:
        return None, ("invalid_bootstrap_envelope", "PermissionError: invalid bootstrap envelope")
    required = {"profile_id", "instance_id", "purpose"}
    allowed = required | {"scope", "subject", "restart_wait"}
    if (
        not required <= set(facts["params_keys"])
        or not set(facts["params_keys"]) <= allowed
        or facts["ticket_restart_wait"] != "refuse"
    ):
        return None, (
            "invalid_bootstrap_parameters",
            "PermissionError: invalid bootstrap parameters",
        )
    if facts["ticket_instance_id"] != facts["store_instance_id"]:
        return None, ("stale_runtime_instance", "PermissionError: stale runtime instance")
    subject = facts["ticket_subject"] or peer
    if (
        not subject
        or len(subject) > MAX_SUBJECT_CHARS
        or (not _structured(subject) and subject != peer)
    ):
        return None, ("invalid_bootstrap_subject", "PermissionError: invalid bootstrap subject")

    # The store's decision is reused, never duplicated: this mirrors its binding/capacity gates.
    served = facts["ticket_served_profiles"]
    scope = _effective_scope(facts)
    binding_ok = (
        facts["ticket_profile_id"] in served
        and facts["ticket_purpose"] in STORE_PURPOSES
        and bool(subject)
        and scope in ("profile", "host")
        and not (scope == "host" and facts["ticket_purpose"] != "interactive")
    )
    if not binding_ok or not facts["ticket_capacity_available"]:
        if not binding_ok and facts["ticket_profile_id"] not in served:
            code = "unknown_profile"
        elif not binding_ok:
            code = "mint_rejected"
        else:
            code = "mint_rejected"
        message = (
            "PermissionError: bootstrap capacity exhausted"
            if binding_ok
            else "PermissionError: bootstrap binding rejected"
        )
        return None, (code, message)
    ticket = facts["minted_ticket"]
    if not ticket:
        return None, ("ticket_not_minted", "PermissionError: ticket not minted")
    return {
        "ticket": ticket,
        "expires_in_seconds": TICKET_TTL_SECONDS,
        "instance_id": facts["store_instance_id"],
        "profile_id": facts["ticket_profile_id"],
        "runtime_protocol": CONTROL_PROTOCOL_VERSION,
    }, None


def _decide(facts: dict[str, Any]) -> tuple[dict[str, Any] | None, tuple[str, str] | None]:
    shape = facts["request_shape"]
    if shape == "not_object":
        return None, ("request_must_be_object", "ValueError: request must be a JSON object")
    if shape == "not_json":
        return None, ("request_not_json", "ValueError: request line is not JSON")
    verb = facts["verb"]
    if verb not in CONTROL_VERBS:
        if verb in _supported(facts):
            return None, (
                "deferred_verb",
                "PermissionError: authenticated private request required",
            )
        repr_text = facts["verb_repr"] or repr(verb)
        return None, ("unknown_verb", f"unknown verb: {repr_text}")
    if verb == "identify":
        return _identify(facts), None
    if verb == "status":
        return _status(facts), None
    if verb == "resolve-profile":
        return _resolve(facts)
    return _ticket(facts)


def mirror_dispatch(facts: dict[str, Any]) -> dict[str, Any]:
    result, error = _decide(facts)
    if error is None:
        reply: dict[str, Any] = {
            "ok": True,
            "protocol": CONTROL_PROTOCOL_VERSION,
            "result": result,
        }
    else:
        reply = {"ok": False, "error": error[1], "protocol": CONTROL_PROTOCOL_VERSION}
        if error[0] == "unknown_verb":
            reply["supported_verbs"] = _supported(facts)
    echoed = _echo_id(facts["request_id"])
    if echoed is not None:
        reply["id"] = echoed
    return reply

# --------------------------------------------------------------------------- cases -------------


def _base() -> dict[str, Any]:
    return {
        # envelope / routing
        "request_shape": "object",
        "request_id": {"kind": "absent"},
        "verb": "",
        "verb_repr": "",
        "protocol_is_one": True,
        "protocol_is_strict_int": True,
        "envelope_keys": ["protocol", "verb", "id", "params"],
        "params_keys": [],
        "supported_verbs": [],
        # peer / authority
        "peer_subject": None,
        "authority_available": True,
        # identify
        "kind": "hermes-gateway",
        "pid": 4321,
        "start_time": 1700000000.0,
        "hermes_home": "/homes/default",
        "profile_label": "default",
        "supervisor": "desktop",
        "launch_supervisor": "desktop",
        "code_sha": "abc123",
        "code_version": "1.2.3",
        "served_profiles": [],
        # status
        "gateway_running": True,
        "gateway_state": "running",
        "status_profile_id": "/homes/default",
        "status_instance_id": "i-1",
        "status_capabilities": [],
        "answered_at": 1700000001.5,
        "answering_pid": 4321,
        "status_served_profiles": [],
        # resolve
        "requested_home": "/homes/default",
        "resolve_state": "ready",
        "resolve_reason_code": None,
        "resolve_detail": None,
        "resolve_attachable": True,
        "resolve_update_fenced": False,
        "resolve_control": "self",
        "resolve_message": None,
        "install_code_sha": "abc123",
        "endpoint_present": False,
        "endpoint_profile_id": "/homes/default",
        "endpoint_instance_id": "i-1",
        "endpoint_authority_epoch": 7,
        "endpoint_runtime_protocol": 1,
        "endpoint_api_origin": "http://127.0.0.1:8642",
        "endpoint_supervisor": "desktop",
        "endpoint_capabilities": [],
        "endpoint_control_home": None,
        "endpoint_code_sha": "abc123",
        "endpoint_ws_url": "ws://127.0.0.1:8642/ws",
        # ticket
        "ticket_profile_id": "/homes/alice",
        "ticket_instance_id": "i-1",
        "ticket_purpose": "interactive",
        "ticket_scope": "profile",
        "ticket_scope_present": False,
        "ticket_subject": "",
        "ticket_subject_is_structured": False,
        "ticket_restart_wait": "refuse",
        "store_instance_id": "i-1",
        "ticket_served_profiles": ["/homes/default", "/homes/alice"],
        "ticket_capacity_available": True,
        "minted_ticket": "tk-minted",
    }


def _case(name: str, kind: str, **changes: Any) -> dict[str, Any]:
    facts = _base()
    facts.update(changes)
    return {"kind": kind, "name": name, "facts": facts, "expected": mirror_dispatch(facts)}


def build_cases() -> list[dict[str, Any]]:
    assert_source_shapes()
    cases: list[dict[str, Any]] = []

    # routing / error shapes (6)
    cases.append(_case(
        "rt_unknown_verb", "routing", verb="bogus", verb_repr="'bogus'",
        request_id={"kind": "int", "value": 1},
    ))
    cases.append(_case(
        "rt_non_string_verb", "routing", verb="7", verb_repr="7",
        request_id={"kind": "absent"},
    ))
    cases.append(_case(
        "rt_request_not_object", "routing", request_shape="not_object",
    ))
    cases.append(_case(
        "rt_request_not_json", "routing", request_shape="not_json",
    ))
    cases.append(_case(
        "rt_invalid_id_echo", "routing", verb="bogus", verb_repr="'bogus'",
        request_id={"kind": "invalid", "echo": True},
    ))
    cases.append(_case(
        "rt_deferred_verb", "routing", verb="pause-for-update", verb_repr="'pause-for-update'",
        supported_verbs=["status", "identify", "pause-for-update"],
    ))

    # identify / status payloads (4)
    cases.append(_case(
        "id_full", "identify", verb="identify", served_profiles=["default", "alice"],
        request_id={"kind": "int", "value": 1},
    ))
    cases.append(_case(
        "id_unlabeled", "identify", verb="identify", profile_label=None,
        code_sha=None, code_version=None, request_id={"kind": "text", "value": "req-1"},
    ))
    cases.append(_case(
        "st_running", "status", verb="status",
        status_capabilities=["session-authority-v1", "http-owner"],
        status_served_profiles=["default", "alice"],
    ))
    cases.append(_case(
        "st_stopped", "status", verb="status", gateway_running=False,
        gateway_state="stopped", status_capabilities=[],
    ))

    # resolve-profile (7)
    resolve_facts = dict(
        verb="resolve-profile",
        params_keys=["home"],
        endpoint_present=True,
        endpoint_capabilities=["session-authority-v1", "http-owner"],
        request_id={"kind": "int", "value": 3},
    )
    cases.append(_case("rs_self_ok", "resolve", **resolve_facts))
    cases.append(_case(
        "rs_host_profile_mismatch", "resolve", **{
            **resolve_facts,
            "requested_home": "/homes/ghost",
            "resolve_state": "inaccessible",
            "resolve_reason_code": "profile_mismatch",
            "resolve_detail": None,
            "resolve_attachable": False,
            "resolve_control": "host",
            "resolve_message": "gateway inaccessible: profile_mismatch",
            "endpoint_present": False,
        },
    ))
    cases.append(_case(
        "rs_invalid_envelope_extra_key", "resolve", **{
            **resolve_facts,
            "envelope_keys": ["protocol", "verb", "id", "params", "extra"],
        },
    ))
    cases.append(_case(
        "rs_invalid_envelope_bool_protocol", "resolve", **{
            **resolve_facts, "protocol_is_strict_int": False,
        },
    ))
    cases.append(_case(
        "rs_invalid_envelope_id", "resolve", **{
            **resolve_facts, "request_id": {"kind": "invalid", "echo": ["bad"]},
        },
    ))
    cases.append(_case(
        "rs_invalid_params_extra", "resolve", **{
            **resolve_facts, "params_keys": ["home", "profile"],
        },
    ))
    cases.append(_case(
        "rs_invalid_home_spelling", "resolve", **{
            **resolve_facts, "requested_home": "/homes/../etc",
        },
    ))

    ticket_facts = dict(
        verb="session-ticket",
        params_keys=["profile_id", "instance_id", "purpose"],
        peer_subject="uid:501",
        ticket_subject="uid:501",
        request_id={"kind": "int", "value": 1},
    )
    cases.append(_case("tk_profile_ok", "ticket", **ticket_facts))
    cases.append(_case(
        "tk_no_peer", "ticket", **{
            **ticket_facts, "peer_subject": None, "ticket_subject": "",
        },
    ))
    cases.append(_case(
        "tk_no_authority", "ticket", **{
            **ticket_facts, "authority_available": False,
        },
    ))
    cases.append(_case(
        "tk_invalid_envelope", "ticket", **{
            **ticket_facts, "protocol_is_one": False,
        },
    ))
    cases.append(_case(
        "tk_missing_purpose", "ticket", **{
            **ticket_facts, "params_keys": ["profile_id", "instance_id"],
        },
    ))
    cases.append(_case(
        "tk_bad_param_name", "ticket", **{
            **ticket_facts,
            "params_keys": ["profile_id", "instance_id", "purpose", "grant"],
        },
    ))
    cases.append(_case(
        "tk_restart_wait_bad", "ticket", **{
            **ticket_facts, "ticket_restart_wait": "allow",
        },
    ))
    cases.append(_case(
        "tk_stale_instance", "ticket", **{
            **ticket_facts, "ticket_instance_id": "i-0",
        },
    ))
    cases.append(_case(
        "tk_invalid_subject", "ticket", **{
            **ticket_facts, "ticket_subject": "x" * (MAX_SUBJECT_CHARS + 1),
        },
    ))
    cases.append(_case(
        "tk_forwarded_bare_label", "ticket", **{
            **ticket_facts, "ticket_subject": "admin",
        },
    ))
    cases.append(_case(
        "tk_forwarded_structured", "ticket", **{
            **ticket_facts,
            "params_keys": ["profile_id", "instance_id", "purpose", "subject"],
            "ticket_subject": 'auth:v1:["github","","user-1"]',
            "ticket_subject_is_structured": True,
        },
    ))
    cases.append(_case(
        "tk_unknown_profile", "ticket", **{
            **ticket_facts, "ticket_profile_id": "/homes/ghost",
        },
    ))
    cases.append(_case(
        "tk_capacity_exhausted", "ticket", **{
            **ticket_facts, "ticket_capacity_available": False,
        },
    ))
    cases.append(_case(
        "tk_host_scope_interactive", "ticket", **{
            **ticket_facts,
            "params_keys": ["profile_id", "instance_id", "purpose", "scope"],
            "ticket_scope": "host",
            "ticket_scope_present": True,
        },
    ))
    cases.append(_case(
        "tk_host_scope_non_interactive", "ticket", **{
            **ticket_facts,
            "params_keys": ["profile_id", "instance_id", "purpose", "scope"],
            "ticket_purpose": "native-http",
            "ticket_scope": "host",
            "ticket_scope_present": True,
        },
    ))
    cases.append(_case(
        "tk_no_minted_ticket", "ticket", **{
            **ticket_facts, "minted_ticket": None,
        },
    ))

    assert len(cases) == 33, len(cases)
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names), names
    return cases


def main() -> None:
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
