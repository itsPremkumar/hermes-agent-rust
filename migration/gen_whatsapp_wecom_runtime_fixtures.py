"""Record deterministic WhatsApp + WeCom *runtime* cases for the F7 adapter slice.

This mirrors ``gen_telegram_runtime_fixtures.py`` for the other two real adapters
added to ``rust/hermes_backend/src/gateway_runtime.rs``: ``WhatsAppAdapter`` over a
fake HTTP transport seam and ``WeComAdapter`` over a fake WebSocket transport seam.
It reads only local source:

* the pinned pure helpers
  ``gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id``
  and ``plugins.platforms.wecom.adapter:_normalize_entry`` (called with literal ids),
* the committed ``gateway_adapters.json`` contract mirror (field names and payload
  field names) for the ``whatsapp`` and ``wecom`` rows.

No network, no credentials, no user state, no live WhatsApp bridge / WeCom client.
Writes ``migration/fixtures/whatsapp_wecom_runtime.json``; the Rust replay lives in
``rust/hermes_backend/tests/whatsapp_wecom_runtime_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_whatsapp_wecom_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from gateway.platforms.whatsapp_common import WhatsAppBehaviorMixin  # noqa: E402
from plugins.platforms.wecom.adapter import _normalize_entry as wecom_normalize_entry  # noqa: E402

FIXTURE = _REPO / "migration" / "fixtures" / "whatsapp_wecom_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

WHATSAPP_ID_HELPER = (
    "gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id"
)
WECOM_ENTRY_HELPER = "plugins.platforms.wecom.adapter:_normalize_entry"
DEFAULT_SCOPE = "default"
CHAT_ID_KEYS = {"chat_id", "chatId", "channel", "room_id"}

# Literal WhatsApp messages: (id, from, body, type, chatId, timestamp).
# Senders exercise device-qualified ids, bare ids, LID forms, whitespace and the
# broadcast form so the pure helper's byte-exact normalization is actually tested.
WHATSAPP_EVENTS: list[tuple[str, str, str, str, str, int]] = [
    ("w1", "12345:2@s.whatsapp.net", "hello", "chat", "12345@s.whatsapp.net", 1),
    ("w2", "12345@s.whatsapp.net", "ping", "chat", "12345@s.whatsapp.net", 2),
    ("w3", "67890:5@lid", "broadcast", "group", "67890@lid", 3),
    ("w4", " :7@lid ", "spaced", "chat", "@lid", 4),
    ("w5", "status@broadcast", "status", "status", "status@broadcast", 5),
]

# Literal WeCom messages: (msgid, from.id, from.name, chatid, msgtype, text.content).
# Senders exercise the wecom/user/group prefixes, case-insensitivity, nested spaces
# and a plain id so the pure helper's byte-exact normalization is actually tested.
WECOM_EVENTS: list[tuple[str, str, str, str, str, str]] = [
    ("wc1", "wecom:user:foo", "Foo", "c1", "text", "hello"),
    ("wc2", "user:alice", "Alice", "c2", "text", "ping"),
    ("wc3", "GROUP:bar", "Bar", "g1", "text", "group ping"),
    ("wc4", "  wecom:  user:bob  ", "Bob", "c4", "text", "spaced"),
    ("wc5", "WECOM:GROUP:XyZ", "XyZ", "g3", "text", "mixed case"),
]


# --------------------------------------------------------------------------- #
# Fixture assembly
# --------------------------------------------------------------------------- #
def _mirror() -> dict[str, dict[str, Any]]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return {record["name"]: record for record in doc["adapters"]}


def _whatsapp_event(
    message_id: str,
    sender: str,
    body: str,
    type_: str,
    chat_id: str,
    timestamp: int,
) -> dict[str, Any]:
    """Literal event with the five fields the Rust normalizer reads."""
    return {
        "id": message_id,
        "from": sender,
        "body": body,
        "type": type_,
        "chatId": chat_id,
        "timestamp": timestamp,
    }


def _wecom_event(
    msgid: str,
    sender_id: str,
    sender_name: str,
    chatid: str,
    msgtype: str,
    content: str,
) -> dict[str, Any]:
    """Literal event with the five fields the Rust normalizer reads."""
    return {
        "msgid": msgid,
        "from": {"id": sender_id, "name": sender_name},
        "chatid": chatid,
        "msgtype": msgtype,
        "text": {"content": content},
    }


def _payload_for(fields: list[str], chat_id: str, content: str) -> dict[str, str]:
    """Deterministic payload from the contract's payload FIELD NAMES (no provider data)."""
    return {field: chat_id if field in CHAT_ID_KEYS else content for field in fields}


