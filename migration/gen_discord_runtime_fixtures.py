"""Record deterministic Discord *runtime* cases for the F7 adapter slice.

Mirrors ``gen_telegram_runtime_fixtures.py`` for the SECOND real adapter wired over
a fake transport seam: ``DiscordAdapter`` in ``rust/hermes_backend/src/
gateway_runtime.rs``. It reads only local source:

* the pinned pure helper ``plugins.platforms.discord.adapter::_clean_discord_id``
  (called with literal channel ids), and
* the committed ``gateway_adapters.json`` contract mirror (discord field names).

No network, no credentials, no user state, no live discord.py client. Writes
``migration/fixtures/discord_runtime.json``; the Rust replay lives in
``rust/hermes_backend/tests/discord_runtime_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_discord_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from plugins.platforms.discord.adapter import _clean_discord_id  # noqa: E402

FIXTURE = _REPO / "migration" / "fixtures" / "discord_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

DISCORD_ID_HELPER = "plugins.platforms.discord.adapter:_clean_discord_id"
DEFAULT_SCOPE = "default"
CHAT_ID_KEYS = {"chat_id", "chatId", "channel", "room_id"}

# Literal Discord MESSAGE_CREATE events: (message id, raw channel id, content,
# author id, author username). Channel ids exercise bare, mention, forum-mention,
# prefixed and whitespace forms of the pinned id normalizer.
EVENTS: list[tuple[str, str, str, str, str]] = [
    ("m1", "chan-100", "hello", "u1", "alice"),
    ("m2", "<@200>", "ping", "u2", "bob"),
    ("m3", "<@!300>", "help", "u3", "carol"),
    ("m4", "user:400", "deploy", "u4", "dave"),
    ("m5", "  500  ", "status", "u5", "erin"),
]


def _mirror() -> dict[str, Any]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return next(record for record in doc["adapters"] if record["name"] == "discord")


def _event(
    message_id: str, channel_id: str, content: str, author_id: str, author_name: str
) -> dict[str, Any]:
    """Literal MESSAGE_CREATE with the fields the Rust normalizer reads."""
    return {
        "type": "MESSAGE_CREATE",
        "message": {
            "id": message_id,
            "channel_id": channel_id,
            "guild_id": "g1",
            "content": content,
            "author": {"id": author_id, "username": author_name, "bot": False},
        },
    }


def _inbound_case(event: dict[str, Any], mirror: dict[str, Any]) -> dict[str, Any]:
    message = event["message"]
    normalized_channel_id = str(_clean_discord_id(message["channel_id"]))
    return {
        "kind": "inbound",
        "name": f"message-{message['id']}",
        "adapter": "discord",
        "event": event,
        "normalized": {
            "adapter": "discord",
            "transport": "websocket",
            "field_names": mirror["inbound"]["message_fields"],
            "probe_helper": DISCORD_ID_HELPER,
            "probe_output": normalized_channel_id,
            "message_id": message["id"],
        },
    }


def _payload_for(fields: list[str], chat_id: str, content: str) -> dict[str, str]:
    """Deterministic payload from the contract's payload FIELD NAMES (no provider data).

    Discord's contract payload fields (content/message_ids/reference) carry no
    chat-id key, so every field holds content; the channel id is carried into the
    transport call separately (injected from ``message.chat_id``).
    """
    return {field: chat_id if field in CHAT_ID_KEYS else content for field in fields}


def _outbound_case(event: dict[str, Any], mirror: dict[str, Any]) -> dict[str, Any]:
    message = event["message"]
    channel_id = str(_clean_discord_id(message["channel_id"]))
    content = message["content"]
    outbound = {
        "adapter": "discord",
        "chat_id": channel_id,
        "content": content,
        "target_profile": DEFAULT_SCOPE,
    }
    fields = mirror["outbound"]["payload_fields"]
    return {
        "kind": "outbound",
        "name": f"send-{message['id']}",
        "adapter": "discord",
        "message": outbound,
        "payload_fields": fields,
        "payload": _payload_for(fields, outbound["chat_id"], outbound["content"]),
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
        "generated_by": "migration/gen_discord_runtime_fixtures.py",
        "note": (
            "F7 Discord runtime slice: ONE real adapter over a fake websocket/REST "
            "transport seam. Literal MESSAGE_CREATE events are normalized by the pinned "
            f"pure helper {DISCORD_ID_HELPER}; payload values are deterministic "
            "stand-ins from the contract's payload field names. No network, credential "
            "or live Discord API (PARTIAL)."
        ),
        "default_scope": DEFAULT_SCOPE,
        "id_helper": DISCORD_ID_HELPER,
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
