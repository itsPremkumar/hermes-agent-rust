"""Record deterministic gateway-runtime routing/normalization cases for F7.

Reads only local source: the committed ``gateway_adapters.json`` contract mirror
(field names) and a handful of pinned Python *pure* adapter helpers called with
literal inputs. No network, no credentials, no user state, no live client object —
exactly the approach of ``gen_gateway_adapters.py``. Writes
``migration/fixtures/gateway_runtime.json``.

The recorded ``probe.output`` is the helper's real output; the Rust skeleton
recomputes it from ``probe.input`` with a small table of matching pure functions
and the parity test compares the two. Values in ``payload`` are deterministic
stand-ins derived from the contract's payload FIELD NAMES — never real provider
payloads (this is a contract mirror, not a working gateway).

Run with the pinned test python:
  <test python> migration/gen_gateway_runtime_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any, Callable

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "gateway_runtime.json"
SOURCE_MIRROR = _REPO / "migration" / "fixtures" / "gateway_adapters.json"

NO_DELIVERY_SINK_MESSAGE = "no adapter delivery sink configured"
CHAT_ID_KEYS = {"chat_id", "chatId", "channel", "room_id"}
DEFAULT_SCOPE = "default"

# --------------------------------------------------------------------------- #
# Pure-helper probe specs — one per adapter, plus a few transform variants.
# Each `input` is passed verbatim to the pinned helper by `call_helper`.
# --------------------------------------------------------------------------- #
PROBE_SPECS: list[dict[str, Any]] = [
    {
        "name": "discord",
        "helper": "",  # the contract mirror records no pure normalizer for discord
        "kind": "identity",
        "input": "ping",
        "message_id": "m1",
    },
    {
        "name": "slack",
        "helper": "plugins.platforms.slack.adapter:_extract_text_from_slack_blocks",
        "kind": "slack_blocks",
        "input": [
            {
                "type": "rich_text",
                "elements": [
                    {
                        "type": "rich_text_section",
                        "elements": [{"type": "text", "text": "hello"}],
                    }
                ],
            }
        ],
        "message_id": "m1",
    },
    {
        "name": "telegram",
        "helper": "plugins.platforms.telegram.adapter:TelegramAdapter._normalize_chat_type",
        "kind": "telegram_chat_type",
        "input": {"chat_type": "private", "is_forum": False},
        "message_id": "2",
    },
    {
        "name": "matrix",
        "helper": "plugins.platforms.matrix.adapter:_normalize_matrix_bang_command",
        "kind": "matrix_bang",
        "input": "hello",
        "message_id": "$e1",
    },
    {
        "name": "feishu",
        "helper": "plugins.platforms.feishu.adapter:normalize_feishu_message",
        "kind": "feishu_text",
        "input": '{"text":"hi"}',
        "message_id": "om1",
    },
    {
        "name": "whatsapp",
        "helper": "gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id",
        "kind": "whatsapp_id",
        "input": "12345:2@s.whatsapp.net",
        "message_id": "w1",
    },
    {
        "name": "wecom",
        "helper": "plugins.platforms.wecom.adapter:_normalize_entry",
        "kind": "wecom_entry",
        "input": "wecom:user:foo",
        "message_id": "wc1",
    },
    {
        "name": "relay",
        "helper": "gateway.relay.ws_transport:_event_from_wire",
        "kind": "relay_text",
        "input": {
            "text": "hi",
            "message_type": "text",
            "message_id": "m1",
            "source": {
                "platform": "discord",
                "chat_id": "C1",
                "chat_type": "dm",
                "user_id": "U1",
                "user_name": "alice",
            },
        },
        "message_id": "m1",
    },
]

# Extra deterministic cases exercising the simple transforms recorded above.
EXTRA_PROBE_SPECS: list[dict[str, Any]] = [
    {
        "name": "telegram-supergroup-forum",
        "adapter": "telegram",
        "helper": "plugins.platforms.telegram.adapter:TelegramAdapter._normalize_chat_type",
        "kind": "telegram_chat_type",
        "input": {"chat_type": "supergroup", "is_forum": True},
        "message_id": "3",
    },
    {
        "name": "matrix-unknown-bang",
        "adapter": "matrix",
        "helper": "plugins.platforms.matrix.adapter:_normalize_matrix_bang_command",
        "kind": "matrix_bang",
        "input": "!notarealcommand_xyz",
        "message_id": "$e2",
    },
    {
        "name": "whatsapp-bare-id",
        "adapter": "whatsapp",
        "helper": "gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id",
        "kind": "whatsapp_id",
        "input": "12345@s.whatsapp.net",
        "message_id": "w2",
    },
    {
        "name": "wecom-group-entry",
        "adapter": "wecom",
        "helper": "plugins.platforms.wecom.adapter:_normalize_entry",
        "kind": "wecom_entry",
        "input": "  GROUP:bar  ",
        "message_id": "wc2",
    },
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


def call_helper(kind: str, helper: str, value: Any) -> str:
    """Return the real deterministic output of the pinned pure helper for `value`."""
    if kind == "identity":
        return str(value).strip()
    fn = _resolve_callable(helper)
    if kind == "slack_blocks":
        return str(fn(value))
    if kind == "telegram_chat_type":
        return str(fn(value["chat_type"], is_forum=value["is_forum"]))
    if kind == "matrix_bang":
        return str(fn(value))
    if kind == "feishu_text":
        return str(fn(message_type="text", raw_content=value).text_content)
    if kind == "whatsapp_id":
        return str(fn(value))
    if kind == "wecom_entry":
        return str(fn(value))
    if kind == "relay_text":
        return str(fn(value).text)
    raise ValueError(f"unhandled probe kind: {kind}")


# --------------------------------------------------------------------------- #
# Fixture assembly
# --------------------------------------------------------------------------- #
def _mirror() -> dict[str, dict[str, Any]]:
    doc = json.loads(SOURCE_MIRROR.read_text(encoding="utf-8"))
    return {record["name"]: record for record in doc["adapters"]}


def _inbound_case(spec: dict[str, Any], mirror: dict[str, dict[str, Any]]) -> dict[str, Any]:
    name = spec.get("adapter", spec["name"])
    adapter = mirror[name]
    helper = spec["helper"]
    kind = spec["kind"]
    value = spec["input"]
    probe = {
        "helper": helper,
        "kind": kind,
        "input": value,
        "message_id": spec["message_id"],
    }
    # The wire event is documentation of the shape; normalization reads `_probe`.
    event = dict(adapter["inbound"]["fake_event"])
    event["_probe"] = probe
    normalized = {
        "adapter": name,
        "transport": adapter["transport"],
        "field_names": adapter["inbound"]["message_fields"],
        "probe_helper": helper,
        "probe_output": call_helper(kind, helper, value),
        "message_id": spec["message_id"],
    }
    return {
        "kind": "inbound",
        "name": spec["name"],
        "adapter": name,
        "event": event,
        "normalized": normalized,
    }


def _payload_for(fields: list[str], chat_id: str, content: str) -> dict[str, str]:
    """Deterministic stand-in payload from the contract's payload FIELD NAMES."""
    return {
        field: chat_id if field in CHAT_ID_KEYS else content
        for field in fields
    }


