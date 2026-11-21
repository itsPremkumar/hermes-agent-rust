"""Record deterministic Matrix runtime cases for the F7 fourth real adapter.

Reads only local source: the committed ``gateway_adapters.json`` contract mirror
(for the Matrix field-name table) and two pinned pure helpers from
``plugins.platforms.matrix.adapter``:

* ``_strip_reply_fallback`` — pure inbound text normalization (inline ``> quote``
  fallback stripping). Chosen over ``_normalize_matrix_bang_command`` for the
  recorded probe because the latter consults a live skill/gateway-command
  registry for ``!cmd`` aliases; plain and unknown tokens are deliberately left
  unchanged by both, so no registry state is recorded here either.
* ``MatrixAdapter._build_text_message_content`` — pure outbound base content
  (``{"msgtype": ..., "body": ...}``). Called on a minimal stub with Markdown
  rendering stubbed to identity and ``_allow_room_mentions`` off, so the recorded
  shape is the helper's real plain-text path. HTML/mention metadata needs live
  adapter objects and is intentionally out of scope (PARTIAL, like the sibling
  Telegram/Discord/Slack slices).

No network, no credentials, no user state, no live mautrix client. Writes
``migration/fixtures/matrix_runtime.json``.

Run with the pinned test python:
  <test python> migration/gen_matrix_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any, Callable

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "matrix_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

DEFAULT_SCOPE = "default"
PROBE_HELPER = "plugins.platforms.matrix.adapter:_strip_reply_fallback"
NO_DELIVERY_SINK_MESSAGE = "no adapter delivery sink configured"

# --------------------------------------------------------------------------- #
# Literal inbound events. `body` is the only field the pure probe transforms;
# room_id / sender / event_id / msgtype are recorded verbatim as the wire shape.
# --------------------------------------------------------------------------- #
INBOUND_EVENTS: list[dict[str, Any]] = [
    {
        "name": "plain-text",
        "event_id": "$e1",
        "room_id": "!r:example.org",
        "sender": "@alice:example.org",
        "msgtype": "m.text",
        "body": "hello",
    },
    {
        "name": "reply-fallback",
        "event_id": "$e2",
        "room_id": "!r:example.org",
        "sender": "@bob:example.org",
        "msgtype": "m.text",
        "body": "> <@alice:example.org> quoted\n> more\n\nactual reply",
    },
    {
        "name": "reply-multiline",
        "event_id": "$e3",
        "room_id": "!rooms:example.org",
        "sender": "@carol:example.org",
        "msgtype": "m.text",
        "body": "> quote\n>\n\nline one\nline two",
    },
    {
        "name": "angle-without-space",
        "event_id": "$e4",
        "room_id": "!rooms:example.org",
        "sender": "@dave:example.org",
        "msgtype": "m.notice",
        "body": ">not a quote",
    },
    {
        "name": "unknown-bang",
        "event_id": "$e5",
        "room_id": "!r:example.org",
        "sender": "@erin:example.org",
        "msgtype": "m.text",
        "body": "!notarealcommand_xyz",
    },
    {
        "name": "quote-only",
        "event_id": "$e6",
        "room_id": "!r:example.org",
        "sender": "@frank:example.org",
        "msgtype": "m.text",
        "body": "> quote\n> more",
    },
]

# Literal outbound messages (text with no mentions / markdown links).
OUTBOUND_TEXTS: list[tuple[str, str]] = [
    ("plain", "!r:example.org", "hello"),
    ("punctuation", "!r:example.org", "hi there! 123"),
    ("unicode", "!rooms:example.org", "héllo \U0001f30d"),
]


# --------------------------------------------------------------------------- #
# Pinned helper invocation (no network / live client)
# --------------------------------------------------------------------------- #
def _resolve_callable(dotted: str) -> Callable[..., Any]:
    module_name, _, attr = dotted.partition(":")
    module = __import__(module_name, fromlist=[attr.split(".")[0]])
    obj: Any = module
    for part in attr.split("."):
        obj = getattr(obj, part)
    return obj


def call_inbound(body: str) -> str:
    return str(_resolve_callable(PROBE_HELPER)(body))


def call_outbound(text: str) -> dict[str, str]:
    """Real plain-text content from the pinned ``_build_text_message_content``.

    A minimal stub keeps the helper on its pure path: no mention extraction
    matches are possible for these literals, ``_allow_room_mentions`` is off and
    Markdown rendering is identity (so no ``format``/``formatted_body`` keys).
    """
    module_name, _, attr = PROBE_HELPER.partition(":")
    module = __import__(module_name, fromlist=[attr.split(".")[0]])
    adapter_cls = module.MatrixAdapter
    stub = object.__new__(adapter_cls)
    stub._allow_room_mentions = False
    stub._markdown_to_html = lambda value: value
    content = adapter_cls._build_text_message_content(stub, text, "m.text")
    return {str(key): str(value) for key, value in content.items()}


# --------------------------------------------------------------------------- #
# Fixture assembly
# --------------------------------------------------------------------------- #
def _mirror() -> dict[str, dict[str, Any]]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return {record["name"]: record for record in doc["adapters"]}


def build_fixture() -> dict[str, Any]:
    matrix = _mirror()["matrix"]
    field_names = matrix["inbound"]["message_fields"]

    cases: list[dict[str, Any]] = []
    for spec in INBOUND_EVENTS:
        event = {
            "type": "m.room.message",
            "event_id": spec["event_id"],
            "room_id": spec["room_id"],
            "sender": spec["sender"],
            "content": {"msgtype": spec["msgtype"], "body": spec["body"]},
        }
        cases.append(
            {
                "kind": "inbound",
                "name": spec["name"],
                "adapter": "matrix",
                "event": event,
                "normalized": {
                    "adapter": "matrix",
                    "transport": "http",
                    "field_names": field_names,
                    "probe_helper": PROBE_HELPER,
                    "probe_output": call_inbound(spec["body"]),
                    "message_id": spec["event_id"],
                },
            }
        )

    for name, room_id, text in OUTBOUND_TEXTS:
        cases.append(
            {
                "kind": "outbound",
                "name": name,
                "adapter": "matrix",
                "message": {
                    "adapter": "matrix",
                    "chat_id": room_id,
                    "content": text,
                    "target_profile": DEFAULT_SCOPE,
                },
                "room_id": room_id,
                "payload": call_outbound(text),
            }
        )

    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1

    return {
        "generated_by": "migration/gen_matrix_runtime_fixtures.py",
        "note": (
            "F7 fourth real adapter (Matrix): deterministic inbound reply-fallback "
            "normalization and plain-text outbound content from pinned pure helpers, "
            "plus a fail-closed fake transport seam. No live Matrix/mautrix client."
        ),
        "default_scope": DEFAULT_SCOPE,
        "no_delivery_sink_message": NO_DELIVERY_SINK_MESSAGE,
        "probe_helper": PROBE_HELPER,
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
