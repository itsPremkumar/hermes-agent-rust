"""Record the wire/message shapes of the first-party gateway adapters.

Reads only local source (plugin.yaml setup keys + adapter source via ``ast``),
and calls a handful of pure normalization functions with literal fake events.
No network, no credentials, no user state. Writes
``migration/fixtures/gateway_adapters.json`` and the generated-style Rust
catalog ``rust/hermes_contracts/src/gateway_adapters.rs``.

This is a CONTRACT MIRROR, not a working gateway: it records field names /
shapes only. Where a normalization needs a live client object, the pure pieces
are recorded and the adapter is marked PARTIAL with a ``missing`` list.

Run with the pinned test python:
  <test python> migration/gen_gateway_adapters.py
"""

from __future__ import annotations

import ast
import dataclasses
import enum
import json
import re
import sys
from pathlib import Path
from typing import Any, Callable

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "gateway_adapters.json"
OUT = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"

def _relay_setup_keys() -> list[str]:
    """Relay has no plugin.yaml: derive its env/config setup keys from source."""
    keys: set[str] = set()
    for rel in ("gateway/relay/__init__.py", "gateway/config_env.py"):
        tree = ast.parse((_REPO / rel).read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if isinstance(node, ast.Constant) and isinstance(node.value, str) \
                    and re.fullmatch(r"GATEWAY_RELAY_[A-Z0-9_]+", node.value) \
                    and not node.value.endswith("_"):
                keys.add(node.value)
            if isinstance(node, ast.Call):
                fn = node.func
                name = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else "")
                if name in {"_env_or_cfg", "_env_or_cfg_url"} and len(node.args) >= 2:
                    cfg = node.args[1]
                    if isinstance(cfg, ast.Constant) and isinstance(cfg.value, str):
                        keys.add(cfg.value)
    return sorted(keys)


