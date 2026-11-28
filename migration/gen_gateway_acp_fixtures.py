"""Record deterministic ACP runtime decision cases for the Rust gateway core.

Every shape is derived *read-only* from the pinned sources named below with :mod:`ast`
and literal source assertions (no import of an ACP service, no socket, no clock, no
credentials, no user state). The cases are pure value-in / value-out pairs mirroring
``rust/hermes_backend/src/gateway_acp.rs``:

* ``website/docs/developer-guide/acp-internals.md`` — session lifecycle, permission bridge,
  event bridge FIFO / tool terminal status, cancel semantics and cwd binding;
* ``acp_adapter/server.py`` — capability advertisement, session new/load/resume/fork flow,
  prompt flow, cancel handling and ``_finish_turn`` terminal lifecycle;
* ``acp_adapter/gateway_server.py`` — gateway capability gates, admission-scoped cancel and
  terminal ``PromptResponse`` mapping;
* ``acp_adapter/permissions.py`` — ACP permission option construction and the option-id to
  Hermes-approval map;
* ``acp_adapter/tools.py`` / ``acp_adapter/events.py`` — tool kind / plan status projections and
  the per-name FIFO used to close tool bubbles exactly once;
* ``acp_adapter/elicitation.py`` — form-elicitation capability detection and answer mapping;
* ``acp_adapter/edit_approval.py`` / ``acp_adapter/auth.py`` / ``acp_adapter/modes.py`` —
  sensitive auto-approve names, the terminal setup auth id and the edit-approval policies;
* ``tui_gateway/contracts/canonical.py`` — the session edit-approval policy contract;
* ``agent/conversation_loop.py`` — the interrupt "waiting for model" status prefix.

Writes ``migration/fixtures/gateway_acp.json``. The Rust replay lives in
``rust/hermes_backend/tests/gateway_acp_parity.rs``; the freshness guard is
``migration/test_gateway_acp_parity.py``.

Run with the pinned test python:
    <test python> migration/gen_gateway_acp_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]

SERVER = _REPO / "acp_adapter" / "server.py"
GATEWAY_SERVER = _REPO / "acp_adapter" / "gateway_server.py"
PERMISSIONS = _REPO / "acp_adapter" / "permissions.py"
TOOLS = _REPO / "acp_adapter" / "tools.py"
EVENTS = _REPO / "acp_adapter" / "events.py"
ELICITATION = _REPO / "acp_adapter" / "elicitation.py"
EDIT_APPROVAL = _REPO / "acp_adapter" / "edit_approval.py"
AUTH = _REPO / "acp_adapter" / "auth.py"
MODES = _REPO / "acp_adapter" / "modes.py"
CONVERSATION_LOOP = _REPO / "agent" / "conversation_loop.py"
CANONICAL = _REPO / "tui_gateway" / "contracts" / "canonical.py"
WIKI = _REPO / "website" / "docs" / "developer-guide" / "acp-internals.md"
FIXTURE = _REPO / "migration" / "fixtures" / "gateway_acp.json"

JSONRPC = "2.0"

# Fail-closed error shape (pinned RequestError.method_not_found / gateway capability denial).
METHOD_NOT_FOUND_CODE = -32601
METHOD_NOT_FOUND_TEXT = "Method not found"
GATEWAY_ERROR_CODE = -32000
CAPABILITY_DENIED_REASON = "acp_policy_unavailable"

# Constants mirrored from the pinned sources (each asserted below).
PROTOCOL_VERSION = 1
LIST_PAGE_CAP = 50
TERMINAL_AUTH_ID = "hermes-setup"
DEFAULT_MODE_ID = "default"
STOP_END_TURN = "end_turn"
STOP_CANCELLED = "cancelled"
STOP_REFUSAL = "refusal"
INTERRUPT_WAIT_PREFIX = "Operation interrupted: waiting for model response ("
SOURCE_CAPABILITY = "acp"
EDITOR_POLICY_CAPABILITY = "acp-editor-policy-v1"
SESSION_MCP_CAPABILITY = "acp-session-mcp-v1"
ELICIT_METHOD = "elicitation/create"
ELICIT_SKIP = "skip"
AUTO_APPROVE_POLICIES = ["ask", "workspace_session", "session"]

# The nine decision cores in the Rust module, in replay order.
CORE_NAMES = [
    "capability",
    "route",
    "session_flow",
    "permission",
    "updates",
    "plan",
    "cancel",
    "tools",
    "elicitation",
]


# --------------------------------------------------------------------------- #
# Read-only shape extraction
# --------------------------------------------------------------------------- #


def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assign(path: Path, name: str) -> ast.expr:
    for node in _tree(path).body:
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            if any(isinstance(t, ast.Name) and t.id == name for t in targets):
                value = node.value
                assert value is not None, f"{path.name}: {name} has no value"
                return value
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _const(node: ast.expr) -> Any:
    assert isinstance(node, ast.Constant), ast.dump(node)
    return node.value


def _const_assign(path: Path, name: str) -> Any:
    return _const(_assign(path, name))


def _const_dict(path: Path, name: str) -> dict[str, Any]:
    node = _assign(path, name)
    assert isinstance(node, ast.Dict), f"{path.name}: {name} is not a dict"
    return {
        _const(key): _const(value)
        for key, value in zip(node.keys, node.values)
        if key is not None
    }


def _const_set(path: Path, name: str) -> list[str]:
    node = _assign(path, name)
    assert isinstance(node, ast.Set), f"{path.name}: {name} is not a set"
    return sorted(_const(element) for element in node.elts)


def _tool_kind_map() -> dict[str, str]:
    """Extract the ``TOOL_KIND_MAP`` dict comprehension's inner literal mapping."""
    node = _assign(TOOLS, "TOOL_KIND_MAP")
    assert isinstance(node, ast.DictComp), "TOOL_KIND_MAP must stay a dict comprehension"
    iterator = node.generators[0].iter
    assert isinstance(iterator, ast.Call), "TOOL_KIND_MAP comprehension must iterate .items()"
    inner = iterator.func.value
    assert isinstance(inner, ast.Dict), "TOOL_KIND_MAP comprehension must iterate a dict literal"
    out: dict[str, str] = {}
    for key, value in zip(inner.keys, inner.values):
        kind = _const(key)
        assert isinstance(value, (ast.Tuple, ast.List)), ast.dump(value)
        for name in value.elts:
            out[_const(name)] = kind
    return out