def _inbound_case(
    adapter: str,
    name: str,
    event: dict[str, Any],
    mirror: dict[str, dict[str, Any]],
    helper: str,
    normalized_sender: str,
    message_id: str,
) -> dict[str, Any]:
    return {
        "kind": "inbound",
        "name": name,
        "adapter": adapter,
        "event": event,
        "normalized": {
            "adapter": adapter,
            "transport": mirror[adapter]["transport"],
            "field_names": mirror[adapter]["inbound"]["message_fields"],
            "probe_helper": helper,
            "probe_output": normalized_sender,
            "message_id": message_id,
        },
    }


def _outbound_case(
    adapter: str,
    name: str,
    chat_id: str,
    content: str,
    mirror: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    message = {
        "adapter": adapter,
        "chat_id": chat_id,
        "content": content,
        "target_profile": DEFAULT_SCOPE,
    }
    fields = mirror[adapter]["outbound"]["payload_fields"]
    return {
        "kind": "outbound",
        "name": name,
        "adapter": adapter,
        "message": message,
        "payload_fields": fields,
        "payload": _payload_for(fields, chat_id, content),
    }


def build_fixture() -> dict[str, Any]:
    mirror = _mirror()
    cases: list[dict[str, Any]] = []

    for message_id, sender, body, type_, chat_id, _timestamp in WHATSAPP_EVENTS:
        normalized_sender = str(WhatsAppBehaviorMixin._normalize_whatsapp_id(sender))
        cases.append(
            _inbound_case(
                "whatsapp",
                f"wa-{message_id}",
                _whatsapp_event(message_id, sender, body, type_, chat_id, _timestamp),
                mirror,
                WHATSAPP_ID_HELPER,
                normalized_sender,
                message_id,
            )
        )
        cases.append(
            _outbound_case("whatsapp", f"wa-send-{message_id}", chat_id, body, mirror)
        )

    for msgid, sender_id, sender_name, chatid, _msgtype, content in WECOM_EVENTS:
        normalized_sender = str(wecom_normalize_entry(sender_id))
        cases.append(
            _inbound_case(
                "wecom",
                f"wc-{msgid}",
                _wecom_event(msgid, sender_id, sender_name, chatid, _msgtype, content),
                mirror,
                WECOM_ENTRY_HELPER,
                normalized_sender,
                msgid,
            )
        )
        cases.append(
            _outbound_case("wecom", f"wc-send-{msgid}", chatid, content, mirror)
        )

    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    return {
        "generated_by": "migration/gen_whatsapp_wecom_runtime_fixtures.py",
        "note": (
            "F7 WhatsApp + WeCom runtime slices: TWO real adapters over fake transport "
            "seams. Literal ids are normalized by the pinned pure helpers "
            f"{WHATSAPP_ID_HELPER} and {WECOM_ENTRY_HELPER}; payload values are "
            "deterministic stand-ins from the contract's payload field names. No "
            "network, credential or live API (PARTIAL)."
        ),
        "default_scope": DEFAULT_SCOPE,
        "whatsapp_id_helper": WHATSAPP_ID_HELPER,
        "wecom_entry_helper": WECOM_ENTRY_HELPER,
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
