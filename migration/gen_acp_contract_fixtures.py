"""Record the Agent Client Protocol (ACP) wire surface acp_adapter serves.

Reads the pinned ``agent-client-protocol`` package (PROTOCOL_VERSION, method
table, Pydantic schema models) and the first-party ``acp_adapter`` sources;
constructs the response skeletons exactly as ``acp_adapter/server.py`` builds
them, serialized the way the pinned transport serializes them (responses:
``by_alias``/``exclude_none``/``exclude_unset`` — ``connection._run_request``;
notifications: ``by_alias``/``exclude_none``/``exclude_defaults`` —
``acp.utils.serialize_params``).

Contract ONLY — no server, no transports, no session state. Deterministic
only: ``acp_adapter.auth.detect_provider`` is patched off (credentials are
environment-dependent) and runtime values (session ids, agent version, live
model inventories) are recorded as sentinels listed in ``meta.gaps``. Writes
``migration/fixtures/acp_contract.json``.

Run with the pinned test python:
  <test python> migration/gen_acp_contract_fixtures.py
"""

from __future__ import annotations

import ast
import importlib.metadata
import json
import re
import sys
import typing
from pathlib import Path
from typing import Any

import pydantic

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "acp_contract.json"

# Sentinel values for runtime-dependent fields; every use is listed in meta.gaps.
SESSION_ID = "<acp-session-id>"
AGENT_VERSION = "<hermes-version>"
PROVIDER = "<provider>"
CURRENT_MODEL = "<current-model>"
TEXT = "<text>"

# acp_adapter/entry.py runs the server with use_unstable_protocol=True, so the
# unstable routes are live for Hermes; a router built with False exposes which
# pinned methods carry the unstable flag.
STABLE_ROUTER_PROTOCOL = False

# Pinned acp routing: wire method -> handler attribute, exactly as the pinned
# acp.agent.router / acp.client.router wire them. The route-existence assertion
# in _routed_methods fails if the pinned package reroutes a method.
AGENT_ROUTE_ATTRS: dict[str, str] = {
    "initialize": "initialize",
    "session/new": "new_session",
    "session/load": "load_session",
    "session/list": "list_sessions",
    "session/close": "close_session",
    "session/set_mode": "set_session_mode",
    "session/prompt": "prompt",
    "session/set_model": "set_session_model",
    "session/set_config_option": "set_config_option",
    "authenticate": "authenticate",
    "session/fork": "fork_session",
    "session/resume": "resume_session",
    "session/cancel": "cancel",
}
CLIENT_ROUTE_ATTRS: dict[str, str] = {
    "fs/read_text_file": "read_text_file",
    "fs/write_text_file": "write_text_file",
    "session/request_permission": "request_permission",
    "session/update": "session_update",
    "terminal/create": "create_terminal",
    "terminal/kill": "kill_terminal",
    "terminal/output": "terminal_output",
    "terminal/release": "release_terminal",
    "terminal/wait_for_exit": "wait_for_terminal_exit",
}

# Response dump (connection._run_request) vs notification dump (serialize_params).
RESP_DUMP = dict(mode="json", by_alias=True, exclude_none=True, exclude_unset=True)
NOTIF_DUMP = dict(by_alias=True, exclude_none=True, exclude_defaults=True)

# Models mirrored in the contract, in SessionNotification-union-then-rest order.
MIRRORED_MODELS = [
    "InitializeResponse", "AgentCapabilities", "PromptCapabilities", "SessionCapabilities",
    "SessionForkCapabilities", "SessionListCapabilities", "SessionResumeCapabilities",
    "Implementation", "TerminalAuthMethod", "AuthMethodAgent", "AuthenticateResponse",
    "NewSessionResponse", "LoadSessionResponse", "ResumeSessionResponse", "ForkSessionResponse",
    "ListSessionsResponse", "SessionInfo", "PromptResponse", "Usage", "UsageUpdate",
    "SessionModeState", "SessionMode", "SessionModelState", "ModelInfo",
    "SetSessionModeResponse", "SetSessionModelResponse", "SetSessionConfigOptionResponse",
    "AvailableCommandsUpdate", "AvailableCommand", "UnstructuredCommandInput",
    "TextContentBlock", "UserMessageChunk", "AgentMessageChunk", "AgentThoughtChunk",
    "ToolCallStart", "ToolCallProgress", "AgentPlanUpdate", "CurrentModeUpdate",
    "ConfigOptionUpdate", "SessionInfoUpdate", "SessionNotification", "PlanEntry",
    "ToolCallLocation",
]