def _assert_tokens(path: Path, tokens: list[str]) -> str:
    text = path.read_text(encoding="utf-8")
    for token in tokens:
        assert token in text, f"{path.name}: pinned token missing: {token!r}"
    return text


def _verify_shapes() -> dict[str, Any]:
    """Cross-check every allowlist against the real sources; fail loudly on drift."""
    tool_kind_map = _tool_kind_map()
    assert tool_kind_map["read_file"] == "read"
    assert tool_kind_map["patch"] == "edit"
    assert tool_kind_map["terminal"] == "execute"
    assert tool_kind_map["todo"] == "other"

    plan_status = _const_dict(EVENTS, "_PLAN_STATUS")
    assert plan_status == {
        "pending": "pending",
        "in_progress": "in_progress",
        "completed": "completed",
        "cancelled": "completed",
    }

    option_approvals = _const_dict(PERMISSIONS, "_OPTION_ID_TO_HERMES")
    assert option_approvals == {
        "allow_once": "once",
        "allow_session": "session",
        "allow_always": "always",
        "deny": "deny",
        "deny_always": "deny",
    }

    sensitive = _const_set(EDIT_APPROVAL, "SENSITIVE_AUTO_APPROVE_NAMES")
    assert set(sensitive) == {".env", ".env.local", ".env.production", "id_rsa", "id_ed25519"}

    assert _const_assign(AUTH, "TERMINAL_SETUP_AUTH_METHOD_ID") == TERMINAL_AUTH_ID
    assert _const_assign(ELICITATION, "ELICITATION_METHOD") == ELICIT_METHOD
    assert _const_assign(ELICITATION, "SKIP_OPTION") == ELICIT_SKIP
    assert _const_assign(CONVERSATION_LOOP, "INTERRUPT_WAITING_FOR_MODEL_PREFIX") == INTERRUPT_WAIT_PREFIX
    assert _const_assign(SERVER, "_LIST_SESSIONS_PAGE_SIZE") == LIST_PAGE_CAP

    # Edit-approval policies are the MODES' approval-policy column (values are tuples).
    modes_node = _assign(MODES, "MODES")
    assert isinstance(modes_node, ast.Dict), "MODES must stay a dict literal"
    policies = {
        _const(value.elts[0])
        for value in modes_node.values
        if isinstance(value, ast.Tuple) and value.elts
    }
    assert sorted(policies) == sorted(AUTO_APPROVE_POLICIES)
    assert _const_assign(MODES, "DEFAULT_MODE") == DEFAULT_MODE_ID

    # Permission option construction: once-only collapse, kinds and ids.
    _assert_tokens(
        PERMISSIONS,
        [
            'once_only = smart_denied or not allow_session',
            'option_id="allow_once"',
            'option_id="allow_session"',
            'option_id="allow_always"',
            'option_id="deny"',
            'option_id="deny_always"',
            'return "timeout"',
            'return "deny"',
        ],
    )
    # Event bridge: per-name FIFO, every tool call reaches a terminal status, None closes a message.
    _assert_tokens(
        EVENTS,
        [
            "_upgrade_queue",
            "queue.popleft()",
            "flush_open_tool_calls",
            "build_tool_abandoned",
            "message_ids.close()",
        ],
    )
    # Session lifecycle / terminal lifecycle from the docs and server.
    _assert_tokens(
        SERVER,
        [
            'stop_reason="refusal"',
            'stop_reason="cancelled" if cancelled else "end_turn"',
            "state.cancel_event.clear()",
            "_replay_session_history(state)",
            "load/resume must stream history via",
        ],
    )
    _assert_tokens(
        GATEWAY_SERVER,
        [
            '"acp" not in descriptor.get("session_create", {}).get("sources", [])',
            '"acp-editor-policy-v1" not in descriptor.get("capabilities", [])',
            '"acp-session-mcp-v1" not in descriptor.get("capabilities", [])',
            'raise GatewayClientError("acp_policy_unavailable")',
            "prompt.receipt",
            'outcome = {"interrupted": "cancelled"}.get(receipt.get("outcome"), receipt.get("outcome"))',
        ],
    )
    _assert_tokens(
        ELICITATION,
        [
            '"clientCapabilities", "capabilities"',
            'elicitation.get("form") is not None',
            'response["action"] != "accept"',
        ],
    )
    _assert_tokens(
        EDIT_APPROVAL,
        [
            'AUTO_APPROVE_ASK = "ask"',
            'AUTO_APPROVE_WORKSPACE = "workspace_session"',
            'AUTO_APPROVE_SESSION = "session"',
        ],
    )
    _assert_tokens(CANONICAL, ["ask", "workspace_session", "session"])
    _assert_tokens(
        WIKI,
        [
            "A cancelled admission returns `stopReason: cancelled`",
            "Every ACP tool call reaches a terminal status",
            "tracks tool IDs FIFO per tool name",
            "Timeouts and bridge failures deny by default",
        ],
    )

    return {
        "tool_kind_map": tool_kind_map,
        "plan_status": plan_status,
        "option_approvals": option_approvals,
        "sensitive_names": sensitive,
        "auto_approve_policies": sorted(AUTO_APPROVE_POLICIES),
    }


