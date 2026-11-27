"""Record deterministic SERVER→CLIENT REQUEST decisions from the pinned Python/TS sources.

Source of truth (read with :mod:`ast` or literal source assertions, never imported):
  * ``tui_gateway/server_requests.py`` — ``ServerRequest`` id shape / ``frame`` / ``snapshot``,
    ``can_replay_request``, ``resolve_response`` (NOT_SHOWN decline, no cross-answer),
    ``cancel`` / ``open_requests`` / ``lock_answer``.
  * ``tui_gateway/contracts/server_requests.py`` + ``contracts/display.py`` — request method names,
    ``request.cancel`` payload keys and ``RequestCancelReason`` values.
  * ``tui_gateway/methods_session.py`` — the ``session.events.since`` result key order (the
    ``open_requests`` replay lives at :2196-2199).
  * ``tools/clarify_batch.py`` — the shared ``settle_batch`` outcome ladder.
  * ``apps/shared/src/gateway-contract.generated.ts`` — ``ServerRequestMap`` / ``OpenRequestEntry``
    / ``client.capabilities.server_requests`` canonical wire shapes.
  * ``apps/shared/src/json-rpc-channel.ts`` — the ``4434``→``4404`` session-not-shown id and the
    respond/fail/decline/replayed response contract.
  * ``apps/desktop/src/app/session/hooks/use-message-stream/gateway-event/server-requests.ts`` —
    the handler table and the window-owned decline set.

The native decision core is ``rust/hermes_backend/src/gateway_server_requests.rs``; its byte replay
is ``rust/hermes_backend/tests/gateway_server_requests_parity.rs``; the freshness guard is
``migration/test_gateway_server_requests_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_server_requests_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
SERVER_REQUESTS = _REPO / "tui_gateway" / "server_requests.py"
CONTRACTS_REQUESTS = _REPO / "tui_gateway" / "contracts" / "server_requests.py"
CONTRACTS_DISPLAY = _REPO / "tui_gateway" / "contracts" / "display.py"
METHODS_SESSION = _REPO / "tui_gateway" / "methods_session.py"
CLARIFY_BATCH = _REPO / "tools" / "clarify_batch.py"
GENERATED_TS = _REPO / "apps" / "shared" / "src" / "gateway-contract.generated.ts"
CHANNEL_TS = _REPO / "apps" / "shared" / "src" / "json-rpc-channel.ts"
DESKTOP_TS = (
    _REPO
    / "apps"
    / "desktop"
    / "src"
    / "app"
    / "session"
    / "hooks"
    / "use-message-stream"
    / "gateway-event"
    / "server-requests.ts"
)
OUT = _REPO / "migration" / "fixtures" / "gateway_server_requests.json"

SRQ_PREFIX = "srq-"
ID_HEX_LEN = 12
METHOD_REQUEST_CANCEL = "request.cancel"
NOT_SHOWN_CODE = 4404
CANCEL_REASONS = ["timeout", "interrupted", "shutdown", "resolved", "session_closed"]
STATUSES = ["open", "answered", "cancelled", "expired"]
BATCH_OUTCOMES = ["submitted", "timed_out", "cancelled"]
EVENTS_SINCE_FIELDS = ("events", "latest_seq", "truncated", "count", "epoch", "open_requests")

# The 17 methods the generated TS declares. Checked against both the Python `server_request(...)`
# registrations and the Desktop handler table below.
SERVER_REQUEST_METHODS = [
    "approval",
    "clarify",
    "display.install.sudo",
    "preview.act",
    "preview.read",
    "secret",
    "setup_beat",
    "sudo",
    "terminal.read",
    "theme.apply",
    "theme.pick",
    "tour",
    "vault.code",
    "vault.save_login",
    "vault.unlock_prompt",
    "window.read",
]


# --------------------------------------------------------------------------- #
# Read-only AST assertions against the pinned sources
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _assign_literal(tree: ast.Module, name: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return ast.literal_eval(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _class(tree: ast.Module, name: str) -> ast.ClassDef:
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == name:
            return node
    raise AssertionError(f"missing class {name}")


def _function(tree: ast.Module, name: str) -> ast.FunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _return_dict_keys(fn: ast.FunctionDef) -> tuple[str, ...]:
    for node in ast.walk(fn):
        if isinstance(node, ast.Return) and isinstance(node.value, ast.Dict):
            return tuple(
                k.value
                for k in node.value.keys
                if isinstance(k, ast.Constant) and isinstance(k.value, str)
            )
    raise AssertionError(f"{fn.name} has no returned dict literal")


def _python_assertions() -> tuple[str, str]:
    tree = _module(SERVER_REQUESTS)

    code = _assign_literal(tree, "NOT_SHOWN_CODE")
    assert code == NOT_SHOWN_CODE, code
    message = _assign_literal(tree, "NOT_SHOWN_MESSAGE")
    assert isinstance(message, str) and "No Hermes Desktop window" in message

    # `self.id = f"srq-{uuid.uuid4().hex[:12]}"`: prefix literal + a 12-char hex slice.
    init = _function(_class(tree, "ServerRequest"), "__init__")
    joined = None
    for node in ast.walk(init):
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Attribute) and t.attr == "id" for t in node.targets
        ):
            if isinstance(node.value, ast.JoinedStr):
                joined = node.value
    assert joined is not None, "ServerRequest.id is no longer a formatted string"
    assert any(
        isinstance(p, ast.Constant) and p.value == SRQ_PREFIX for p in joined.values
    ), "request id prefix drifted"
    slices = [
        n.slice.upper.value
        for n in ast.walk(joined)
        if isinstance(n, ast.Subscript) and isinstance(n.slice, ast.Slice) and isinstance(n.slice.upper, ast.Constant)
    ]
    assert ID_HEX_LEN in slices, slices

    assert _return_dict_keys(_function(tree, "frame")) == ("jsonrpc", "id", "method", "params")
    assert _return_dict_keys(_function(tree, "snapshot")) == ("id", "method", "params")

    replay_src = ast.get_source_segment(_source(SERVER_REQUESTS), _function(tree, "can_replay_request")) or ""
    assert "preview.act" in replay_src and "vault" in replay_src, replay_src
    resolve_src = ast.get_source_segment(_source(SERVER_REQUESTS), _function(tree, "resolve_response")) or ""
    assert "_decline" in resolve_src and "_open.get(rid)" in resolve_src, resolve_src
    decline_src = ast.get_source_segment(_source(SERVER_REQUESTS), _function(tree, "_decline")) or ""
    assert "clients <= req.declined" in decline_src, decline_src
    cancel_src = ast.get_source_segment(_source(SERVER_REQUESTS), _function(tree, "cancel")) or ""
    assert "settle_batch" in cancel_src and "req.writing" in cancel_src, cancel_src
    open_src = ast.get_source_segment(_source(SERVER_REQUESTS), _function(tree, "open_requests")) or ""
    assert "sorted(" in open_src and "created_at" in open_src and "replayable" in open_src, open_src
    send_src = ast.get_source_segment(_source(SERVER_REQUESTS), _function(tree, "send")) or ""
    assert "_unanswerable(method, sid)" in send_src and "_open.pop(req.id, None)" in send_src, send_src

    # Adversarial frame classification (`server_requests.py:428-430`).
    assert "request.cancel" in _source(SERVER_REQUESTS)

    # Contract: request.cancel payload keys and the closed reason enum.
    contracts = _module(CONTRACTS_REQUESTS)
    reason = _class(contracts, "RequestCancelReason")
    values = [
        n.value.value
        for n in ast.walk(reason)
        if isinstance(n, ast.Assign)
        for t in n.targets
        if isinstance(t, ast.Name)
        and isinstance(n.value, ast.Constant)
        and isinstance(n.value.value, str)
    ]
    assert values == CANCEL_REASONS, values
    payload_keys = [
        n.target.id
        for n in _class(contracts, "RequestCancelPayload").body
        if isinstance(n, ast.AnnAssign) and isinstance(n.target, ast.Name)
    ]
    assert payload_keys == ["id", "method", "reason"], payload_keys
    assert any(
        isinstance(n, ast.Call)
        and isinstance(n.func, ast.Name)
        and n.func.id == "event"
        and n.args
        and isinstance(n.args[0], ast.Constant)
        and n.args[0].value == METHOD_REQUEST_CANCEL
        for n in ast.walk(contracts)
    )

    # Every registered server→client request method, including the display-owned sudo card.
    registered: set[str] = set()
    for path in (CONTRACTS_REQUESTS, CONTRACTS_DISPLAY):
        for node in ast.walk(_module(path)):
            if (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Name)
                and node.func.id == "server_request"
                and node.args
                and isinstance(node.args[0], ast.Constant)
            ):
                registered.add(node.args[0].value)
    assert registered == set(SERVER_REQUEST_METHODS), (registered, set(SERVER_REQUEST_METHODS))

    # The shared settle ladder.
    batch_src = ast.get_source_segment(_source(CLARIFY_BATCH), _function(_module(CLARIFY_BATCH), "settle_batch")) or ""
    for outcome in BATCH_OUTCOMES:
        assert outcome in batch_src, outcome

    # The `session.events.since` result order (the reconnect replay carries open_requests last).
    found_order = False
    for node in ast.walk(_module(METHODS_SESSION)):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "_ok":
            if node.args and isinstance(node.args[-1], ast.Dict):
                keys = tuple(
                    k.value
                    for k in node.args[-1].keys
                    if isinstance(k, ast.Constant) and isinstance(k.value, str)
                )
                if keys == EVENTS_SINCE_FIELDS:
                    found_order = True
    assert found_order, f"events.since result order drifted from {EVENTS_SINCE_FIELDS}"

    return message, registered


def _ts_assertions() -> None:
    generated = _source(GENERATED_TS)
    start = generated.index("export interface ServerRequestMap {")
    end = generated.index("export type ServerRequestMethod", start)
    block = generated[start:end]
    for method in SERVER_REQUEST_METHODS:
        assert re.search(rf"^\s{{2}}'?{re.escape(method)}'?:", block, re.M), method
    assert "export interface OpenRequestEntry {\n  id: string\n  method: string\n  params: Record<string, unknown>" in generated
    assert "server_requests?: boolean" in generated

    channel = _source(CHANNEL_TS)
    assert "JSON_RPC_SESSION_NOT_SHOWN = 4404" in channel
    assert "client.capabilities" in channel and "server_requests: true" in channel
    assert "respond: (result: Record<string, unknown>) => void" in channel
    assert "fail: (code: number, message: string) => void" in channel
    assert "decline?: (message: string) => void" in channel
    assert "replayed?: boolean" in channel

    desktop = _source(DESKTOP_TS)
    assert "export const SERVER_REQUEST_HANDLERS" in desktop
    handlers = desktop.index("export const SERVER_REQUEST_HANDLERS")
    table = desktop[handlers : desktop.index("\n}", handlers)]
    for method in SERVER_REQUEST_METHODS:
        assert re.search(rf"^\s{{2}}'?{re.escape(method)}'?(,|:)", table, re.M), method
    for method in ("preview.act", "preview.read", "terminal.read", "theme.apply", "window.read", "tour"):
        assert f"'{method}'" in desktop[desktop.index("const WINDOW_OWNED_REQUESTS") : handlers]


NOT_SHOWN_MESSAGE, REGISTERED_METHODS = _python_assertions()
_ts_assertions()


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_server_requests.rs
# --------------------------------------------------------------------------- #

def sorted_obj(value: Any) -> dict:
    if not isinstance(value, dict):
        return {}
    return {key: copy.deepcopy(value[key]) for key in sorted(value)}


def request_id_valid(value: str) -> bool:
    if not value.startswith(SRQ_PREFIX):
        return False
    rest = value[len(SRQ_PREFIX) :]
    return len(rest) == ID_HEX_LEN and all(c in "0123456789abcdef" for c in rest)


def request_frame(rid: str, method: str, sid: str, params: dict) -> dict:
    wire: dict[str, Any] = {"session_id": sid}
    for key, value in sorted_obj(params).items():
        wire[key] = copy.deepcopy(value)
    return {"jsonrpc": "2.0", "id": rid, "method": method, "params": wire}


def can_replay(method: str, params: dict) -> bool:
    return not (method == "preview.act" and params.get("action") == "vault")


def outcome_or(value: Any, default: str) -> str:
    return value if value in BATCH_OUTCOMES else default


def settle_batch(locked: dict, frame_result: Any, ended: str | None) -> dict:
    if ended is not None:
        return {"answers": sorted_obj(locked), "outcome": outcome_or(ended, "cancelled")}
    if isinstance(frame_result, dict) and isinstance(frame_result.get("answers"), dict):
        out = sorted_obj(frame_result)
        merged = sorted_obj(locked)
        merged.update(copy.deepcopy(frame_result["answers"]))
        out["answers"] = merged
        out["outcome"] = outcome_or(frame_result.get("outcome"), "submitted")
        return out
    return {"answers": sorted_obj(locked), "outcome": "cancelled"}


def is_response_frame(frame: Any) -> bool:
    return (
        isinstance(frame, dict)
        and "method" not in frame
        and "id" in frame
        and ("result" in frame or "error" in frame)
    )


def is_not_shown(frame: Any) -> bool:
    error = frame.get("error") if isinstance(frame, dict) else None
    return isinstance(error, dict) and error.get("code") == NOT_SHOWN_CODE


def not_shown_result() -> dict:
    return {"value": json.dumps({"success": False, "error": NOT_SHOWN_MESSAGE})}


def dropped(reason: str) -> dict:
    return {"outcome": {"kind": "dropped", "reason": reason}}


def match_reply(inp: dict) -> dict:
    frame = inp.get("frame")
    rec = inp.get("open_request")
    transport = inp.get("frame_transport", "")
    if not is_response_frame(frame):
        return dropped("not_a_response")
    if not isinstance(rec, dict):
        return dropped("no_open_request")
    if frame.get("id") != rec.get("id"):
        return dropped("id_mismatch")
    if rec.get("status", "open") != "open":
        return dropped("already_settled")
    pinned = rec.get("pinned_transport", "")
    if pinned and pinned != transport:
        return dropped("foreign_transport")
    if is_not_shown(frame) and not pinned:
        declined = set(inp.get("declined_clients", []))
        if transport:
            declined.add(transport)
        clients = set(inp.get("answerable_clients", []))
        if clients and clients <= declined:
            return {"outcome": {"kind": "all_declined", "result": not_shown_result()}}
        return {"outcome": {"kind": "decline_recorded"}}
    if "error" in frame:
        error = frame["error"] if isinstance(frame["error"], dict) else {}
        code = error.get("code") if isinstance(error.get("code"), int) else None
        message = error.get("message") if isinstance(error.get("message"), str) else ""
        return {"outcome": {"kind": "errored", "code": code, "message": message}}
    result = copy.deepcopy(frame["result"]) if isinstance(frame.get("result"), dict) else {}
    if rec.get("qids"):
        result = sorted_obj(settle_batch(rec.get("locked", {}), result, None))
    return {"outcome": {"kind": "answered", "result": result}}


def snapshot(rec: dict) -> dict:
    params: dict[str, Any] = {"session_id": rec.get("sid", "")}
    for key, value in sorted_obj(rec.get("params", {})).items():
        params[key] = copy.deepcopy(value)
    locked = rec.get("locked")
    if isinstance(locked, dict) and locked:
        params["answers"] = sorted_obj(locked)
    return {"id": rec["id"], "method": rec["method"], "params": params}


def ordered(records: list[dict]) -> list[dict]:
    return sorted(records, key=lambda r: (r.get("created_seq", 0), r["id"]))


def open_requests(inp: dict) -> dict:
    selected = [
        r
        for r in inp.get("requests", [])
        if r.get("status", "open") == "open"
        and r.get("sid") == inp.get("sid")
        and can_replay(r.get("method", ""), r.get("params", {}))
    ]
    return {"entries": [snapshot(r) for r in ordered(selected)]}


def cancel(inp: dict) -> dict:
    targets = [
        r
        for r in inp.get("requests", [])
        if r.get("status", "open") == "open"
        and (inp.get("sid") is None or r.get("sid") == inp["sid"])
        and (inp.get("method") is None or r.get("method") == inp["method"])
    ]
    withdrawn, events = [], []
    for r in ordered(targets):
        result = None
        if r.get("qids"):
            result = settle_batch(r.get("locked", {}), None, "cancelled")
        withdrawn.append({"id": r["id"], "method": r["method"], "result": result})
        if not r.get("writing", False):
            events.append({"id": r["id"], "method": r["method"], "reason": inp["reason"]})
    return {"withdrawn": withdrawn, "events": events, "count": len(withdrawn)}


def timeout(inp: dict) -> dict:
    if inp.get("answered", False):
        return {"status": "answered", "exit": "return_result"}
    limit = inp.get("timeout_seconds")
    if limit is not None and inp.get("elapsed_seconds", 0) >= limit:
        return {"status": "expired", "exit": "emit_cancel_and_return_none"}
    return {"status": "open", "exit": "keep_waiting"}


MIRRORS = {
    "request_id": lambda inp: {"valid": request_id_valid(inp["id"])},
    "may_send": lambda inp: {
        "decision": (
            {"kind": "send", "frame": request_frame(inp["request_id"], inp["method"], inp["sid"], inp.get("params", {}))}
            if inp.get("transport_pinned") or (inp.get("client_capable") and inp.get("session_answerable"))
            else {
                "kind": "fail_closed",
                "reason": "session_unanswerable" if inp.get("client_capable") else "incapable",
            }
        )
    },
    "replayable": lambda inp: {"replayable": can_replay(inp.get("method", ""), inp.get("params", {}))},
    "match_reply": match_reply,
    "settle_batch": lambda inp: {
        "result": settle_batch(inp.get("locked", {}), inp.get("frame_result"), inp.get("ended"))
    },
    "cancel": cancel,
    "open_requests": open_requests,
    "timeout": timeout,
}


# --------------------------------------------------------------------------- #
# Cases
# --------------------------------------------------------------------------- #

def rec(
    rid: str,
    method: str,
    sid: str,
    seq: int,
    *,
    status: str = "open",
    params: dict | None = None,
    pinned: str = "",
    qids: list[str] | None = None,
    locked: dict | None = None,
    writing: bool = False,
) -> dict:
    return {
        "id": rid,
        "method": method,
        "sid": sid,
        "status": status,
        "params": copy.deepcopy(params if params is not None else {"session_id": sid}),
        "pinned_transport": pinned,
        "qids": list(qids or []),
        "locked": copy.deepcopy(locked or {}),
        "writing": writing,
        "created_seq": seq,
    }


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, kind: str, inp: dict) -> None:
        expected = MIRRORS[kind](inp)
        recorded.append({"name": name, "kind": kind, "input": inp, "expected": expected})

    # request id — srq-<12 lowercase hex>, never a client-minted integer.
    add("id_valid", "request_id", {"id": "srq-0123456789ab"})
    add("id_reject_uppercase", "request_id", {"id": "srq-0123456789AB"})
    add("id_reject_short", "request_id", {"id": "srq-abc"})
    add("id_reject_missing_prefix", "request_id", {"id": "0123456789ab"})

    # may_send — fail closed when incapable; pinned bypasses.
    send = {
        "request_id": "srq-000000000001",
        "method": "secret",
        "sid": "s1",
        "params": {"prompt": "key", "env_var": "API_KEY"},
        "client_capable": True,
        "session_answerable": True,
        "transport_pinned": False,
        "created_seq": 1,
    }
    add("may_send_capable", "may_send", send)
    add("may_send_incapable", "may_send", {**send, "client_capable": False})
    add("may_send_session_unanswerable", "may_send", {**send, "session_answerable": False})
    add(
        "may_send_pinned_bypasses_gate",
        "may_send",
        {**send, "client_capable": False, "session_answerable": False, "transport_pinned": True},
    )
    add(
        "may_send_frame_params_sorted",
        "may_send",
        {**send, "params": {"z": 2, "session_id": "override", "a": 1}},
    )

    # replay eligibility — live vault scripts never reach a reconnect snapshot.
    add("replay_vault_excluded", "replayable", {"method": "preview.act", "params": {"action": "vault"}})
    add("replay_ordinary_act", "replayable", {"method": "preview.act", "params": {"action": "click"}})
    add("replay_approval", "replayable", {"method": "approval", "params": {}})

    # match_reply — id correlation, no cross-answer, declines, errors, batch merge.
    open_approval = rec("srq-000000000001", "approval", "s1", 1)
    add(
        "reply_answered",
        "match_reply",
        {
            "frame": {"jsonrpc": "2.0", "id": "srq-000000000001", "result": {"choice": "once"}},
            "open_request": open_approval,
        },
    )
    add(
        "reply_error_settles_unanswered",
        "match_reply",
        {
            "frame": {"id": "srq-000000000001", "error": {"code": -32601, "message": "no handler"}},
            "open_request": open_approval,
        },
    )
    add(
        "reply_id_mismatch_dropped",
        "match_reply",
        {
            "frame": {"id": "srq-ffffffffffff", "result": {"choice": "once"}},
            "open_request": open_approval,
        },
    )
    add(
        "reply_no_open_request_dropped",
        "match_reply",
        {"frame": {"id": "srq-000000000001", "result": {}}, "open_request": None},
    )
    add(
        "reply_already_settled_dropped",
        "match_reply",
        {
            "frame": {"id": "srq-000000000001", "result": {"choice": "once"}},
            "open_request": {**open_approval, "status": "answered"},
        },
    )
    add(
        "reply_notification_is_not_an_answer",
        "match_reply",
        {
            "frame": {"id": "srq-000000000001", "method": "event", "params": {"type": "x"}},
            "open_request": open_approval,
        },
    )
    add(
        "reply_foreign_transport_dropped",
        "match_reply",
        {
            "frame": {"id": "srq-000000000001", "result": {"value": "pw"}},
            "open_request": rec("srq-000000000001", "sudo", "s1", 1, pinned="w1"),
            "frame_transport": "w2",
        },
    )
    add(
        "reply_pinned_owner_transport_accepted",
        "match_reply",
        {
            "frame": {"id": "srq-000000000001", "result": {"value": "pw"}},
            "open_request": rec("srq-000000000001", "sudo", "s1", 1, pinned="w1"),
            "frame_transport": "w1",
        },
    )
    preview = rec("srq-000000000002", "preview.read", "s1", 2)
    decline_frame = {"id": "srq-000000000002", "error": {"code": 4404}}
    add(
        "reply_decline_recorded",
        "match_reply",
        {
            "frame": decline_frame,
            "open_request": preview,
            "frame_transport": "w1",
            "answerable_clients": ["w1", "w2"],
            "declined_clients": [],
        },
    )
    add(
        "reply_all_declined",
        "match_reply",
        {
            "frame": decline_frame,
            "open_request": preview,
            "frame_transport": "w2",
            "answerable_clients": ["w1", "w2"],
            "declined_clients": ["w1"],
        },
    )
    add(
        "reply_batch_merges_locked_answers",
        "match_reply",
        {
            "frame": {"id": "srq-000000000003", "result": {"answers": {"q2": "no"}, "outcome": "weird"}},
            "open_request": rec(
                "srq-000000000003",
                "clarify",
                "s1",
                3,
                qids=["q1", "q2"],
                locked={"q1": "yes"},
            ),
        },
    )

    # settle_batch ladder.
    add("batch_ended_timed_out", "settle_batch", {"locked": {"q1": "yes"}, "frame_result": None, "ended": "timed_out"})
    add("batch_ended_unknown_becomes_cancelled", "settle_batch", {"locked": {"q1": "yes"}, "frame_result": None, "ended": "bogus"})
    add(
        "batch_frame_overrides_locks",
        "settle_batch",
        {"locked": {"q1": "yes"}, "frame_result": {"answers": {"q1": "no", "q2": "maybe"}, "outcome": "timed_out"}},
    )
    add("batch_empty_frame_cancels", "settle_batch", {"locked": {"q1": "yes"}, "frame_result": {}})

    # cancel — sid/method narrowing, writing gap, batch result.
    batch = rec("srq-000000000001", "clarify", "s1", 1, qids=["q1"], locked={"q1": "yes"})
    sudo = rec("srq-000000000002", "sudo", "s2", 2, pinned="w1", writing=True)
    tour = rec("srq-000000000003", "tour", "s2", 3)
    add(
        "cancel_by_sid",
        "cancel",
        {"requests": [batch, sudo, tour], "sid": "s1", "method": None, "reason": "interrupted"},
    )
    add(
        "cancel_by_method_parks_writing_event",
        "cancel",
        {"requests": [batch, sudo, tour], "sid": None, "method": "sudo", "reason": "shutdown"},
    )
    add(
        "cancel_all",
        "cancel",
        {"requests": [tour, sudo, batch], "sid": None, "method": None, "reason": "session_closed"},
    )
    add(
        "cancel_ignores_settled",
        "cancel",
        {
            "requests": [{**tour, "status": "answered"}],
            "sid": None,
            "method": None,
            "reason": "timeout",
        },
    )

    # open_requests replay — replayable, unanswered, oldest first, locked answers restored.
    fresh = rec("srq-000000000003", "approval", "s1", 3, params={"session_id": "s1", "request_id": "ar-1"})
    old_locked = rec("srq-000000000001", "clarify", "s1", 1, qids=["q1"], locked={"q1": "yes"})
    middle = rec("srq-000000000002", "sudo", "s1", 2)
    vault = rec("srq-000000000004", "preview.act", "s1", 4, params={"session_id": "s1", "action": "vault"})
    answered = rec("srq-000000000005", "theme.pick", "s1", 5, status="answered")
    other = rec("srq-000000000006", "secret", "s2", 6)
    add(
        "open_requests_oldest_first",
        "open_requests",
        {"requests": [fresh, vault, other, answered, middle, old_locked], "sid": "s1"},
    )
    add("open_requests_empty", "open_requests", {"requests": [other], "sid": "s1"})

    # deadline — committed state, not wait()'s return value.
    add("timeout_answered", "timeout", {"answered": True, "elapsed_seconds": 10.0, "timeout_seconds": 300.0})
    add("timeout_expired", "timeout", {"answered": False, "elapsed_seconds": 300.0, "timeout_seconds": 300.0})
    add("timeout_zero_returns_immediately", "timeout", {"answered": False, "elapsed_seconds": 0.0, "timeout_seconds": 0.0})
    add("timeout_still_waiting", "timeout", {"answered": False, "elapsed_seconds": 5.0, "timeout_seconds": 300.0})
    add("timeout_none_waits_forever", "timeout", {"answered": False, "elapsed_seconds": 1e6, "timeout_seconds": None})

    names = [case["name"] for case in recorded]
    assert len(set(names)) == len(names), "duplicate case names"
    for case in recorded:
        assert case["kind"] in MIRRORS, case["kind"]
        assert MIRRORS[case["kind"]](case["input"]) == case["expected"], case["name"]
    return recorded


def build() -> dict:
    return {
        "schema": {
            "module": "gateway_server_requests",
            "request_id_prefix": SRQ_PREFIX,
            "request_id_hex_len": ID_HEX_LEN,
            "method_request_cancel": METHOD_REQUEST_CANCEL,
            "not_shown_code": NOT_SHOWN_CODE,
            "not_shown_message": NOT_SHOWN_MESSAGE,
            "cancel_reasons": CANCEL_REASONS,
            "statuses": STATUSES,
            "batch_outcomes": BATCH_OUTCOMES,
            "server_request_methods": SERVER_REQUEST_METHODS,
            "python_registered_methods": sorted(REGISTERED_METHODS),
            "case_kinds": list(MIRRORS),
            "note": "Pure server→client request decisions; injected clock-free facts, no envelopes, no I/O.",
        },
        "cases": cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases())} cases)")


if __name__ == "__main__":
    main()
