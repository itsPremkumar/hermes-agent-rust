"""Record server→client gateway event wire shapes from the real TUI contract (read-only).

The Rust port (`rust/hermes_backend/src/gateway_events.rs`) is a pure builder layer: every fact
is injected, nothing reads a socket, clock, env, filesystem or session. This generator makes the
fixture from the authoritative Python declarations and emitters:

* ``tui_gateway.contracts.events`` — the Pydantic payload models (``GatewayReadyPayload``,
  ``SkinPayload``, ``MessageStartPayload``, ``MessageDeltaPayload``, ``MessageCompletePayload``).
  Their field order is asserted below so a contract edit fails generation loudly instead of
  silently re-pinning a stale shape.
* ``tui_gateway/ws.py`` — the literal first-frame emitter. Its key order is read from the source
  text (read-only) and asserted: the wire uses the emitter's order, which differs from the
  Pydantic model order for ``gateway.ready`` (``heartbeat`` before ``replay_epoch``).
* ``tui_gateway/server.py::event_frame`` / ``tui_gateway/event_replay.py::_stamp_event`` and
  ``gateway/session_events.py::publish`` — the params envelope key order and the per-session
  monotonic ``seq`` (starting at 1, absent on session-less frames).
* ``apps/desktop/src/lib/execution-authority.frames.json`` — captured canonical frames; the
  producer-owned ``message.complete`` extras (``content``/``admission_id``/``outcome``) and the
  ``session.updated`` receipt shape are taken from it.

Honest caveats: the inline WebSocket/stdio ready emitters are not callable without I/O, so their
dict order is reproduced from the source literal (asserted against it) rather than executed.
There is no real ``session.created`` emitter in this tree: that case reuses the captured
``session.updated`` receipt shape as a Phase-2 Rust addition. The optional ``message`` identity
(``id``/``role``/``content``) is a Rust payload extension; the current Python turn payloads do
not carry it. The skin failure case (``resolve_skin() == {}``) is not modelled.

Run with the pinned test python:
    <test python> migration/gen_gateway_events_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from tui_gateway.contracts.events import (  # noqa: E402
    GatewayReadyPayload,
    MessageCompletePayload,
    MessageDeltaPayload,
    MessageStartPayload,
    SkinPayload,
)

OUT = _REPO / "migration" / "fixtures" / "gateway_events.json"

# Freshness fact-shape allowlists. Every recorded case carries exactly these keys (missing or
# extra keys fail generation); comparisons use sorted() so set-derived order cannot change the
# verdict. The emitted JSON keeps the pinned Python insertion order. These are mirrored — not
# imported — by migration/test_gateway_events_parity.py so drift is caught.
FACT_KEYS: dict[str, tuple[str, ...]] = {
    "ready": (
        "transport",
        "authority_connection",
        "change_events",
        "skin_name",
        "heartbeat_capable",
        "replay_epoch",
    ),
    "message": (
        "event",
        "session_id",
        "previous_seq",
        "replay_epoch",
        "authority_epoch",
        "execution_generation",
        "admission_id",
        "message",
        "payload",
    ),
    "session": (
        "event",
        "session_id",
        "previous_seq",
        "replay_epoch",
        "authority_epoch",
        "execution_generation",
        "admission_id",
        "payload",
    ),
    "notification": (
        "event_type",
        "session_id",
        "previous_seq",
        "replay_epoch",
        "payload",
    ),
    "seq": ("previous", "has_session_id"),
    "authority": ("transport", "authority_connection"),
}
EXPECTED_KEYS: dict[str, tuple[str, ...]] = {
    "ready": ("wire", "session_authority", "heartbeat", "verdict"),
    "message": ("wire", "seq"),
    "session": ("wire", "seq"),
    "notification": ("wire", "seq"),
    "seq": ("seq",),
    "authority": ("enabled",),
}

# Asserted against the real Pydantic declarations below.
_CONTRACT_ORDER = {
    "skin": (
        "name", "description", "colors", "light_colors", "dark_colors", "branding",
        "banner_logo", "banner_hero", "tool_prefix", "help_header",
    ),
    "ready": ("skin", "change_events", "replay_epoch", "heartbeat", "session_authority"),
    "start": ("display_kind", "display_text", "notification_category", "text", "turn_id"),
    "delta": ("text", "rendered", "verbose", "turn_id", "segment", "offset"),
    "complete": (
        "text", "usage", "status", "reasoning", "warning", "response_previewed",
        "response_reused", "response_transformed", "billing", "failure_reason", "rendered",
        "error", "recoverable", "error_surface", "partial", "persisted_turn",
    ),
}

# The emitter's literal skin order (`change_watcher.skin_payload` ≈27-34). The generated model
# also declares `description` (default "") but the emitter never writes it; `customCSS` is
# emitter-only (OpenPayload extra).
_SKIN_WIRE_ORDER = (
    "name", "colors", "light_colors", "dark_colors", "branding", "banner_logo",
    "banner_hero", "tool_prefix", "help_header", "customCSS",
)
# Producer-owned extras on canonical `message.complete` (captured frame ≈96-104).
_COMPLETE_WIRE_ORDER = ("text", "content", "admission_id", "outcome") + _CONTRACT_ORDER["complete"]
# Session receipt fields mirrored one-for-one by Rust `SessionReceipt`.
_SESSION_RECEIPT_KEYS = (
    "session_id", "stored_session_id", "revision", "operation", "title", "status",
)


def _check_contract() -> None:
    """Pin the fixture to the real generated contract and the real emitter literal."""
    assert tuple(SkinPayload.model_fields) == _CONTRACT_ORDER["skin"]
    assert tuple(GatewayReadyPayload.model_fields) == _CONTRACT_ORDER["ready"]
    assert tuple(MessageStartPayload.model_fields) == _CONTRACT_ORDER["start"]
    assert tuple(MessageDeltaPayload.model_fields) == _CONTRACT_ORDER["delta"]
    assert tuple(MessageCompletePayload.model_fields) == _CONTRACT_ORDER["complete"]

    ws_source = (_REPO / "tui_gateway" / "ws.py").read_text(encoding="utf-8")
    marker = '"params": {"type": "gateway.ready", "payload": {'
    assert marker in ws_source, "ws.py ready emitter moved"
    block = ws_source[ws_source.index(marker) + len(marker):][:400]
    emitter_keys = re.findall(r'"([a-z_]+)":', block)
    assert tuple(emitter_keys[:4]) == ("skin", "change_events", "heartbeat", "replay_epoch"), emitter_keys
    assert '"session_authority": True' in block, block


def _check_shape(name: str, record: dict[str, Any]) -> None:
    """Guard the recorded fact/expected shapes against the allowlists."""
    kind = record["kind"]
    for label, allowlist in (("facts", FACT_KEYS[kind]), ("expected", EXPECTED_KEYS[kind])):
        actual = sorted(record[label])
        assert actual == sorted(allowlist), f"{name}: {label} keys {actual} != {sorted(allowlist)}"


def _frame_seq(previous: int | None, has_session_id: bool) -> int | None:
    """Mirror of `event_replay._stamp_event`: per-session monotonic, starting at 1."""
    return None if not has_session_id else (previous or 0) + 1


def _wire(params: dict[str, Any]) -> dict[str, Any]:
    return {"jsonrpc": "2.0", "method": "event", "params": params}


def _params(event_type: str, facts: dict[str, Any], payload: dict[str, Any], seq: int | None) -> dict[str, Any]:
    """Params key order from `gateway/session_events.py::publish` / `server.py::event_frame`."""
    out: dict[str, Any] = {}
    for key in ("authority_epoch", "execution_generation", "admission_id"):
        if facts.get(key) is not None:
            out[key] = facts[key]
    out["type"] = event_type
    if facts.get("session_id") is not None:
        out["session_id"] = facts["session_id"]
    out["payload"] = payload
    if facts.get("replay_epoch") is not None:
        out["replay_epoch"] = facts["replay_epoch"]
    if seq is not None:
        out["seq"] = seq
    return out


def _model_payload(model: Any, values: dict[str, Any]) -> dict[str, Any]:
    """Validate against the REAL Pydantic model, then emit only present keys in model order.

    Required fields keep an explicit ``null`` (message.delta's segment boundary); optional
    ``None`` fields are omitted, as the Python emitters do.
    """
    known = set(model.model_fields)
    validated = model.model_validate({key: value for key, value in values.items() if key in known})
    dumped = validated.model_dump(mode="json")
    out: dict[str, Any] = {}
    for key in model.model_fields:
        if key not in dumped:
            continue
        value = dumped[key]
        if value is None and not model.model_fields[key].is_required():
            continue
        out[key] = value
    return out


def _start_payload(facts: dict[str, Any]) -> dict[str, Any]:
    out = _model_payload(MessageStartPayload, facts["payload"])
    if facts["message"] is not None:
        out["message"] = facts["message"]
    return out


def _delta_payload(facts: dict[str, Any]) -> dict[str, Any]:
    out = _model_payload(MessageDeltaPayload, facts["payload"])
    if facts["message"] is not None:
        out["message"] = facts["message"]
    return out


def _complete_payload(facts: dict[str, Any]) -> dict[str, Any]:
    values = dict(facts["payload"])
    contract = _model_payload(MessageCompletePayload, values)
    merged = {**contract, **{key: values[key] for key in ("content", "admission_id", "outcome") if key in values}}
    out = {key: merged[key] for key in _COMPLETE_WIRE_ORDER if key in merged}
    if facts["message"] is not None:
        out["message"] = facts["message"]
    return out


def _session_payload(facts: dict[str, Any]) -> dict[str, Any]:
    assert set(facts["payload"]) <= set(_SESSION_RECEIPT_KEYS), facts["payload"]
    return {key: facts["payload"][key] for key in _SESSION_RECEIPT_KEYS if key in facts["payload"]}


def _ready_case(
    name: str,
    *,
    transport: str,
    authority_connection: bool,
    change_events: bool = True,
    heartbeat_capable: bool = True,
    skin_name: str = "default",
    replay_epoch: str = "epoch-1",
) -> dict[str, Any]:
    facts = {
        "transport": transport,
        "authority_connection": authority_connection,
        "change_events": change_events,
        "skin_name": skin_name,
        "heartbeat_capable": heartbeat_capable,
        "replay_epoch": replay_epoch,
    }
    authority = transport == "websocket" and authority_connection
    heartbeat = transport == "websocket" and heartbeat_capable
    verdict = "canonical" if authority else ("negotiated" if heartbeat else "legacy")

    skin = {key: (skin_name if key == "name" else {}) if key in ("name", "colors", "light_colors", "dark_colors", "branding") else "" for key in _SKIN_WIRE_ORDER}
    payload: dict[str, Any] = {"skin": skin, "change_events": change_events}
    if transport == "websocket":
        payload["heartbeat"] = heartbeat
    payload["replay_epoch"] = replay_epoch
    if authority:
        payload["session_authority"] = True
    return {
        "kind": "ready",
        "name": name,
        "facts": facts,
        "expected": {
            "wire": _wire({"type": "gateway.ready", "payload": payload}),
            "session_authority": True if authority else None,
            "heartbeat": heartbeat if transport == "websocket" else None,
            "verdict": verdict,
        },
    }


def _message_case(
    name: str,
    *,
    event: str,
    session_id: str = "sess-1",
    previous_seq: int | None = None,
    replay_epoch: str | None = None,
    authority_epoch: int | None = None,
    execution_generation: int | None = None,
    admission_id: str | None = None,
    message: dict[str, Any] | None = None,
    payload: dict[str, Any] | None = None,
) -> dict[str, Any]:
    facts = {
        "event": event,
        "session_id": session_id,
        "previous_seq": previous_seq,
        "replay_epoch": replay_epoch,
        "authority_epoch": authority_epoch,
        "execution_generation": execution_generation,
        "admission_id": admission_id,
        "message": message,
        "payload": payload or {},
    }
    seq = _frame_seq(previous_seq, True)
    builder = {
        "message.start": _start_payload,
        "message.delta": _delta_payload,
        "message.complete": _complete_payload,
    }[event]
    wire = _wire(_params(event, facts, builder(facts), seq))
    return {
        "kind": "message",
        "name": name,
        "facts": facts,
        "expected": {"wire": wire, "seq": seq},
    }


def _session_case(
    name: str,
    *,
    event: str,
    payload: dict[str, Any],
    session_id: str = "sess-1",
    previous_seq: int | None = None,
    replay_epoch: str | None = None,
    authority_epoch: int | None = None,
    execution_generation: int | None = None,
    admission_id: str | None = None,
) -> dict[str, Any]:
    facts = {
        "event": event,
        "session_id": session_id,
        "previous_seq": previous_seq,
        "replay_epoch": replay_epoch,
        "authority_epoch": authority_epoch,
        "execution_generation": execution_generation,
        "admission_id": admission_id,
        "payload": payload,
    }
    seq = _frame_seq(previous_seq, True)
    return {
        "kind": "session",
        "name": name,
        "facts": facts,
        "expected": {"wire": _wire(_params(event, facts, _session_payload(facts), seq)), "seq": seq},
    }


def _notification_case(
    name: str,
    *,
    event_type: str,
    payload: dict[str, Any],
    session_id: str | None,
    previous_seq: int | None = None,
    replay_epoch: str | None = None,
) -> dict[str, Any]:
    facts = {
        "event_type": event_type,
        "session_id": session_id,
        "previous_seq": previous_seq,
        "replay_epoch": replay_epoch,
        "payload": payload,
    }
    seq = _frame_seq(previous_seq, session_id is not None)
    return {
        "kind": "notification",
        "name": name,
        "facts": facts,
        "expected": {"wire": _wire(_params(event_type, facts, payload, seq)), "seq": seq},
    }


def _seq_case(name: str, previous: int | None, has_session_id: bool) -> dict[str, Any]:
    return {
        "kind": "seq",
        "name": name,
        "facts": {"previous": previous, "has_session_id": has_session_id},
        "expected": {"seq": _frame_seq(previous, has_session_id)},
    }


def _authority_case(name: str, transport: str, authority_connection: bool) -> dict[str, Any]:
    return {
        "kind": "authority",
        "name": name,
        "facts": {"transport": transport, "authority_connection": authority_connection},
        "expected": {"enabled": transport == "websocket" and authority_connection},
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        # ready (4): the load-bearing first frame, both transports, heartbeat gate.
        _ready_case("ready_ws_owner", transport="websocket", authority_connection=True, replay_epoch="epoch-ws"),
        _ready_case("ready_ws_listener", transport="websocket", authority_connection=False, replay_epoch="epoch-ws2", skin_name="mono"),
        _ready_case("ready_ws_no_heartbeat", transport="websocket", authority_connection=True, heartbeat_capable=False, replay_epoch="epoch-ws3"),
        _ready_case("ready_stdio", transport="stdio", authority_connection=True, replay_epoch="epoch-stdio"),
        # turn events (6): ordinary + automation start, streamed/boundary delta, plain + canonical complete.
        _message_case("start_plain", event="message.start"),
        _message_case(
            "start_automation",
            event="message.start",
            previous_seq=2,
            replay_epoch="epoch-turn",
            authority_epoch=1,
            execution_generation=3,
            admission_id="adm-3",
            message={"id": "m-start", "role": "assistant", "content": ""},
            payload={
                "display_kind": "background_process",
                "display_text": "Background job finished",
                "notification_category": "diagnostic",
                "text": "",
                "turn_id": "turn-3",
            },
        ),
        _message_case(
            "delta_text",
            event="message.delta",
            previous_seq=4,
            payload={"text": "Hel", "rendered": "Hel", "turn_id": "turn-3", "segment": 2, "offset": 3},
        ),
        _message_case(
            "delta_boundary",
            event="message.delta",
            previous_seq=5,
            payload={"text": None},
        ),
        _message_case("complete_plain", event="message.complete", previous_seq=6, payload={"text": "final", "status": "complete"}),
        _message_case(
            "complete_canonical",
            event="message.complete",
            previous_seq=7,
            replay_epoch="epoch-turn",
            authority_epoch=1,
            execution_generation=3,
            admission_id="adm-3",
            payload={
                "text": "answer:epoch1",
                "content": "answer:epoch1",
                "admission_id": "adm-3",
                "outcome": "completed",
                "status": "complete",
            },
        ),
        # session lifecycle (2): captured rename receipt + the Phase-2 Rust-only create receipt.
        _session_case(
            "session_updated_rename",
            event="session.updated",
            previous_seq=5,
            replay_epoch="epoch-mut",
            payload={"session_id": "sess-1", "revision": 3, "operation": "rename", "title": "Renamed while idle"},
        ),
        _session_case(
            "session_created_receipt",
            event="session.created",
            payload={"session_id": "sess-2", "stored_session_id": "sess-2", "revision": 1, "operation": "create", "title": "New chat"},
        ),
        # generic envelope (2): session-less broadcast and a session-scoped notice.
        _notification_case("notice_global", event_type="notice", payload={"message": "capabilities refreshed"}, session_id=None),
        _notification_case(
            "notification_show_session",
            event_type="notification.show",
            payload={"text": "Low disk", "level": "warn", "kind": "sticky", "ttl_ms": 5000},
            session_id="sess-1",
            previous_seq=9,
        ),
        # seq allocator (4): both axes of the monotonic helper.
        _seq_case("seq_first", None, True),
        _seq_case("seq_next", 3, True),
        _seq_case("seq_global_none", None, False),
        _seq_case("seq_global_with_previous", 3, False),
        # authority decision (3): stdio / unbound WS / authority WS.
        _authority_case("authority_stdio", "stdio", True),
        _authority_case("authority_ws_unbound", "websocket", False),
        _authority_case("authority_ws_owner", "websocket", True),
    ]
    assert len(cases) == 21, len(cases)
    assert len({case["name"] for case in cases}) == len(cases)
    for case in cases:
        _check_shape(case["name"], case)
    return cases


def main() -> None:
    _check_contract()
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