# --------------------------------------------------------------------------- #
# Typed facts: Python mirror of AcpFacts::from_value
# --------------------------------------------------------------------------- #


def _defaults() -> dict[str, Any]:
    return {
        "method": "",
        "method_known": False,
        "method_served": False,
        "method_requires_policy": False,
        "client_capabilities_form": False,
        "acp_source": False,
        "editor_policy_v1": False,
        "session_mcp_v1": False,
        "session_known": False,
        "has_history": False,
        "prompt_text": "",
        "has_media": False,
        "is_slash": False,
        "turn_running": False,
        "queued_prompts": 0,
        "allow_permanent": True,
        "allow_session": True,
        "smart_denied": False,
        "reject_always_supported": False,
        "permission_timed_out": False,
        "permission_responded": False,
        "permission_selected": False,
        "permission_option_id": "",
        "history_updates": [],
        "replay_history": False,
        "commands_update": False,
        "usage_update": False,
        "todo_raw_status": "",
        "todo_content": "",
        "cancel_set": False,
        "interrupted": False,
        "final_response": "",
        "streamed_message": False,
        "response_transformed": False,
        "admission_id": "",
        "current_admission_id": "",
        "admission_cancelled": False,
        "admission_failed": False,
        "tool_name": "",
        "tool_args_present": False,
        "tool_structured_result": False,
        "tool_is_error": False,
        "tool_result_failed": False,
        "tool_polished": False,
        "tool_abandoned": False,
        "elicit_choices": [],
        "elicit_multi_select": False,
        "elicit_action": "",
        "elicit_answer": None,
    }