# Adapters in mirror order. "setup_keys" come from each plugin.yaml's
# requires_env + optional_env. "normalizer" (when present) is a callable that
# consumes the literal fake event with no network. "outbound_fn" is the source
# function whose provider-payload dict is recorded by AST.
_ADAPTERS: list[dict[str, Any]] = [
    {
        "name": "discord",
        "transport": "websocket",
        "source": "plugins/platforms/discord/adapter.py",
        "setup_yaml": "plugins/platforms/discord/plugin.yaml",
        "inbound": {
            "fake_event": {
                "type": "MESSAGE_CREATE",
                "message": {
                    "id": "m1", "channel_id": "c1", "guild_id": "g1",
                    "content": "ping",
                    "author": {"id": "u1", "username": "alice", "bot": False},
                },
                "user_id": "u2", "emoji": {"name": "thumbsup"},
            },
            "normalizer": None,
            "missing": [
                "live discord.Message / interaction object from the discord.py gateway client",
            ],
        },
        "outbound": {
            "fake_message": {"chat_id": "c1", "content": "pong"},
            "fn": "send",
            "missing": ["live discord.TextChannel / webhook client"],
        },
    },
    {
        "name": "slack",
        "transport": "websocket",
        "source": "plugins/platforms/slack/adapter.py",
        "setup_yaml": "plugins/platforms/slack/plugin.yaml",
        "inbound": {
            "fake_event": {
                "type": "event_callback",
                "event": {
                    "type": "message", "channel": "C1", "user": "U1",
                    "text": "hello", "ts": "1", "thread_ts": "0",
                    "blocks": [{"type": "rich_text", "elements": []}],
                },
            },
            "normalizer": "plugins.platforms.slack.adapter:_extract_text_from_slack_blocks",
            "normalizer_arg": "blocks",
            "missing": ["Bot Framework context / app client for the full handler"],
        },
        "outbound": {
            "fake_message": {"chat_id": "C1", "content": "hello"},
            "fn": "_post_chunks",
            "missing": ["live Slack WebClient (chat.postMessage)"],
        },
    },
    {
        "name": "telegram",
        "transport": "http",
        "source": "plugins/platforms/telegram/adapter.py",
        "setup_yaml": "plugins/platforms/telegram/plugin.yaml",
        "inbound": {
            "fake_event": {
                "update_id": 1,
                "message": {
                    "message_id": 2, "chat": {"id": 3, "type": "private"},
                    "from": {"id": 4, "first_name": "A"}, "text": "hi",
                },
            },
            "normalizer": "plugins.platforms.telegram.adapter:TelegramAdapter._normalize_chat_type",
            "normalizer_arg": "chat_type",
            "normalizer_kwargs": {"is_forum": False},
            "missing": ["python-telegram-bot Update/Message objects for the full handler"],
        },
        "outbound": {
            "fake_message": {"chat_id": "3", "content": "hi"},
            "fn": "_telegram_send_text_chunk",
            "source": "plugins/platforms/telegram/standalone.py",
            "missing": ["live python-telegram-bot Bot client"],
        },
    },
    {
        "name": "matrix",
        "transport": "http",
        "source": "plugins/platforms/matrix/adapter.py",
        "setup_yaml": "plugins/platforms/matrix/plugin.yaml",
        "inbound": {
            "fake_event": {
                "type": "m.room.message", "event_id": "$e1", "room_id": "!r:server",
                "sender": "@u:server",
                "content": {"msgtype": "m.text", "body": "hello"},
            },
            "normalizer": "plugins.platforms.matrix.adapter:_normalize_matrix_bang_command",
            "normalizer_arg": "text",
            "missing": ["live mautrix room/client objects for the full handler"],
        },
        "outbound": {
            "fake_message": {"chat_id": "!r:server", "content": "hello"},
            "fn": "_build_text_message_content",
            "missing": ["live mautrix AsyncClient"],
        },
    },
    {
        "name": "feishu",
        "transport": "websocket",
        "source": "plugins/platforms/feishu/adapter.py",
        "setup_yaml": "plugins/platforms/feishu/plugin.yaml",
        "inbound": {
            "fake_event": {
                "message_type": "text",
                "raw_content": '{"text":"hi <at user_id=\\"@_all\\">@all</at>"}',
                "mentions": [], "message_id": "om1",
            },
            "normalizer": "plugins.platforms.feishu.adapter:normalize_feishu_message",
            "normalizer_kwargs": {
                "message_type": "text",
                "raw_content": '{"text":"hi <at user_id=\\"@_all\\">@all</at>"}',
            },
            "missing": [],
        },
        "outbound": {
            "fake_message": {"chat_id": "oc1", "content": "hi"},
            "fn": "_build_outbound_payload",
            "missing": ["live lark-oapi client / message resource"],
        },
    },
    {
        "name": "whatsapp",
        "transport": "http",
        "source": "plugins/platforms/whatsapp/adapter.py",
        "setup_yaml": "plugins/platforms/whatsapp/plugin.yaml",
        "inbound": {
            "fake_event": {
                "id": "w1", "from": "12345@s.whatsapp.net", "body": "hello",
                "type": "chat", "chatId": "12345@s.whatsapp.net", "timestamp": 1,
            },
            "normalizer": "gateway.platforms.whatsapp_common:WhatsAppBehaviorMixin._normalize_whatsapp_id",
            "normalizer_literal": "12345@s.whatsapp.net",
            "missing": ["live local Node.js WhatsApp bridge HTTP API"],
        },
        "outbound": {
            "fake_message": {"chat_id": "12345@s.whatsapp.net", "content": "hi"},
            "fn": "send",
            "missing": ["live local Node.js WhatsApp bridge HTTP API"],
        },
    },
    {
        "name": "wecom",
        "transport": "websocket",
        "source": "plugins/platforms/wecom/adapter.py",
        "setup_yaml": "plugins/platforms/wecom/plugin.yaml",
        "inbound": {
            "fake_event": {
                "msgid": "wc1", "from": {"id": "u1", "name": "A"},
                "chatid": "c1", "msgtype": "text", "text": {"content": "hello"},
            },
            "normalizer": "plugins.platforms.wecom.adapter:_normalize_entry",
            "normalizer_literal": "  hello  ",
            "missing": ["live WeCom WebSocket / callback client for the full handler"],
        },
        "outbound": {
            "fake_message": {"chat_id": "c1", "content": "hi"},
            "fn": "_markdown_body",
            "missing": ["live WeCom webhook / callback client"],
        },
    },
    {
        "name": "relay",
        "transport": "websocket",
        "source": "gateway/relay/ws_transport.py",
        "setup_yaml": None,  # relay is a shared ingress, configured on the default profile
        "setup_keys": _relay_setup_keys(),
        "inbound": {
            "fake_event": {
                "text": "hi", "message_type": "text", "message_id": "m1",
                "source": {
                    "platform": "discord", "chat_id": "C1", "chat_type": "dm",
                    "user_id": "U1", "user_name": "alice",
                },
                "media_urls": ["http://x/a.png"],
                "media": [{"url": "http://x/a.png", "mime": "image/png", "filename": "a.png"}],
            },
            "normalizer": "gateway.relay.ws_transport:_event_from_wire",
            "normalizer_arg": 0,
            "missing": [],
        },
        "outbound": {
            "fake_message": {"chat_id": "C1", "content": "hi"},
            "fn": "_draft_frame",
            "missing": ["live WebSocket transport (send frame)"],
            "source": "gateway/relay/adapter.py",
        },
    },
]


