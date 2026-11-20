"""Record deterministic Telegram *runtime* cases for the F7 adapter slice.

Unlike ``gen_gateway_runtime_fixtures.py`` (which records probe-only normalization
for all eight adapters), this generator records the ONE real adapter wired over a
fake HTTP transport seam: ``TelegramAdapter`` in ``rust/hermes_backend/src/
gateway_runtime.rs``. It reads only local source:

* the pinned pure helper ``plugins.platforms.telegram.telegram_ids::
  normalize_telegram_chat_id`` (called with literal chat ids), and
* the committed ``gateway_adapters.json`` contract mirror (telegram field names).

No network, no credentials, no user state, no live python-telegram-bot client.
Writes ``migration/fixtures/telegram_runtime.json``; the Rust replay lives in
``rust/hermes_backend/tests/telegram_runtime_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_telegram_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from plugins.platforms.telegram.telegram_ids import normalize_telegram_chat_id  # noqa: E402

FIXTURE = _REPO / "migration" / "fixtures" / "telegram_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

TELEGRAM_CHAT_ID_HELPER = "plugins.platforms.telegram.telegram_ids:normalize_telegram_chat_id"
DEFAULT_SCOPE = "default"
CHAT_ID_KEYS = {"chat_id", "chatId", "channel", "room_id"}

# Literal Telegram updates: (update_id, raw chat id, text, chat type, user id, user name).
# Chat ids exercise numeric, negative channel, @username, whitespace and legacy forms.
EVENTS: list[tuple[int, Any, str, str, int, str]] = [
    (1, 12345, "hello", "private", 7, "Ada"),
    (2, -1001234567890, "broadcast", "supergroup", 8, "Channel"),
    (3, "@my_channel", "public group ping", "group", 9, "Grace"),
    (4, " 67890 ", "spaced numeric id", "private", 10, "Lin"),
    (5, "@abc", "legacy handle", "private", 11, "Bob"),
]


def _mirror() -> dict[str, Any]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return next(record for record in doc["adapters"] if record["name"] == "telegram")


def _event(update_id: int, chat_id: Any, text: str, chat_type: str, user_id: int, user_name: str) -> dict[str, Any]:
    """Literal update with the three fields the Rust normalizer reads."""
    return {
        "update_id": update_id,
        "message": {
            "message_id": update_id + 100,
            "chat": {"id": chat_id, "type": chat_type},
            "from": {"id": user_id, "first_name": user_name},
            "text": text,
        },
    }


def _inbound_case(event: dict[str, Any], mirror: dict[str, Any]) -> dict[str, Any]:
    chat_id = event["message"]["chat"]["id"]
    normalized_chat_id = str(normalize_telegram_chat_id(chat_id))
    return {
        "kind": "inbound",
        "name": f"update-{event['update_id']}",
        "adapter": "telegram",
        "event": event,
        "normalized": {
            "adapter": "telegram",
            "transport": "http",
            "field_names": mirror["inbound"]["message_fields"],
            "probe_helper": TELEGRAM_CHAT_ID_HELPER,
            "probe_output": normalized_chat_id,
            "message_id": str(event["update_id"]),
        },
    }


def _payload_for(fields: list[str], chat_id: str, content: str) -> dict[str, str]:
    """Deterministic payload from the contract's payload FIELD NAMES (no provider data)."""
    return {field: chat_id if field in CHAT_ID_KEYS else content for field in fields}


def _outbound_case(event: dict[str, Any], mirror: dict[str, Any]) -> dict[str, Any]:
    chat_id = event["message"]["chat"]["id"]
    normalized_chat_id = str(normalize_telegram_chat_id(chat_id))
    text = event["message"]["text"]
    message = {
        "adapter": "telegram",
        "chat_id": normalized_chat_id,
        "content": text,
        "target_profile": DEFAULT_SCOPE,
    }
    fields = mirror["outbound"]["payload_fields"]
    return {
        "kind": "outbound",
        "name": f"send-{event['update_id']}",
        "adapter": "telegram",
        "message": message,
        "payload_fields": fields,
        "payload": _payload_for(fields, message["chat_id"], message["content"]),
    }


def build_fixture() -> dict[str, Any]:
    mirror = _mirror()
    events = [_event(*row) for row in EVENTS]
    cases: list[dict[str, Any]] = []
    cases.extend(_inbound_case(event, mirror) for event in events)
    cases.extend(_outbound_case(event, mirror) for event in events)
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    return {
        "generated_by": "migration/gen_telegram_runtime_fixtures.py",
        "note": (
            "F7 Telegram runtime slice: ONE real adapter over a fake HTTP transport seam. "
            "Literal updates are normalized by the pinned pure helper "
            f"{TELEGRAM_CHAT_ID_HELPER}; payload values are deterministic stand-ins from "
            "the contract's payload field names. No network, credential or live Telegram "
            "API (PARTIAL)."
        ),
        "default_scope": DEFAULT_SCOPE,
        "chat_id_helper": TELEGRAM_CHAT_ID_HELPER,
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