FACT_KEYS = list(_defaults())


def _from_value(raw: dict[str, Any] | None) -> dict[str, Any]:
    """Mirror ``AcpFacts::from_value`` (missing/wrong-typed keys take the defaults)."""
    raw = raw or {}
    defaults = _defaults()
    out: dict[str, Any] = {}
    bool_defaults = {
        "allow_permanent": True,
        "allow_session": True,
    }
    for key, default in defaults.items():
        if isinstance(default, bool):
            value = raw.get(key)
            out[key] = value if isinstance(value, bool) else bool_defaults.get(key, False)
        elif isinstance(default, str):
            value = raw.get(key)
            out[key] = value if isinstance(value, str) else ""
        elif isinstance(default, int):
            value = raw.get(key)
            out[key] = value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else 0
        elif isinstance(default, list):
            value = raw.get(key)
            out[key] = [item for item in value if isinstance(item, str)] if isinstance(value, list) else []
        else:
            out[key] = raw.get(key)
    return out


def _facts(**overrides: Any) -> dict[str, Any]:
    row = _defaults()
    row.update(overrides)
    return row


# --------------------------------------------------------------------------- #
# Pure case builders (mirror the Rust folds exactly)
# --------------------------------------------------------------------------- #

_CAPABILITY_DENIED = {"FailClosed": {"reason": CAPABILITY_DENIED_REASON}}


def _capability(f: dict[str, Any]) -> dict[str, Any]:
    if not f["acp_source"] or not f["editor_policy_v1"]:
        return dict(_CAPABILITY_DENIED)
    return "Ready"


def _route(f: dict[str, Any]) -> dict[str, Any]:
    method = f["method"]
    if not f["method_known"] or not f["method_served"]:
        return {"MethodNotFound": {"method": method}}
    if f["method_requires_policy"] and _capability(f) != "Ready":
        return {"CapabilityDenied": {"method": method, "reason": CAPABILITY_DENIED_REASON}}
    return {"Serve": {"method": method}}


def _session_flow(f: dict[str, Any]) -> str | dict[str, Any]:
    method = f["method"]
    if method == "session/new":
        return "CreateNew"
    if method == "session/load":
        return {"Load": {"replay": bool(f["has_history"])}} if f["session_known"] else "NotFound"
    if method == "session/resume":
        return {"Load": {"replay": bool(f["has_history"])}} if f["session_known"] else "CreateNew"
    if method == "session/fork":
        return {"Fork": {"empty": not f["session_known"]}}
    if method == "session/prompt":
        if not f["session_known"]:
            return "Refusal"
        if not f["prompt_text"] and not f["has_media"]:
            return "EndTurn"
        if f["is_slash"] and not f["has_media"]:
            return "Slash"
        if f["turn_running"] or f["queued_prompts"] > 0:
            return "Queue"
        return "RunTurn"
    return "Unsupported"


def _permission_options(f: dict[str, Any]) -> list[dict[str, str]]:
    def option(option_id: str, kind: str, name: str) -> dict[str, str]:
        return {"option_id": option_id, "kind": kind, "name": name}

    once_only = f["smart_denied"] or not f["allow_session"]
    options = [option("allow_once", "allow_once", "Allow once")]
    if not once_only:
        options.append(option("allow_session", "allow_always", "Allow for session"))
        if f["allow_permanent"]:
            options.append(option("allow_always", "allow_always", "Allow always"))
    options.append(option("deny", "reject_once", "Deny"))
    if not once_only and f["reject_always_supported"]:
        options.append(option("deny_always", "reject_always", "Deny always"))
    return options