# --------------------------------------------------------------------------- #
# setup keys
# --------------------------------------------------------------------------- #
def _setup_keys_from_yaml(rel: str) -> list[str]:
    """Parse only the ``requires_env``/``optional_env`` ``name:`` entries (no PyYAML)."""
    if not rel:
        return []
    path = _REPO / rel
    keys: list[str] = []
    in_block = False
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line in {"requires_env:", "optional_env:"}:
            in_block = True
            continue
        if in_block and line and not line.startswith("#") and not raw.startswith((" ", "\t")):
            in_block = False
        if in_block and line.startswith("- name:"):
            keys.append(line.split(":", 1)[1].strip().strip('"\''))
    return sorted(set(keys))


# --------------------------------------------------------------------------- #
# pure normalization probes (literal fake events, no network)
# --------------------------------------------------------------------------- #
def _resolve_callable(dotted: str) -> Callable[..., Any]:
    module_name, _, attr = dotted.partition(":")
    module = __import__(module_name, fromlist=[attr.split(".")[0]])
    obj: Any = module
    for part in attr.split("."):
        obj = getattr(obj, part)
    return obj


def _shape_of(result: Any) -> list[str]:
    if dataclasses.is_dataclass(result):
        return sorted(f.name for f in dataclasses.fields(result))
    if isinstance(result, dict):
        return sorted(str(k) for k in result)
    if isinstance(result, enum.Enum):
        return sorted(result.value.keys()) if isinstance(result.value, dict) else []
    return []


def _probe_normalizer(spec: dict[str, Any], event: dict[str, Any]) -> tuple[list[str], bool]:
    """Return (normalized field names, callable?)."""
    dotted = spec.get("normalizer")
    if dotted:
        fn = _resolve_callable(dotted)
        arg_name = spec.get("normalizer_arg")
        kwargs = dict(spec.get("normalizer_kwargs") or {})
        if "normalizer_literal" in spec:
            args = (spec["normalizer_literal"],)
        elif arg_name is not None:
            if isinstance(arg_name, int):
                args = (event if isinstance(event, str) else event.get("value", event),)
            else:
                args = (event.get(arg_name),)
        else:
            args = ()
        result = fn(*args, **kwargs)
        return _shape_of(result), True
    return [], False