# session/update discriminator -> (class, source markers that prove emission).
UPDATE_VARIANTS = [
    ("UserMessageChunk", ["UserMessageChunk", "update_user_message"]),
    ("AgentMessageChunk", ["AgentMessageChunk", "update_agent_message"]),
    ("AgentThoughtChunk", ["AgentThoughtChunk", "update_agent_thought"]),
    ("ToolCallStart", ["ToolCallStart", "start_tool_call", "build_tool_start"]),
    ("ToolCallProgress", ["ToolCallProgress", "update_tool_call", "build_tool_complete"]),
    ("AgentPlanUpdate", ["AgentPlanUpdate", "update_plan"]),
    ("AvailableCommandsUpdate", ["AvailableCommandsUpdate", "update_available_commands"]),
    ("CurrentModeUpdate", ["CurrentModeUpdate", "update_current_mode"]),
    ("ConfigOptionUpdate", ["ConfigOptionUpdate"]),
    ("SessionInfoUpdate", ["SessionInfoUpdate"]),
    ("UsageUpdate", ["UsageUpdate"]),
]

GAPS = [
    "agentInfo.version is runtime state (hermes_cli.version_info.get_version_info()); "
    f"recorded as the sentinel {AGENT_VERSION!r}.",
    "authMethods: the AuthMethodAgent entry (id = detected provider, name = "
    "'<provider> runtime credentials') appears only when resolve_runtime_provider() "
    "resolves credentials; detect_provider is patched to None here, so only the "
    "always-advertised terminal-setup entry is recorded. Its field shape is recorded "
    "under auth_methods.auth_method_agent_fields.",
    f"sessionId values are runtime-generated; recorded as {SESSION_ID!r}.",
    "SessionModelState: the live picker comes from the Hermes inventory + user config "
    "(acp_adapter/model_catalog.py, runtime state); the skeleton records the "
    "fallback/current-row encoding ('provider:model' via encode_model_choice) with "
    f"sentinels {PROVIDER!r}/{CURRENT_MODEL!r}.",
    "_meta provenance (session_provenance_meta in _session_response_fields) reads the "
    "persistence layer at runtime; recorded as absent (None).",
    "History replay (user/agent/thought chunks, tool-call start/complete) and "
    "ListSessionsResponse pages project persisted session state at runtime; field "
    "shapes are recorded under schema_fields but no value skeleton is constructed.",
    "Request param shapes (InitializeRequest, NewSessionRequest, PromptRequest, ...) "
    "are validated by the pinned acp package, not built by Hermes; not mirrored.",
]


def _render_type(annotation: Any) -> str:
    """Canonical short annotation string for the fixture (Rust encodes types in
    the mirror structs; this column feeds the Python freshness gate)."""
    text = str(annotation).replace("typing.", "").replace("acp.schema.", "")
    text = re.sub(r"<class '(\w+)'>", r"\1", text)
    return text


def _schema_fields() -> dict[str, list[dict[str, Any]]]:
    from acp import schema

    out: dict[str, list[dict[str, Any]]] = {}
    for name in MIRRORED_MODELS:
        model = getattr(schema, name)
        out[name] = [
            {
                "name": field_name,
                "wire": info.alias or field_name,
                "type": _render_type(info.annotation),
                "required": info.is_required(),
            }
            for field_name, info in model.model_fields.items()
        ]
    return out


# --------------------------------------------------------------------------- #
# method table: the pinned acp router + which side acp_adapter actually serves
# --------------------------------------------------------------------------- #
def _probe_class(attrs: tuple[str, ...]) -> Any:
    class _Probe:
        """Implements every routed attr so the router builds completely."""

    for attr in attrs:
        async def _stub(*_args: Any, **_kwargs: Any) -> None:
            return None

        _stub.__name__ = attr
        setattr(_Probe, attr, _stub)
    return _Probe