def _permission(f: dict[str, Any], approvals: dict[str, str]) -> dict[str, Any]:
    options = _permission_options(f)
    allowed_ids = {o["option_id"] for o in options if o["kind"].startswith("allow")}
    if f["permission_timed_out"]:
        approval = "timeout"
    elif not f["permission_responded"] or f["permission_option_id"] not in allowed_ids:
        approval = "deny"
    else:
        approval = approvals.get(f["permission_option_id"], "deny")
    card_allowed = (
        f["permission_responded"]
        and f["permission_selected"]
        and any(
            o["option_id"] == f["permission_option_id"] and o["kind"].startswith("allow")
            for o in options
        )
    )
    return {
        "Bridged": {
            "approval": approval,
            "card_status": "completed" if card_allowed else "failed",
        }
    }


def _updates(f: dict[str, Any]) -> dict[str, Any]:
    sequence: list[str] = []
    if f["replay_history"]:
        sequence.extend(f["history_updates"])
    if f["commands_update"]:
        sequence.append("available_commands_update")
    if f["usage_update"]:
        sequence.append("usage_update")
    if not sequence:
        return "NoUpdates"
    return {"Planned": {"sequence": sequence}}


def _plan(f: dict[str, Any], statuses: dict[str, str]) -> dict[str, Any]:
    content = f["todo_content"].strip()
    if not content:
        return "Skipped"
    status = statuses.get(f["todo_raw_status"], "pending")
    display = f"[cancelled] {content}" if f["todo_raw_status"] == "cancelled" else content
    return {"Entry": {"status": status, "content": display}}


def _cancel(f: dict[str, Any]) -> dict[str, Any]:
    owns = (
        not f["admission_id"]
        or not f["current_admission_id"]
        or f["admission_id"] == f["current_admission_id"]
    )
    if not owns:
        return {"Ignored": {"reason": "foreign_admission"}}
    terminal = (
        STOP_CANCELLED if f["admission_cancelled"]
        else "error" if f["admission_failed"]
        else STOP_END_TURN
    )
    stop_reason = STOP_CANCELLED if f["cancel_set"] or terminal == STOP_CANCELLED else STOP_END_TURN
    suppressed = (f["interrupted"] or f["cancel_set"]) and f["final_response"].startswith(INTERRUPT_WAIT_PREFIX)
    emit_final = bool(f["final_response"]) and not suppressed and (not f["streamed_message"] or f["response_transformed"])
    if not emit_final:
        message_id_action = "none"
    elif f["streamed_message"] and f["response_transformed"]:
        message_id_action = "reuse_last"
    else:
        message_id_action = "new"
    return {
        "Terminal": {
            "stop_reason": stop_reason,
            "terminal": terminal,
            "emit_final": emit_final,
            "message_id_action": message_id_action,
        }
    }


def _tool(f: dict[str, Any], kinds: dict[str, str]) -> dict[str, Any]:
    kind = kinds.get(f["tool_name"], "other")
    status = (
        "failed"
        if f["tool_is_error"] or f["tool_result_failed"] or f["tool_abandoned"]
        else "completed"
    )
    if f["tool_abandoned"]:
        content_kind = "text"
    elif f["tool_name"] in {"write_file", "patch", "skill_manage"}:
        content_kind = "diff"
    elif f["tool_args_present"]:
        content_kind = "text"
    else:
        content_kind = "none"
    raw_output_included = not f["tool_polished"] and not f["tool_structured_result"]
    return {
        "Projected": {
            "kind": kind,
            "status": status,
            "content_kind": content_kind,
            "raw_output_included": raw_output_included,
        }
    }


def _py_json_list(items: list[str]) -> str:
    """``json.dumps(list_of_str, ensure_ascii=False)`` (default spaced separators)."""
    escaped = [item.replace("\\", "\\\\").replace('"', '\\"') for item in items]
    return "[" + ", ".join(f'"{item}"' for item in escaped) + "]"