def _outbound_case(name: str, mirror: dict[str, dict[str, Any]]) -> dict[str, Any]:
    adapter = mirror[name]
    fake = adapter["outbound"]["fake_message"]
    message = {
        "adapter": name,
        "chat_id": fake["chat_id"],
        "content": fake["content"],
        "target_profile": DEFAULT_SCOPE,
    }
    fields = adapter["outbound"]["payload_fields"]
    return {
        "kind": "outbound",
        "name": name,
        "adapter": name,
        "message": message,
        "payload_fields": fields,
        "payload": _payload_for(fields, message["chat_id"], message["content"]),
    }


def _profile_cases() -> list[dict[str, Any]]:
    rows = [
        ("same-profile", "telegram", DEFAULT_SCOPE, DEFAULT_SCOPE),
        ("cross-profile", "telegram", "work", DEFAULT_SCOPE),
        ("relay-same-profile", "relay", "work", "work"),
        ("empty-target", "relay", "", DEFAULT_SCOPE),
        ("empty-active", "relay", DEFAULT_SCOPE, ""),
    ]
    cases = []
    for name, adapter, target, active in rows:
        cases.append(
            {
                "kind": "profile",
                "name": name,
                "adapter": adapter,
                "target_profile": target,
                "active_profile": active,
                # Pure restatement of `is_delivery_allowed`'s default policy.
                "allowed": bool(target) and bool(active) and target == active,
            }
        )
    return cases


def _delivery_cases(mirror: dict[str, dict[str, Any]]) -> list[dict[str, Any]]:
    payload = _payload_for(
        mirror["discord"]["outbound"]["payload_fields"], "c1", "pong"
    )
    return [
        {
            "kind": "delivery",
            "name": "production-fails-closed",
            "adapter": "discord",
            "sink": "production",
            "payload": payload,
            "error": NO_DELIVERY_SINK_MESSAGE,
        },
        {
            "kind": "delivery",
            "name": "fake-sink-records",
            "adapter": "discord",
            "sink": "recording",
            "payload": payload,
            "delivered": 1,
        },
    ]


def build_fixture() -> dict[str, Any]:
    mirror = _mirror()
    cases: list[dict[str, Any]] = []
    cases.extend(_inbound_case(spec, mirror) for spec in PROBE_SPECS)
    cases.extend(_inbound_case(spec, mirror) for spec in EXTRA_PROBE_SPECS)
    cases.extend(_outbound_case(name, mirror) for name in mirror)
    cases.extend(_profile_cases())
    cases.extend(_delivery_cases(mirror))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    return {
        "generated_by": "migration/gen_gateway_runtime_fixtures.py",
        "note": (
            "F7 skeleton: deterministic pure-helper probes + routing cases, no live "
            "network/adapters. Payload values are deterministic stand-ins from the "
            "contract's payload field names, not real provider payloads."
        ),
        "default_scope": DEFAULT_SCOPE,
        "no_delivery_sink_message": NO_DELIVERY_SINK_MESSAGE,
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