def _routed_methods() -> dict[str, dict[str, Any]]:
    """wire method -> {side, kind, unstable, attr} from the pinned acp routers."""
    from acp.agent.router import build_agent_router
    from acp.client.router import build_client_router
    from acp.meta import AGENT_METHODS, CLIENT_METHODS

    agent_router = build_agent_router(
        _probe_class((
            "initialize", "new_session", "load_session", "list_sessions", "close_session",
            "set_session_mode", "set_session_model", "set_config_option", "authenticate",
            "prompt", "fork_session", "resume_session", "cancel", "ext_method", "ext_notification",
        ))(), use_unstable_protocol=STABLE_ROUTER_PROTOCOL)
    client_router = build_client_router(
        _probe_class((
            "write_text_file", "read_text_file", "request_permission", "create_terminal",
            "terminal_output", "release_terminal", "wait_for_terminal_exit", "kill_terminal",
            "session_update", "ext_method", "ext_notification",
        ))(), use_unstable_protocol=STABLE_ROUTER_PROTOCOL)
    routers = {"agent": agent_router, "client": client_router}

    routes: dict[str, dict[str, Any]] = {}
    for table, side in ((AGENT_METHODS, "agent"), (CLIENT_METHODS, "client")):
        route_attrs = AGENT_ROUTE_ATTRS if side == "agent" else CLIENT_ROUTE_ATTRS
        for wire in table.values():
            attr = route_attrs.get(wire)
            if attr is None:  # pragma: no cover - pinned acp route drift
                raise AssertionError(f"pinned acp added a route this generator does not know: {wire}")
            router = routers[side]
            route = router._requests.get(wire) or router._notifications.get(wire)
            if route is None:  # pragma: no cover - pinned acp route drift
                raise AssertionError(f"pinned acp route missing for {wire}")
            routes[wire] = {
                "side": side,
                "kind": route.kind,
                "unstable": bool(route.warn_unstable),
                "attr": attr,
            }
    return routes


def _hermes_handler_owners() -> dict[str, type]:
    """MRO owner class per handler attr on HermesACPAgent (protocol stubs resolve
    to acp.interfaces.Agent, which is NOT a Hermes handler)."""
    import acp_adapter.server as server

    owners: dict[str, type] = {}
    for attr in (
        "initialize", "new_session", "load_session", "list_sessions", "close_session",
        "set_session_mode", "set_session_model", "set_config_option", "authenticate",
        "prompt", "fork_session", "resume_session", "cancel",
    ):
        owners[attr] = next(
            (cls for cls in server.HermesACPAgent.__mro__ if attr in vars(cls)), object
        )
    return owners


def _client_invoked_sites() -> dict[str, list[str]]:
    """Client-side methods acp_adapter invokes, with the invoking files."""
    sites: dict[str, list[str]] = {}
    for path in sorted((_REPO / "acp_adapter").glob("*.py")):
        text = path.read_text(encoding="utf-8")
        for name in (
            "session_update", "request_permission", "read_text_file", "write_text_file",
            "create_terminal", "terminal_output", "release_terminal", "wait_for_terminal_exit",
            "kill_terminal",
        ):
            if f".{name}(" in text:
                sites.setdefault(name, []).append(path.relative_to(_REPO).as_posix())
    return sites


def _method_records() -> list[dict[str, Any]]:
    routes = _routed_methods()
    owners = _hermes_handler_owners()
    client_sites = _client_invoked_sites()
    records: list[dict[str, Any]] = []
    for wire, route in routes.items():
        attr = route["attr"]
        if route["side"] == "agent":
            owner = owners.get(attr, object)
            served = owner.__module__.startswith("acp_adapter")
            handler = f"acp_adapter.server.HermesACPAgent.{attr}" if served else ""
        else:
            invoked = attr in client_sites
            handler = f"acp.Client.{attr}" if invoked else ""
            served = invoked
        records.append({
            "method": wire,
            "side": route["side"],
            "kind": route["kind"],
            "unstable": route["unstable"],
            "served_by_hermes": served,
            "handler": handler,
        })
    return records


# --------------------------------------------------------------------------- #
# AST probes into the first-party server source (drift-catching for literals)
# --------------------------------------------------------------------------- #
def _server_tree() -> ast.Module:
    return ast.parse((_REPO / "acp_adapter" / "server.py").read_text(encoding="utf-8"))


def _call_keyword_strings(tree: ast.Module, call_name: str, keyword: str) -> list[str]:
    """Ordered unique literal values of one keyword across Class constructors;
    conditional (``IfExp``) keyword values contribute both branch literals."""
    values: list[str] = []

    def _literals(node: ast.AST) -> None:
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value not in values:
                values.append(node.value)
        elif isinstance(node, ast.IfExp):
            _literals(node.body)
            _literals(node.orelse)

    for node in ast.walk(tree):
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                and node.func.id == call_name):
            for kw in node.keywords:
                if kw.arg == keyword:
                    _literals(kw.value)
    return values


def _call_keyword_names(tree: ast.Module, call_name: str) -> list[str]:
    """Ordered unique keyword names passed to one constructor."""
    names: list[str] = []
    for node in ast.walk(tree):
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                and node.func.id == call_name):
            for kw in node.keywords:
                if kw.arg and kw.arg not in names:
                    names.append(kw.arg)
    return names