def _elicitation(f: dict[str, Any]) -> dict[str, Any]:
    if f["client_capabilities_form"]:
        return {
            "Form": {
                "schema_kind": "string",
                "has_enum": bool(f["elicit_choices"]),
                "multi_select": bool(f["elicit_multi_select"]),
            }
        }
    option_ids = [f"choice-{index}" for index in range(len(f["elicit_choices"]))]
    option_ids.append(ELICIT_SKIP)
    answers: dict[str, str] = {
        f"choice-{index}": choice for index, choice in enumerate(f["elicit_choices"])
    }
    answers[ELICIT_SKIP] = ""
    return {"Permission": {"option_ids": option_ids, "answers": answers}}


def _elicited_answer(f: dict[str, Any]) -> dict[str, Any]:
    action = f["elicit_action"]
    if action == "accept":
        value = f["elicit_answer"]
        if isinstance(value, list) and all(isinstance(item, str) for item in value):
            return {"Answered": {"answer": _py_json_list(value)}}
        if isinstance(value, str):
            return {"Answered": {"answer": value}}
        return "Unanswered"
    if action in {"decline", "cancel"}:
        return "Skipped"
    return "Unanswered"


# --------------------------------------------------------------------------- #
# Case sets
# --------------------------------------------------------------------------- #


def _capability_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _capability(f)})

    add("gateway-ready", _facts(acp_source=True, editor_policy_v1=True))
    add("no-acp-source", _facts(acp_source=False, editor_policy_v1=True))
    add("no-editor-policy", _facts(acp_source=True, editor_policy_v1=False))
    add("defaults-fail-closed", {})
    add("with-mcp-capability", _facts(acp_source=True, editor_policy_v1=True, session_mcp_v1=True))
    return cases


def _route_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _route(f)})

    add("serve-prompt", _facts(method="session/prompt", method_known=True, method_served=True))
    add(
        "serve-new-on-gateway",
        _facts(
            method="session/new",
            method_known=True,
            method_served=True,
            method_requires_policy=True,
            acp_source=True,
            editor_policy_v1=True,
        ),
    )
    add(
        "policy-denied",
        _facts(
            method="session/new",
            method_known=True,
            method_served=True,
            method_requires_policy=True,
            acp_source=True,
            editor_policy_v1=False,
        ),
    )
    add("unknown-method", _facts(method="ping", method_known=False, method_served=False))
    add(
        "client-side-method",
        _facts(method="terminal/create", method_known=True, method_served=False),
    )
    add(
        "close-stub",
        _facts(method="session/close", method_known=True, method_served=False),
    )
    add("defaults-unknown", {})
    return cases


def _session_flow_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _session_flow(f)})

    add("new-session", _facts(method="session/new"))
    add("load-with-history", _facts(method="session/load", session_known=True, has_history=True))
    add("load-without-history", _facts(method="session/load", session_known=True))
    add("load-not-found", _facts(method="session/load", session_known=False))
    add("resume-existing", _facts(method="session/resume", session_known=True, has_history=True))
    add("resume-fallback-create", _facts(method="session/resume", session_known=False))
    add("fork-existing", _facts(method="session/fork", session_known=True))
    add("fork-unknown", _facts(method="session/fork", session_known=False))
    add("prompt-session-missing", _facts(method="session/prompt", session_known=False))
    add("prompt-empty-text", _facts(method="session/prompt", session_known=True))
    add("prompt-media-only", _facts(method="session/prompt", session_known=True, has_media=True))
    add("prompt-slash", _facts(method="session/prompt", session_known=True, prompt_text="/help", is_slash=True))
    add("prompt-running-queues", _facts(method="session/prompt", session_known=True, prompt_text="hi", turn_running=True))
    add("prompt-queued", _facts(method="session/prompt", session_known=True, prompt_text="hi", queued_prompts=2))
    add("prompt-runs", _facts(method="session/prompt", session_known=True, prompt_text="hi"))
    add("unsupported-method", _facts(method="session/close"))
    return cases


