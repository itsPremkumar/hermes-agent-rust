"""Record deterministic Relay *runtime* cases for the F7 adapter slice.

Mirrors ``gen_feishu_runtime_fixtures.py`` for the EIGHTH and final real adapter
wired over a fake transport seam: ``RelayAdapter`` in
``rust/hermes_backend/src/gateway_runtime.rs``. It reads only local source:

* the pinned pure helper ``gateway.relay.ws_transport:_event_from_wire`` (called
  with literal wire events; its ``.text`` is recorded as the normalization
  output), and
* the committed ``gateway_adapters.json`` contract mirror (relay field names).

No network, no credential, no user state and no live Nous hosted-relay service.
The literal events exercise the fields the Rust normalizer reads: ``message_id``,
``text``, ``message_type`` and ``source.chat_id``. Outbound payload values are
deterministic stand-ins derived from the contract's payload FIELD NAMES — the
live ``_draft_frame`` builder needs adapter objects (`_with_scope`, format hints)
and a transport, so it remains PARTIAL. Writes
``migration/fixtures/relay_runtime.json``; the Rust replay lives in
``rust/hermes_backend/tests/relay_runtime_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_relay_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from gateway.relay.ws_transport import _event_from_wire

FIXTURE = _REPO / "migration" / "fixtures" / "relay_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

RELAY_WIRE_HELPER = "gateway.relay.ws_transport:_event_from_wire"
DEFAULT_SCOPE = "default"
CHAT_ID_KEYS = {"chat_id", "chatId", "channel", "room_id"}

# Literal relay wire events: (message_id, platform, chat_id, user_id, user_name,
# text, message_type). The source fields are valid ``gateway.config.Platform``
# values; the text strings are chosen so the pinned helper's `.text` is
# reproduced byte-for-byte by the small Rust pure projection (verbatim string),
# with no slash-command normalization (that helper only runs for Slack sources).
EVENTS: list[tuple[str, str, str, str, str, str, str]] = [
    ("m-relay-1", "discord", "C1", "U1", "alice", "hi", "text"),
    ("m-relay-2", "telegram", "-100200", "42", "Bob", "  padded text  ", "text"),
    (
        "m-relay-3",
        "whatsapp",
        "12345@s.whatsapp.net",
        "12345",
        "Carol",
        "deploy: now",
        "text",
    ),
    (
        "m-relay-4",
        "matrix",
        "!r:server",
        "@d:server",
        "Dave",
        "hello from relay",
        "text",
    ),
]


# --------------------------------------------------------------------------- #
# Fixture assembly
# --------------------------------------------------------------------------- #
def _mirror() -> dict[str, Any]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return next(record for record in doc["adapters"] if record["name"] == "relay")


def _event(
    message_id: str,
    platform: str,
    chat_id: str,
    user_id: str,
    user_name: str,
    text: str,
    message_type: str,
) -> dict[str, Any]:
    """Literal wire event with the fields the Rust normalizer reads."""
    return {
        "message_id": message_id,
        "text": text,
        "message_type": message_type,
        "source": {
            "platform": platform,
            "chat_id": chat_id,
            "chat_type": "dm",
            "user_id": user_id,
            "user_name": user_name,
        },
    }


def _normalized_text(event: dict[str, Any]) -> str:
    """Real deterministic output of the pinned pure helper (no live objects)."""
    return str(_event_from_wire(event).text)


def _payload_for(fields: list[str], chat_id: str, content: str) -> dict[str, str]:
    """Deterministic stand-in payload from the contract's payload FIELD NAMES."""
    return {field: chat_id if field in CHAT_ID_KEYS else content for field in fields}


def _inbound_case(
    event: dict[str, Any], mirror: dict[str, Any], text: str
) -> dict[str, Any]:
    return {
        "kind": "inbound",
        "name": f"message-{event['message_id']}",
        "adapter": "relay",
        "event": event,
        "normalized": {
            "adapter": "relay",
            "transport": mirror["transport"],
            "field_names": mirror["inbound"]["message_fields"],
            "probe_helper": RELAY_WIRE_HELPER,
            "probe_output": text,
            "message_id": event["message_id"],
        },
    }


def _outbound_case(
    event: dict[str, Any], mirror: dict[str, Any], text: str
) -> dict[str, Any]:
    chat_id = event["source"]["chat_id"]
    message = {
        "adapter": "relay",
        "chat_id": chat_id,
        "content": text,
        "target_profile": DEFAULT_SCOPE,
    }
    fields = mirror["outbound"]["payload_fields"]
    return {
        "kind": "outbound",
        "name": f"send-{event['message_id']}",
        "adapter": "relay",
        "message": message,
        "payload_fields": fields,
        "contract_payload_fields": fields,
        "payload": _payload_for(fields, chat_id, text),
    }


def build_fixture() -> dict[str, Any]:
    mirror = _mirror()
    cases: list[dict[str, Any]] = []
    for row in EVENTS:
        event = _event(*row)
        normalized = _normalized_text(event)
        cases.append(_inbound_case(event, mirror, normalized))
        cases.append(_outbound_case(event, mirror, normalized))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    return {
        "generated_by": "migration/gen_relay_runtime_fixtures.py",
        "note": (
            "F7 Relay runtime slice: the EIGHTH and final real adapter over a fake "
            f"websocket transport seam. Literal wire events are normalized by the "
            f"pinned pure helper {RELAY_WIRE_HELPER}; outbound carries the text plus "
            "the injected recipient/chat id through the contract payload fields. "
            "No network, credential or live hosted-relay service (PARTIAL)."
        ),
        "default_scope": DEFAULT_SCOPE,
        "normalizer_helper": RELAY_WIRE_HELPER,
        "counts": counts,
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {FIXTURE} ({len(fixture['cases'])} cases: {fixture['counts']})")


if __name__ == "__main__":
    main()