def _response_field_keys(tree: ast.Module, function: str) -> list[str]:
    """Literal dict keys of one function's ``return {...}`` (in order)."""
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == function:
            for child in ast.walk(node):
                if isinstance(child, ast.Return) and isinstance(child.value, ast.Dict):
                    return [
                        kw.value for kw in child.value.keys
                        if isinstance(kw, ast.Constant) and isinstance(kw.value, str)
                    ]
    return []


# --------------------------------------------------------------------------- #
# deterministic skeletons
# --------------------------------------------------------------------------- #
def _build_auth_methods() -> list[Any]:
    """build_auth_methods() with the environment-dependent provider entry off:
    exactly what a machine with no resolved Hermes credentials advertises."""
    import acp_adapter.auth as auth

    original = auth.detect_provider
    auth.detect_provider = lambda: None  # patch: credentials are environment state
    try:
        return list(auth.build_auth_methods())
    finally:
        auth.detect_provider = original


def _build_skeletons() -> dict[str, Any]:
    import acp

    from acp.schema import (
        AgentCapabilities, AgentMessageChunk, AuthenticateResponse, AvailableCommand,
        AvailableCommandsUpdate, Implementation, InitializeResponse, ModelInfo,
        NewSessionResponse, PromptCapabilities, PromptResponse, SessionCapabilities,
        SessionForkCapabilities, SessionListCapabilities, SessionResumeCapabilities,
        SessionMode, SessionModeState, SessionModelState, SetSessionConfigOptionResponse,
        SetSessionModelResponse, SetSessionModeResponse, TextContentBlock, UnstructuredCommandInput,
        Usage, UsageUpdate,
    )
    import acp_adapter.modes as modes
    from acp_adapter.commands import SlashCommandsMixin
    from acp_adapter.model_catalog import encode_model_choice

    auth_methods = _build_auth_methods()

    initialize_response = InitializeResponse(
        protocol_version=acp.PROTOCOL_VERSION,
        agent_info=Implementation(name="hermes-agent", version=AGENT_VERSION),
        agent_capabilities=AgentCapabilities(
            load_session=True,
            prompt_capabilities=PromptCapabilities(image=True),
            session_capabilities=SessionCapabilities(
                fork=SessionForkCapabilities(), list=SessionListCapabilities(),
                resume=SessionResumeCapabilities(),
            ),
        ),
        auth_methods=auth_methods,
    )

    modes_state = SessionModeState(
        current_mode_id=modes.DEFAULT_MODE,
        available_modes=[
            SessionMode(id=mode_id, name=name, description=description)
            for mode_id, (_policy, name, description) in modes.MODES.items()
        ],
    )

    model_choice = encode_model_choice(PROVIDER, CURRENT_MODEL)
    model_state = SessionModelState(
        available_models=[ModelInfo(model_id=model_choice, name=CURRENT_MODEL)],
        current_model_id=model_choice,
    )

    new_session_response = NewSessionResponse(
        session_id=SESSION_ID, models=model_state, modes=modes_state, field_meta=None
    )

    usage = Usage(input_tokens=0, output_tokens=0, total_tokens=0)
    prompt_response = PromptResponse(stop_reason="end_turn", usage=usage)
    usage_update = UsageUpdate(session_update="usage_update", size=0, used=0)

    notification = {
        "sessionId": SESSION_ID,
        "update": AgentMessageChunk(
            session_update="agent_message_chunk",
            content=TextContentBlock(type="text", text=TEXT),
        ).model_dump(**NOTIF_DUMP),
    }

    commands = SlashCommandsMixin._available_commands()
    available_commands_update = AvailableCommandsUpdate(
        session_update="available_commands_update", available_commands=commands
    )

    return {
        "initialize_response": initialize_response.model_dump(**RESP_DUMP),
        "terminal_setup_auth_method": auth_methods[-1].model_dump(**NOTIF_DUMP),
        "new_session_response_skeleton": new_session_response.model_dump(**RESP_DUMP),
        "session_mode_state_skeleton": modes_state.model_dump(**RESP_DUMP),
        "session_model_state_skeleton": model_state.model_dump(**RESP_DUMP),
        "prompt_response_skeleton": prompt_response.model_dump(**RESP_DUMP),
        "usage_skeleton": usage.model_dump(**RESP_DUMP),
        "usage_update_skeleton": usage_update.model_dump(**NOTIF_DUMP),
        "authenticate_response_skeleton": AuthenticateResponse().model_dump(**RESP_DUMP),
        "set_session_mode_response_skeleton": SetSessionModeResponse().model_dump(**RESP_DUMP),
        "set_session_model_response_skeleton": SetSessionModelResponse().model_dump(**RESP_DUMP),
        "set_session_config_option_response_skeleton":
            SetSessionConfigOptionResponse(config_options=[]).model_dump(**RESP_DUMP),
        "session_update_notification_skeleton": notification,
        "available_commands_update_skeleton": available_commands_update.model_dump(**NOTIF_DUMP),
    }