def _permission_cases(approvals: dict[str, str]) -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append(
            {
                "name": name,
                "facts": raw or {},
                "expected": _permission(f, approvals),
                "options": _permission_options(f),
            }
        )

    add("default-options", {})
    add("allow-once", _facts(permission_responded=True, permission_selected=True, permission_option_id="allow_once"))
    add("allow-always", _facts(permission_responded=True, permission_selected=True, permission_option_id="allow_always"))
    add("deny-option", _facts(permission_responded=True, permission_selected=False, permission_option_id="deny"))
    add("unknown-option", _facts(permission_responded=True, permission_selected=True, permission_option_id="mystery"))
    add("no-response", _facts(permission_responded=False))
    add("timeout", _facts(permission_timed_out=True))
    add("once-only-no-session", _facts(allow_session=False))
    add("smart-denied", _facts(smart_denied=True))
    add("no-permanent", _facts(allow_permanent=False))
    add("reject-always", _facts(reject_always_supported=True))
    return cases


def _update_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _updates(f)})

    add("history-before-response", _facts(replay_history=True, history_updates=["user_message_chunk", "agent_message_chunk", "tool_call", "tool_call_update"], commands_update=True, usage_update=True))
    add("new-session-updates", _facts(commands_update=True, usage_update=True))
    add("load-no-history", _facts(replay_history=True, history_updates=[], commands_update=True))
    add("usage-only", _facts(usage_update=True))
    add("no-updates", {})
    add("history-only", _facts(replay_history=True, history_updates=["agent_thought_chunk"]))
    add("commands-only", _facts(commands_update=True))
    return cases


def _plan_cases(statuses: dict[str, str]) -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _plan(f, statuses)})

    add("pending", _facts(todo_raw_status="pending", todo_content="write tests"))
    add("in-progress", _facts(todo_raw_status="in_progress", todo_content="  write tests  "))
    add("completed", _facts(todo_raw_status="completed", todo_content="done"))
    add("cancelled-prefixed", _facts(todo_raw_status="cancelled", todo_content="stopped"))
    add("unknown-status", _facts(todo_raw_status="mystery", todo_content="item"))
    add("blank-skipped", _facts(todo_raw_status="completed", todo_content="   "))
    return cases


def _cancel_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _cancel(f)})

    add("ordinary-end-turn", _facts())
    add("cancelled-admission", _facts(admission_cancelled=True))
    add("failed-admission", _facts(admission_failed=True))
    add("cancel-event-set", _facts(cancel_set=True))
    add("interrupted-suppressed", _facts(interrupted=True, final_response=INTERRUPT_WAIT_PREFIX + " model"))
    add("partial-text-retained", _facts(cancel_set=True, final_response="partial answer"))
    add("streamed-final", _facts(final_response="final", streamed_message=True))
    add("transformed-reuses-id", _facts(final_response="final", streamed_message=True, response_transformed=True))
    add("foreign-admission", _facts(admission_id="adm-1", current_admission_id="adm-2", admission_cancelled=True))
    add("own-admission", _facts(admission_id="adm-1", current_admission_id="adm-1", admission_cancelled=True))
    return cases


def _tool_cases(kinds: dict[str, str]) -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append({"name": name, "facts": raw or {}, "expected": _tool(f, kinds)})

    add("unknown-tool", _facts(tool_name="some_plugin_tool", tool_args_present=True))
    add("read-tool", _facts(tool_name="read_file", tool_args_present=True))
    add("edit-tool-diff", _facts(tool_name="patch", tool_args_present=True))
    add("execute-tool", _facts(tool_name="terminal", tool_args_present=True))
    add("is-error", _facts(tool_name="terminal", tool_is_error=True))
    add("result-failed", _facts(tool_name="web_search", tool_result_failed=True))
    add("polished-omits-raw", _facts(tool_name="read_file", tool_polished=True))
    add("structured-omits-raw", _facts(tool_name="cronjob", tool_structured_result=True))
    add("abandoned-failed", _facts(tool_name="write_file", tool_abandoned=True))
    add("no-args-no-content", _facts(tool_name="read_file"))
    return cases