# --------------------------------------------------------------------------- #
# AST extraction of adapter-produced field names
# --------------------------------------------------------------------------- #
_PAYLOAD_VARS = {"kwargs", "payload", "params", "body", "json", "data", "fields"}
_SEND_CALLS = {"post_message", "send_message", "send_text", "send_text_chunk",
               "chat_postMessage", "postMessage", "sendMessage", "create_message",
               "send", "post", "send_photo", "send_document", "send_voice",
               "_send_telegram_message_with_retry"}


class _FieldVisitor(ast.NodeVisitor):
    """Collect string dict keys / provider-call kwargs from one function."""

    def __init__(self) -> None:
        self.keys: set[str] = set()

    def visit_Dict(self, node: ast.Dict) -> None:  # noqa: N802
        for key in node.keys:
            if isinstance(key, ast.Constant) and isinstance(key.value, str):
                self.keys.add(key.value)
        self.generic_visit(node)

    def visit_Call(self, node: ast.Call) -> None:  # noqa: N802
        fn = node.func
        call_name = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else "")
        if call_name in _SEND_CALLS:
            for kw in node.keywords:
                if kw.arg:
                    self.keys.add(kw.arg)
        self.generic_visit(node)


def _func_node(tree: ast.Module, name: str) -> ast.AST | None:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    return None


def _message_event_kwargs(tree: ast.Module) -> list[str]:
    """Field names the adapter sets on the normalized MessageEvent."""
    fields: set[str] = set()
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        fn = node.func
        fname = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else "")
        if fname == "MessageEvent":
            for kw in node.keywords:
                if kw.arg:
                    fields.add(kw.arg)
    return sorted(fields)


def _payload_fields(tree: ast.Module, fn_name: str) -> list[str]:
    node = _func_node(tree, fn_name)
    if node is None:
        return []
    visitor = _FieldVisitor()
    for child in ast.iter_child_nodes(node):
        visitor.visit(child)
    return sorted(visitor.keys)


