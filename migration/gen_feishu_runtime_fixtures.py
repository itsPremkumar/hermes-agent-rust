"""Record deterministic Feishu *runtime* cases for the F7 adapter slice.

Mirrors ``gen_discord_runtime_fixtures.py`` for the SEVENTH real adapter wired over
a fake transport seam: ``FeishuAdapter`` in ``rust/hermes_backend/src/
gateway_runtime.rs``. It reads only local source:

* the pinned pure helper ``plugins.platforms.feishu.adapter:normalize_feishu_message``
  (called with literal ``message_type="text"`` / ``raw_content`` and its
  ``.text_content`` recorded — the same probe the contract fixture uses), and
* the committed ``gateway_adapters.json`` contract mirror (feishu field names).

No network, no credentials, no user state and no live lark-oapi client. Only the
plain-text normalization path is recorded; mention rendering (`<at ...>` tags),
post/image/card branches and the live SDK are intentionally out of scope (PARTIAL).
Writes ``migration/fixtures/feishu_runtime.json``; the Rust replay lives in
``rust/hermes_backend/tests/feishu_runtime_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_feishu_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from plugins.platforms.feishu.adapter import normalize_feishu_message  # noqa: E402

FIXTURE = _REPO / "migration" / "fixtures" / "feishu_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

FEISHU_NORMALIZER_HELPER = "plugins.platforms.feishu.adapter:normalize_feishu_message"
DEFAULT_SCOPE = "default"
MSG_TYPE = "text"

# Literal Feishu message events: (message_id, chat_id, sender.id, sender.name,
# content_type, raw_content). The raw content strings are chosen so the pinned
# helper's `.text_content` is reproduced byte-for-byte by the small Rust pure
# projection (JSON object -> "text", `@_all` -> `@all`, trim): no `<at>` mention
# placeholders, no multi-space/tab collapsing and no non-object JSON.
EVENTS: list[tuple[str, str, str, str, str, str]] = [
    ("om1", "oc1", "ou1", "Alice", "text", '{"text":"hi"}'),
    ("om2", "oc2", "ou2", "Bob", "text", '{"text":"hello world"}'),
    ("om3", "oc3", "ou3", "Carol", "text", '{"text":"hi @_all"}'),
    ("om4", "oc4", "ou4", "Dave", "text", '{"text":"line1\\nline2"}'),
    ("om5", "oc5", "ou5", "Erin", "text", "plain text"),
    ("om6", "oc6", "ou6", "Frank", "text", '{"text":"  padded  "}'),
    ("om7", "oc7", "ou7", "Grace", "text", '{"text":"deploy: now"}'),
    ("om8", "oc8", "ou8", "Heidi", "text", '{"text":"welcome @_all!"}'),
]


# --------------------------------------------------------------------------- #
# Fixture assembly
# --------------------------------------------------------------------------- #
def _mirror() -> dict[str, Any]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return next(record for record in doc["adapters"] if record["name"] == "feishu")


def _event(
    message_id: str,
    chat_id: str,
    sender_id: str,
    sender_name: str,
    content_type: str,
    content: str,
) -> dict[str, Any]:
    """Literal event with the five fields the Rust normalizer reads."""
    return {
        "message_id": message_id,
        "chat_id": chat_id,
        "sender": {"id": sender_id, "name": sender_name},
        "content_type": content_type,
        "content": content,
    }


def _normalized_text(content_type: str, content: str) -> str:
    """Real deterministic output of the pinned pure helper (no live objects)."""
    return str(
        normalize_feishu_message(message_type=content_type, raw_content=content).text_content
    )


def _inbound_case(
    event: dict[str, Any], mirror: dict[str, Any], normalized_text: str
) -> dict[str, Any]:
    return {
        "kind": "inbound",
        "name": f"message-{event['message_id']}",
        "adapter": "feishu",
        "event": event,
        "normalized": {
            "adapter": "feishu",
            "transport": mirror["transport"],
            "field_names": mirror["inbound"]["message_fields"],
            "probe_helper": FEISHU_NORMALIZER_HELPER,
            "probe_output": normalized_text,
            "message_id": event["message_id"],
        },
    }


def _outbound_case(
    event: dict[str, Any], mirror: dict[str, Any], content: str
) -> dict[str, Any]:
    message = {
        "adapter": "feishu",
        "chat_id": event["chat_id"],
        "content": content,
        "target_profile": DEFAULT_SCOPE,
    }
    # The pinned `_build_outbound_payload` returns (msg_type, json {"text": content});
    # the Rust pure builder folds both into one payload object and carries chat_id to
    # the transport seam separately (the contract payload has no chat-id key).
    payload = {"msg_type": MSG_TYPE, "text": content}
    return {
        "kind": "outbound",
        "name": f"send-{event['message_id']}",
        "adapter": "feishu",
        "message": message,
        "payload_fields": ["msg_type", "text"],
        "contract_payload_fields": mirror["outbound"]["payload_fields"],
        "msg_type": MSG_TYPE,
        "payload": payload,
    }


def build_fixture() -> dict[str, Any]:
    mirror = _mirror()
    cases: list[dict[str, Any]] = []
    for row in EVENTS:
        event = _event(*row)
        normalized_text = _normalized_text(event["content_type"], event["content"])
        cases.append(_inbound_case(event, mirror, normalized_text))
        cases.append(_outbound_case(event, mirror, normalized_text))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    return {
        "generated_by": "migration/gen_feishu_runtime_fixtures.py",
        "note": (
            "F7 Feishu runtime slice: ONE real adapter over a fake websocket transport "
            f"seam. Literal text-path events are normalized by the pinned pure helper "
            f"{FEISHU_NORMALIZER_HELPER}; outbound folds the pinned (msg_type, text) "
            "shape into one payload with the chat id carried to the transport seam. "
            "No network, credential or live Feishu SDK (PARTIAL)."
        ),
        "default_scope": DEFAULT_SCOPE,
        "normalizer_helper": FEISHU_NORMALIZER_HELPER,
        "msg_type": MSG_TYPE,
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