def _elicitation_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(name: str, raw: dict[str, Any] | None) -> None:
        f = _from_value(raw)
        cases.append(
            {
                "name": name,
                "facts": raw or {},
                "expected": _elicitation(f),
                "answer": _elicited_answer(f),
            }
        )

    add("form-with-choices", _facts(client_capabilities_form=True, elicit_choices=["a", "b"], elicit_action="accept", elicit_answer="a"))
    add("form-without-choices", _facts(client_capabilities_form=True, elicit_action="decline"))
    add("form-multi-select", _facts(client_capabilities_form=True, elicit_choices=["x", "y"], elicit_multi_select=True, elicit_action="cancel"))
    add("permission-fallback", _facts(elicit_choices=["a", "b"], elicit_action="accept", elicit_answer=["a", "b"]))
    add("permission-no-choices", _facts(elicit_action="mystery"))
    add("answer-unanswered", _facts(elicit_action="accept", elicit_answer=None))
    add("answer-skip", _facts(elicit_action="skip"))
    return cases


def build_fixture() -> dict[str, Any]:
    shapes = _verify_shapes()
    groups: dict[str, list[dict[str, Any]]] = {
        "capability": _capability_cases(),
        "route": _route_cases(),
        "session_flow": _session_flow_cases(),
        "permission": _permission_cases(shapes["option_approvals"]),
        "updates": _update_cases(),
        "plan": _plan_cases(shapes["plan_status"]),
        "cancel": _cancel_cases(),
        "tools": _tool_cases(shapes["tool_kind_map"]),
        "elicitation": _elicitation_cases(),
    }
    counts = {name: len(cases) for name, cases in groups.items()}
    counts["total"] = sum(counts.values())
    return {
        "meta": {
            "sources": {
                "wiki": "website/docs/developer-guide/acp-internals.md",
                "server": "acp_adapter/server.py",
                "gateway_server": "acp_adapter/gateway_server.py",
                "permissions": "acp_adapter/permissions.py",
                "tools": "acp_adapter/tools.py",
                "events": "acp_adapter/events.py",
                "elicitation": "acp_adapter/elicitation.py",
                "edit_approval": "acp_adapter/edit_approval.py",
                "auth": "acp_adapter/auth.py",
                "modes": "acp_adapter/modes.py",
                "conversation_loop": "agent/conversation_loop.py",
                "canonical": "tui_gateway/contracts/canonical.py",
            },
            "jsonrpc": JSONRPC,
            "protocol_version": PROTOCOL_VERSION,
            "list_page_cap": LIST_PAGE_CAP,
            "terminal_auth_id": TERMINAL_AUTH_ID,
            "default_mode_id": DEFAULT_MODE_ID,
            "stop_end_turn": STOP_END_TURN,
            "stop_cancelled": STOP_CANCELLED,
            "stop_refusal": STOP_REFUSAL,
            "interrupt_wait_prefix": INTERRUPT_WAIT_PREFIX,
            "source_capability": SOURCE_CAPABILITY,
            "editor_policy_capability": EDITOR_POLICY_CAPABILITY,
            "session_mcp_capability": SESSION_MCP_CAPABILITY,
            "elicit_method": ELICIT_METHOD,
            "elicit_skip": ELICIT_SKIP,
            "method_not_found_code": METHOD_NOT_FOUND_CODE,
            "method_not_found_text": METHOD_NOT_FOUND_TEXT,
            "gateway_error_code": GATEWAY_ERROR_CODE,
            "capability_denied_reason": CAPABILITY_DENIED_REASON,
            "core_names": CORE_NAMES,
            "fact_keys": FACT_KEYS,
            "counts": counts,
            "gaps": [
                "No stdio server or transport; the caller owns framing and delivery.",
                "No live agent, DB or client; every runtime value is injected via facts.",
                "The 22-method ACP dispatch table is owned by acp_runtime.rs; this core only "
                "decides routing from injected known/served/policy bits.",
                "GatewayClientError codes are modeled with a generic -32000; the pinned connection "
                "owns the concrete gateway error mapping at live wiring time.",
            ],
        },
        "shapes": shapes,
        "defaults": _from_value({}),
        **groups,
    }


def main() -> None:
    fixture = build_fixture()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n"
    )
    print(f"wrote {FIXTURE} ({fixture['meta']['counts']['total']} cases)")


if __name__ == "__main__":
    main()