def _parse_source(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"))


# --------------------------------------------------------------------------- #
# fixture assembly
# --------------------------------------------------------------------------- #
def _record_adapter(spec: dict[str, Any]) -> dict[str, Any]:
    tree = _parse_source(spec["source"])
    config_keys = sorted(set(_setup_keys_from_yaml(spec.get("setup_yaml"))) | set(spec.get("setup_keys", [])))

    in_spec = spec["inbound"]
    message_fields, normalizer_called = _probe_normalizer(in_spec, in_spec["fake_event"])
    if not message_fields:
        message_fields = _message_event_kwargs(tree)
    in_missing = list(in_spec.get("missing", []))
    in_status = "PARTIAL"
    if normalizer_called and not in_missing:
        in_status = "OK"
    elif normalizer_called:
        in_missing = in_missing  # pure piece recorded; full handler still needs a client
    inbound = {
        "fake_event": in_spec["fake_event"],
        "normalizer": in_spec.get("normalizer"),
        "event_fields": sorted(in_spec["fake_event"].keys()),
        "message_fields": message_fields,
        "status": in_status,
        "missing": sorted(in_missing),
    }

    out_spec = spec["outbound"]
    out_tree = _parse_source(out_spec.get("source", spec["source"]))
    payload_fields = _payload_fields(out_tree, out_spec["fn"])
    out_missing = list(out_spec.get("missing", []))
    outbound = {
        "fake_message": out_spec["fake_message"],
        "builder": f'{out_spec.get("source", spec["source"])}:{out_spec["fn"]}',
        "payload_fields": payload_fields,
        "status": "OK" if payload_fields and not out_missing else "PARTIAL",
        "missing": sorted(out_missing),
    }

    status = "OK" if inbound["status"] == "OK" and outbound["status"] == "OK" else "PARTIAL"
    return {
        "name": spec["name"],
        "transport": spec["transport"],
        "config_keys": config_keys,
        "inbound": inbound,
        "outbound": outbound,
        "status": status,
    }


# --------------------------------------------------------------------------- #
# Rust emission
# --------------------------------------------------------------------------- #
HEADER = '''//! Generated by `migration/gen_gateway_adapters.py` from the pinned Python
//! first-party gateway adapters. DO NOT HAND-EDIT.
//!
//! A contract MIRROR: adapter names, transports, setup keys and the
//! inbound-event / normalized-message / outbound-payload FIELD NAMES recorded
//! from the source with literal fake events. No payload values are fabricated.
//! A "PARTIAL" adapter records only its pure pieces; `missing` lists what needs
//! a live client.

/// Wire/message shape descriptor for one first-party adapter.
pub type AdapterDef<'a> = (
    &'a str,       // name
    &'a str,       // transport
    &'a [&'a str], // config/setup keys
    &'a [&'a str], // inbound event field names
    &'a [&'a str], // normalized message field names
    &'a [&'a str], // outbound payload field names
    &'a str,       // normalizer dotted path ("" when none)
    &'a str,       // status: "OK" or "PARTIAL"
    &'a [&'a str], // missing pieces when PARTIAL
);

pub static ADAPTERS: &[AdapterDef<'static>] = &[
'''


def _rust_array(values: list[str], indent: int) -> str:
    """Emit a string slice in rustfmt's style (short arrays stay on one line)."""
    inner = ", ".join(json.dumps(v) for v in values)
    if len(inner) <= 60:  # rustfmt's array_width heuristic measures the slice contents
        return "&[" + inner + "]"
    pad = " " * (indent + 4)
    body = "".join(f"{pad}{json.dumps(v)},\n" for v in values)
    return "&[\n" + body + " " * indent + "]"


def main() -> None:
    records = [_record_adapter(spec) for spec in _ADAPTERS]
    fixture = {"adapters": records}
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n"
    )

    lines = [HEADER]
    for r in records:
        i, o = r["inbound"], r["outbound"]
        missing = sorted(set(i["missing"]) | set(o["missing"]))
        lines.append(
            "    (\n"
            f'        {json.dumps(r["name"])},\n'
            f'        {json.dumps(r["transport"])},\n'
            f'        {_rust_array(r["config_keys"], 8)},\n'
            f'        {_rust_array(i["event_fields"], 8)},\n'
            f'        {_rust_array(i["message_fields"], 8)},\n'
            f'        {_rust_array(o["payload_fields"], 8)},\n'
            f'        {json.dumps(i["normalizer"] or "")},\n'
            f'        {json.dumps(r["status"])},\n'
            f'        {_rust_array(missing, 8)},\n'
            "    ),\n"
        )
    lines.append("];\n\n")
    lines.append(
        "/// Look up one adapter by name.\n"
        "pub fn adapter(name: &str) -> Option<AdapterDef<'static>> {\n"
        "    ADAPTERS.iter().find(|a| a.0 == name).copied()\n"
        "}\n\n"
        "/// Iterate every recorded adapter.\n"
        "pub fn adapters() -> impl Iterator<Item = AdapterDef<'static>> {\n"
        "    ADAPTERS.iter().copied()\n"
        "}\n\n"
        "/// Config/setup keys recorded for one adapter, or None when unknown.\n"
        "pub fn config_keys_for(name: &str) -> Option<&'static [&'static str]> {\n"
        "    adapter(name).map(|a| a.2)\n"
        "}\n"
    )
    OUT.write_text("".join(lines), encoding="utf-8", newline="\n")
    statuses = ", ".join(f'{r["name"]}={r["status"]}' for r in records)
    print(f"wrote {FIXTURE} ({len(records)} adapters: {statuses})")
    print(f"wrote {OUT}")


if __name__ == "__main__":
    main()
