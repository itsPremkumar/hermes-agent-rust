"""Record deterministic Slack *runtime* cases for the F7 adapter slice.

Mirrors ``gen_telegram_runtime_fixtures.py`` / ``gen_discord_runtime_fixtures.py``
for the THIRD real adapter wired over a fake transport seam: ``SlackAdapter`` in
``rust/hermes_backend/src/gateway_runtime.rs``. It reads only local source:

* the pinned pure helper ``plugins.platforms.slack.adapter::
  _extract_text_from_slack_blocks`` (called with literal Block Kit ``blocks``), and
* the committed ``gateway_adapters.json`` contract mirror (slack field names).

No network, no credentials, no user state, no live Slack WebClient / Socket Mode
connection. Writes ``migration/fixtures/slack_runtime.json``; the Rust replay lives
in ``rust/hermes_backend/tests/slack_runtime_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_slack_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from plugins.platforms.slack.adapter import _extract_text_from_slack_blocks  # noqa: E402

FIXTURE = _REPO / "migration" / "fixtures" / "slack_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

SLACK_TEXT_HELPER = "plugins.platforms.slack.adapter:_extract_text_from_slack_blocks"
DEFAULT_SCOPE = "default"
CHAT_ID_KEYS = {"chat_id", "chatId", "channel", "room_id"}

# Literal Slack event envelopes: (ts, channel, user, event type, flat text, sections).
# ``sections`` are literal rich_text_section inline text nodes; they exercise one
# node, several concatenated nodes, two newline-separated sections and a trailing
# whitespace form of the pinned pure helper (tables/quotes need the live renderer).
EVENTS: list[tuple[str, str, str, str, str, tuple[tuple[str, ...], ...]]] = [
    ("1700000000.000001", "C100", "U100", "message", "hello team", (("hello team",),)),
    ("1700000000.000002", "C200", "U200", "app_mention", "<@BOT> ping", (("<@BOT> ping",),)),
    ("1700000000.000003", "D300", "U300", "message", "deploy now", (("deploy ", "now"),)),
    ("1700000000.000004", "C400", "U400", "message", "line one\nline two",
     (("line one",), ("line two",))),
    ("1700000000.000005", "C500", "U500", "message", "rolled back", (("rolled back   ",),)),
]


def _mirror() -> dict[str, Any]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return next(record for record in doc["adapters"] if record["name"] == "slack")


def _blocks(*sections: tuple[str, ...]) -> list[dict[str, Any]]:
    """Literal rich_text blocks with one rich_text_section per ``sections`` entry."""
    return [{
        "type": "rich_text",
        "elements": [
            {
                "type": "rich_text_section",
                "elements": [{"type": "text", "text": node} for node in section],
            }
            for section in sections
        ],
    }]


def _event(
    ts: str,
    channel: str,
    user: str,
    event_type: str,
    text: str,
    sections: tuple[tuple[str, ...], ...],
) -> dict[str, Any]:
    """Literal Socket Mode ``event_callback`` envelope with the fields the Rust normalizer reads."""
    return {
        "type": "event_callback",
        "event": {
            "type": event_type,
            "channel": channel,
            "user": user,
            "text": text,
            "ts": ts,
            "blocks": _blocks(*sections),
        },
    }


def _rendered_text(event: dict[str, Any]) -> str:
    """The real deterministic output of the pinned pure helper for this event's blocks."""
    return str(_extract_text_from_slack_blocks(event["event"]["blocks"]))


def _inbound_case(event: dict[str, Any], mirror: dict[str, Any]) -> dict[str, Any]:
    message = event["event"]
    return {
        "kind": "inbound",
        "name": f"event-{message['ts']}",
        "adapter": "slack",
        "event": event,
        "normalized": {
            "adapter": "slack",
            "transport": mirror["transport"],
            "field_names": mirror["inbound"]["message_fields"],
            "probe_helper": SLACK_TEXT_HELPER,
            "probe_output": _rendered_text(event),
            "message_id": message["ts"],
        },
    }


def _payload_for(fields: list[str], chat_id: str, content: str) -> dict[str, str]:
    """Deterministic payload from the contract's payload FIELD NAMES (no provider data).

    Slack's ``channel`` field carries the injected chat id; ``text`` and ``mrkdwn``
    carry the normalized content.
    """
    return {field: chat_id if field in CHAT_ID_KEYS else content for field in fields}


def _outbound_case(event: dict[str, Any], mirror: dict[str, Any]) -> dict[str, Any]:
    message = event["event"]
    outbound = {
        "adapter": "slack",
        "chat_id": message["channel"],
        "content": _rendered_text(event),
        "target_profile": DEFAULT_SCOPE,
    }
    fields = mirror["outbound"]["payload_fields"]
    return {
        "kind": "outbound",
        "name": f"send-{message['ts']}",
        "adapter": "slack",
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
        "generated_by": "migration/gen_slack_runtime_fixtures.py",
        "note": (
            "F7 Slack runtime slice: a THIRD real adapter over a fake Socket Mode / "
            "Web API transport seam. Literal event_callback envelopes are normalized "
            f"by the pinned pure helper {SLACK_TEXT_HELPER}; payload values are "
            "deterministic stand-ins from the contract's payload field names. No "
            "network, credential or live Slack API (PARTIAL)."
        ),
        "default_scope": DEFAULT_SCOPE,
        "text_helper": SLACK_TEXT_HELPER,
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