def _update_variant_records() -> list[dict[str, Any]]:
    from acp import schema

    sites: dict[str, list[str]] = {}
    for path in sorted((_REPO / "acp_adapter").glob("*.py")):
        text = path.read_text(encoding="utf-8")
        for _cls, markers in UPDATE_VARIANTS:
            if any(marker in text for marker in markers):
                sites.setdefault(_cls, []).append(path.relative_to(_REPO).as_posix())

    records: list[dict[str, Any]] = []
    for class_name, _markers in UPDATE_VARIANTS:
        cls = getattr(schema, class_name)
        tag = typing.get_args(cls.model_fields["session_update"].annotation)[0]
        emitted_from = sites.get(class_name, [])
        records.append({
            "tag": tag,
            "class": class_name,
            "hermes_emits": bool(emitted_from),
            "emitted_from": emitted_from,
        })
    return records


# --------------------------------------------------------------------------- #
# fixture assembly
# --------------------------------------------------------------------------- #
def collect() -> dict[str, Any]:
    import acp
    import acp_adapter.auth as auth

    acp_meta_text = (Path(acp.__file__).parent / "meta.py").read_text(encoding="utf-8")
    schema_ref_match = re.search(r"Schema ref:\s*(\S+)", acp_meta_text)

    server_tree = _server_tree()
    stop_reasons = _call_keyword_strings(server_tree, "PromptResponse", "stop_reason")
    usage_kwargs = _call_keyword_names(server_tree, "Usage")
    response_fields = _response_field_keys(server_tree, "_session_response_fields")

    return {
        "meta": {
            "protocol_version": acp.PROTOCOL_VERSION,
            "acp_package_version": importlib.metadata.version("agent-client-protocol"),
            "acp_schema_ref": schema_ref_match.group(1) if schema_ref_match else "",
            "terminal_setup_auth_method_id": auth.TERMINAL_SETUP_AUTH_METHOD_ID,
            "sources": [
                "acp_adapter/server.py", "acp_adapter/auth.py", "acp_adapter/commands.py",
                "acp_adapter/modes.py", "acp_adapter/model_catalog.py",
                "pinned agent-client-protocol package",
            ],
            "gaps": GAPS,
        },
        "methods": _method_records(),
        "schema_fields": _schema_fields(),
        "auth_methods": {
            "terminal_setup_method_id": auth.TERMINAL_SETUP_AUTH_METHOD_ID,
            "auth_method_agent_fields": list(acp.schema.AuthMethodAgent.model_fields),
        },
        "session_response_fields": response_fields,
        "modes": [
            {"id": mode_id, "edit_approval_policy": policy, "name": name, "description": description}
            for mode_id, (policy, name, description) in _modes_table().items()
        ],
        "prompt_stop_reasons": {
            "protocol": _protocol_stop_reasons(),
            "hermes_emits": stop_reasons,
        },
        "prompt_usage_fields_hermes_sets": usage_kwargs,
        "list_sessions_page_size": _list_sessions_page_size(server_tree),
        **_build_skeletons(),
        "session_update_variants": _update_variant_records(),
    }


def _modes_table() -> dict[str, tuple[str, str, str]]:
    import acp_adapter.modes as modes

    return dict(modes.MODES)


def _protocol_stop_reasons() -> list[str]:
    import typing

    from acp import schema

    return list(typing.get_args(schema.PromptResponse.model_fields["stop_reason"].annotation))


def _list_sessions_page_size(tree: ast.Module) -> int:
    """The fixed pagination cap server.py advertises for session/list."""
    target = "_LIST_SESSIONS_PAGE_SIZE"
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == target for t in node.targets
        ):
            value = node.value
            if isinstance(value, ast.Constant) and isinstance(value.value, int):
                return value.value
    return 0


def main() -> None:
    fixture = collect()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n"
    )
    methods = fixture["methods"]
    served = sum(1 for m in methods if m["side"] == "agent" and m["served_by_hermes"])
    print(f"wrote {FIXTURE} ({len(methods)} methods, {served} agent-side served, "
          f"{len(fixture['schema_fields'])} mirrored schema models)")


if __name__ == "__main__":
    main()
