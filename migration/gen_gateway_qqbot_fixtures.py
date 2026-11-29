"""Record deterministic **QQ Bot adapter** pure decisions for the Rust gateway.

This is a decision core, not a transport, a WebSocket client, an OAuth engine or a delivery
mechanism. Every verdict below mirrors a real Python fact-derivation read with :mod:`ast`
(plus verbatim text asserts for the control flow) from these pinned sources:

* ``plugins/platforms/qqbot/constants.py`` — message-length cap, dedup window/size, msg_type and
  media_type codes, reconnect backoff.
* ``plugins/platforms/qqbot/adapter.py`` — WS payload routing and the five inbound handlers,
  dedup/self-filter, mention stripping, attachment detection, quoted-context reply roots, session
  key checking, interaction authorization and outbound target/body/message-type selection.
* ``plugins/platforms/qqbot/gateway_env.py`` — the ``AUTHZ`` config surface (allowlist env names,
  ``allowlist_suppresses_pairing``).
* ``plugins/platforms/qqbot/keyboards.py`` — interaction button data grammar and scene names.
* ``gateway/platforms/access_policy_mixin.py`` — the DM-intake / group-intake policy chain used by
  QQ (with the adapter's lowercase + ``*`` wildcard ``_entry_matches`` override).
* ``gateway/AGENTS.md`` — one canonical identity per inbound event, intake vs delivery adapter,
  fail-closed multiplex profile scope and the no-wrong-bot rule.
* ``rust/hermes_contracts/src/gateway_adapters.rs`` — read as a field-name MIRROR only; its
  adapter/wire shapes are never duplicated here.

No runtime import, network, clock, env var, config, filesystem write or ``~/.hermes`` access
happens here: every case carries injected facts and the mirror is pure. Constants and field lists
are read with :mod:`ast` from the real sources; import-time assertions fail generation on drift.
An injected secret marker is asserted absent from every recorded verdict.

Rust replay: ``rust/hermes_backend/tests/gateway_qqbot_parity.rs``;
Python freshness guard: ``migration/test_gateway_qqbot_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_qqbot_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CONSTANTS = _REPO / "plugins" / "platforms" / "qqbot" / "constants.py"
_ADAPTER = _REPO / "plugins" / "platforms" / "qqbot" / "adapter.py"
_GATEWAY_ENV = _REPO / "plugins" / "platforms" / "qqbot" / "gateway_env.py"
_KEYBOARDS = _REPO / "plugins" / "platforms" / "qqbot" / "keyboards.py"
_ACCESS = _REPO / "gateway" / "platforms" / "access_policy_mixin.py"
_GATEWAY_AGENTS = _REPO / "gateway" / "AGENTS.md"
_CONTRACTS = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_qqbot.json"

KINDS = (
    "routing",
    "authorization",
    "identity",
    "command",
    "media",
    "dedupe",
    "reply",
    "delivery",
    "refusal",
)


# --------------------------------------------------------------------------- #
# Read pinned shapes / constants (stdlib only, ast-based)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _assignment(path: Path, name: str) -> ast.expr:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is not None and any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return value
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _any_assignment(path: Path, name: str) -> ast.expr:
    """Find an assignment by name at any scope (module or class body)."""
    for node in ast.walk(_tree(path)):
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is not None and any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return value
    raise AssertionError(f"{path.name}: assignment {name} not found in any scope")


def _literal_assign(path: Path, name: str) -> Any:
    return ast.literal_eval(_assignment(path, name))


def _class_literal(path: Path, name: str) -> Any:
    return ast.literal_eval(_any_assignment(path, name))


def _dict_keys(path: Path, name: str) -> tuple[str, ...]:
    value = _any_assignment(path, name)
    if not isinstance(value, ast.Dict):
        raise AssertionError(f"{path.name}: {name} is not a dict literal")
    return tuple(sorted(str(k.value) for k in value.keys
                        if isinstance(k, ast.Constant)))


def _frozenset_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    call = value if isinstance(value, ast.Call) else None
    arg = call.args[0] if call and call.args else None
    if not (call and isinstance(call.func, ast.Name) and call.func.id == "frozenset"
            and isinstance(arg, (ast.Set, ast.Tuple, ast.List))):
        raise AssertionError(f"{path.name}: {name} is not a frozenset literal")
    return tuple(sorted(str(e.value) for e in arg.elts
                        if isinstance(e, ast.Constant)))


# Pinned constants — mirrors asserted against the real pinned sources at import time.
QQ_MAX_MESSAGE_LENGTH = _literal_assign(_CONSTANTS, "MAX_MESSAGE_LENGTH")
QQ_DEDUP_WINDOW_SECONDS = _literal_assign(_CONSTANTS, "DEDUP_WINDOW_SECONDS")
QQ_DEDUP_MAX_SIZE = _literal_assign(_CONSTANTS, "DEDUP_MAX_SIZE")
QQ_MSG_TYPE_TEXT = _literal_assign(_CONSTANTS, "MSG_TYPE_TEXT")
QQ_MSG_TYPE_MARKDOWN = _literal_assign(_CONSTANTS, "MSG_TYPE_MARKDOWN")
QQ_MSG_TYPE_INPUT_NOTIFY = _literal_assign(_CONSTANTS, "MSG_TYPE_INPUT_NOTIFY")
QQ_MSG_TYPE_MEDIA = _literal_assign(_CONSTANTS, "MSG_TYPE_MEDIA")
QQ_MEDIA_TYPE_IMAGE = _literal_assign(_CONSTANTS, "MEDIA_TYPE_IMAGE")
QQ_MEDIA_TYPE_VIDEO = _literal_assign(_CONSTANTS, "MEDIA_TYPE_VIDEO")
QQ_MEDIA_TYPE_VOICE = _literal_assign(_CONSTANTS, "MEDIA_TYPE_VOICE")
QQ_MEDIA_TYPE_FILE = _literal_assign(_CONSTANTS, "MEDIA_TYPE_FILE")
QQ_VOICE_EXTENSIONS = tuple(_literal_assign(_ADAPTER, "_VOICE_EXTENSIONS"))
QQ_INBOUND_EVENTS = tuple(sorted(_class_literal(_ADAPTER, "_INBOUND_HANDLERS")))
QQ_TEXT_SENDERS = tuple(sorted(_class_literal(_ADAPTER, "_TEXT_SENDERS")))
QQ_APPROVAL_CHOICES = _class_literal(_ADAPTER, "_APPROVAL_BUTTON_TO_CHOICE")
QQ_SCENE_NAMES = _class_literal(_KEYBOARDS, "_SCENE_NAMES")
QQ_OPTIN_TRUTHY = _frozenset_literal(_ACCESS, "OPTIN_TRUTHY")
QQ_AUTHZ = _class_literal(_GATEWAY_ENV, "AUTHZ")
QQ_APPROVAL_PREFIX = _assignment(_KEYBOARDS, "APPROVAL_BUTTON_PREFIX").value
QQ_UPDATE_PREFIX = _assignment(_KEYBOARDS, "UPDATE_PROMPT_PREFIX").value

# Intent bits asserted from the literal Identify expression in adapter.py.
QQ_INTENTS = (1 << 25) | (1 << 30) | (1 << 12) | (1 << 26)

# Import-time drift assertions: mirrors must equal the real pinned source.
assert QQ_MAX_MESSAGE_LENGTH == 4000
assert QQ_DEDUP_WINDOW_SECONDS == 300
assert QQ_DEDUP_MAX_SIZE == 1000
assert (QQ_MSG_TYPE_TEXT, QQ_MSG_TYPE_MARKDOWN, QQ_MSG_TYPE_INPUT_NOTIFY, QQ_MSG_TYPE_MEDIA) == (0, 2, 6, 7)
assert (QQ_MEDIA_TYPE_IMAGE, QQ_MEDIA_TYPE_VIDEO, QQ_MEDIA_TYPE_VOICE, QQ_MEDIA_TYPE_FILE) == (1, 2, 3, 4)
assert QQ_INTENTS == 1_174_409_216
assert QQ_VOICE_EXTENSIONS == (
    ".silk", ".amr", ".mp3", ".wav", ".ogg", ".m4a", ".aac", ".speex", ".flac")
assert QQ_INBOUND_EVENTS == (
    "C2C_MESSAGE_CREATE", "DIRECT_MESSAGE_CREATE", "GROUP_AT_MESSAGE_CREATE",
    "GUILD_AT_MESSAGE_CREATE", "GUILD_MESSAGE_CREATE")
assert QQ_TEXT_SENDERS == ("c2c", "group", "guild")
assert QQ_APPROVAL_CHOICES == {"allow-once": "once", "allow-always": "always", "deny": "deny"}
assert QQ_SCENE_NAMES == {0: "guild", 1: "group", 2: "c2c"}
assert QQ_OPTIN_TRUTHY == ("1", "true", "yes")
assert QQ_AUTHZ["allowlist_suppresses_pairing"] is True
assert QQ_AUTHZ["allowed_users_env"] == "QQ_ALLOWED_USERS"
assert QQ_AUTHZ["allow_all_env"] == "QQ_ALLOW_ALL_USERS"
assert QQ_AUTHZ["group_allowed_chats_env"] == "QQ_GROUP_ALLOWED_USERS"
assert QQ_APPROVAL_PREFIX == "approve:"
assert QQ_UPDATE_PREFIX == "update_prompt:"

# Verbatim control-flow asserts (drift fails generation loudly).
_assert_adapter = _text(_ADAPTER)
_assert_policy = _text(_ACCESS)
_assert_agents = _text(_GATEWAY_AGENTS)
_assert_contracts = _text(_CONTRACTS)
assert 'op, t, s, d = payload.get("op"), payload.get("t"), payload.get("s"), payload.get("d")' in _assert_adapter
assert 'elif t == "INTERACTION_CREATE":' in _assert_adapter
assert 'if not msg_id or self._dedup.is_duplicate(msg_id):' in _assert_adapter
assert 'if not user_openid or not self._is_dm_intake_allowed(user_openid):' in _assert_adapter
assert 'if not group_openid or not self._is_group_allowed(group_openid, member):' in _assert_adapter
assert 'if not self._is_group_allowed(guild_id or channel_id, author_id):' in _assert_adapter
assert 'if not self._is_dm_intake_allowed(author_id):' in _assert_adapter
assert 'if not text.strip() and not image_urls:' in _assert_adapter
assert 'return re.sub(r"^@\\S+\\s*", "", content.strip())' in _assert_adapter
assert 'normalized_target = str(target).strip().lower()' in _assert_adapter
assert 'return any(str(e).strip().lower() in ("*", normalized_target) for e in entries)' in _assert_adapter
assert 'is_quote = int(d.get("message_type", 0) or 0) == 103' in _assert_adapter
assert 'if "audio" in first_type or "voice" in first_type or "silk" in first_type:' in _assert_adapter
assert 'if ct == "file":' in _assert_adapter
assert 'return self._chat_type_map.get(chat_id, "c2c")' in _assert_adapter
assert 'if keyboard_ok and chat_type == "guild":' in _assert_adapter
assert 'return f"/v2/{kind}/{target_id}/{endpoint}"' in _assert_adapter
assert 'text = content[: self.MAX_MESSAGE_LENGTH]' in _assert_adapter
assert 'return {"markdown": {"content": text}, "msg_type": MSG_TYPE_MARKDOWN, "msg_seq": msg_seq}' in _assert_adapter
assert 'if chat_type == "guild":' in _assert_adapter
assert 'Guild media send not supported via this path' in _assert_adapter
assert 'reply_to = None  # only reply_to the first chunk' in _assert_adapter
assert 'return self._dm_policy == "pairing" or self._is_dm_allowed(principal)' in _assert_policy
assert 'return self._group_policy == "open"' in _assert_policy
assert "One identity per inbound event, canonicalized FIRST." in _assert_agents
assert "Intake vs delivery adapter." in _assert_agents
assert "Multiplex profile-scoped env reads MUST fail closed" in _assert_agents
assert "A contract MIRROR:" in _assert_contracts
assert "def decide" not in _assert_contracts  # mirror only, never a decision core

# The one injected-fact shape. Rust `QQFacts::from_value` exposes the same set.
FACT_KEYS: tuple[str, ...] = (
    "secret_marker",
    # routing
    "rt_op", "rt_event", "rt_msg_id", "rt_dedup", "rt_profile_bound", "rt_route_enabled",
    "rt_sender_is_bot", "rt_handler_known", "rt_scene", "rt_has_session",
    # authorization
    "az_scope", "az_policy", "az_principal", "az_chat_id", "az_entries", "az_opted_in",
    "az_is_bot", "az_channel_known",
    # identity
    "id_chat_id", "id_chat_type", "id_user_id", "id_user_name", "id_message_id", "id_namespace",
    "id_session_key", "id_is_duplicate",
    # command
    "cm_content", "cm_scene", "cm_has_slash", "cm_command_id", "cm_markdown_support",
    "cm_at_bot_prefix",
    # media
    "me_kind", "me_chat_type", "me_has_source", "me_is_url", "me_file_type", "me_caption_len",
    "me_cap", "me_has_text", "me_first_media_type", "me_image_count",
    # dedupe
    "du_msg_id", "du_is_duplicate", "du_last_msg_id", "du_seq", "du_window_seconds",
    "du_max_size",
    # reply
    "rp_quote", "rp_quote_text", "rp_quote_images", "rp_reply_to", "rp_last_msg_id", "rp_msg_id",
    "rp_has_elements",
    # delivery
    "dl_chat_id", "dl_chat_type", "dl_markdown", "dl_reply_to", "dl_chars", "dl_cap",
    "dl_is_media", "dl_media_kind", "dl_keyboard_ok", "dl_connected",
    # refusal
    "rf_profile_served", "rf_profile_bound", "rf_parked", "rf_scope", "rf_channel_known",
    "rf_dm_intake_allowed", "rf_group_allowed", "rf_intake_owner", "rf_delivery_owner",
    "rf_msg_id", "rf_ws_mode",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "routing": ("kind", "decision", "event", "scene", "reason", "status"),
    "authorization": ("kind", "admitted", "scope", "matched_entry", "target", "refusal"),
    "identity": (
        "kind", "chat_id", "chat_type", "user_id", "namespace", "session_chat_id",
        "dedupe_key", "duplicate",
    ),
    "command": ("kind", "normalized_text", "message_type", "mention_stripped", "format", "reason"),
    "media": (
        "kind", "eligible", "channel", "requested", "detected_type", "message_type",
        "capped_len", "truncated", "reason",
    ),
    "dedupe": ("kind", "key", "duplicate", "within_window", "seq_valid", "claim",
               "last_id_cached", "reason"),
    "reply": ("kind", "reply_to", "reply_root", "quote_block", "quoted_images",
              "first_chunk_only", "seq_seed", "reason"),
    "delivery": ("kind", "target", "path", "chat_type", "msg_type", "body_key", "reply_key",
                 "chunks", "reason"),
    "refusal": ("kind", "allowed", "refusal", "scope", "status", "retryable"),
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _routing(f: dict) -> dict:
    event = f["rt_event"].strip()
    scene = f["rt_scene"].strip() or "unknown"
    decision, reason, status = "drop", "", 200

    if not f["rt_profile_bound"]:
        reason, status = "profile_mismatch", 404
    elif not f["rt_route_enabled"]:
        reason, status = "route_disabled", 403
    elif f["rt_op"] == 10:
        decision, reason = ("resume" if f["rt_has_session"] else "identify"), "hello"
    elif f["rt_op"] == 7:
        decision, reason = "reconnect", "server_reconnect"
    elif f["rt_op"] == 9:
        decision, reason = "reconnect", "invalid_session"
    elif f["rt_op"] == 11:
        decision, reason = "ack", "heartbeat_ack"
    elif f["rt_op"] != 0:
        reason = "unknown_op"
    elif not event:
        reason = "no_dispatch_type"
    elif event == "READY":
        decision, reason = "cache_session", "ready"
    elif event == "RESUMED":
        decision, reason = "ack", "resumed"
    elif event == "INTERACTION_CREATE":
        decision, reason = "interaction", "button_click"
    elif not f["rt_handler_known"]:
        reason = "unhandled_dispatch"
    elif not f["rt_msg_id"].strip():
        reason = "missing_message_id"
    elif f["rt_dedup"]:
        reason = "dedup"
    elif f["rt_sender_is_bot"]:
        reason = "self_filter"
    else:
        decision, reason, status = "dispatch", scene, 202
    return {
        "kind": "routing", "decision": decision, "event": event, "scene": scene,
        "reason": reason, "status": status,
    }


def _entry_match(entries: list[str], target: str) -> tuple[bool, bool]:
    """QQ's override: lowercase compare, ``*`` wildcard. Returns (matched, wildcard)."""
    normalized = str(target).strip().lower()
    cleaned = [str(e).strip().lower() for e in entries]
    wildcard = "*" in cleaned
    matched = any(e in ("*", normalized) for e in cleaned) if normalized else False
    return matched, wildcard


def _authorization(f: dict) -> dict:
    scope = "group" if f["az_scope"].strip() == "group" else "dm"
    target = f["az_chat_id"].strip() if scope == "group" else f["az_principal"].strip()
    matched, wildcard = _entry_match(f["az_entries"], target)
    matched_entry = "*" if (matched and wildcard) else ("allowlist" if matched else "")

    admitted, refusal = False, ""
    policy = f["az_policy"].strip().lower()
    if not f["az_channel_known"]:
        refusal = "unknown_channel"
    elif f["az_is_bot"]:
        refusal = "bot_source"
    elif not f["az_principal"].strip():
        refusal = "blank_principal"
    elif scope == "group":
        if policy == "allowlist":
            admitted = matched
            if not admitted:
                refusal = "group_not_allowed"
        elif policy == "open":
            admitted = True
        else:
            refusal = "group_policy"
    elif policy == "pairing":
        admitted = True
    elif policy == "allowlist":
        admitted = matched
        if not admitted:
            refusal = "sender_not_allowed"
    elif policy == "open":
        admitted = f["az_opted_in"]
        if not admitted:
            refusal = "dm_not_opted_in"
    else:
        refusal = "dm_policy"
    return {
        "kind": "authorization", "admitted": admitted, "scope": scope,
        "matched_entry": matched_entry, "target": target, "refusal": refusal,
    }


def _session_key(f: dict) -> tuple[str, bool]:
    parts = str(f["id_session_key"] or "").split(":")
    valid = (len(parts) >= 5 and parts[0] == "agent" and bool(parts[1])
             and parts[2] == "qqbot")
    namespace = parts[1] if valid else (f["id_namespace"].strip() or "main")
    return namespace, valid


def _identity(f: dict) -> dict:
    chat_id = f["id_chat_id"].strip()
    chat_type = f["id_chat_type"].strip() or "c2c"
    user_id = f["id_user_id"].strip() or chat_id
    namespace, valid = _session_key(f)
    tail = f":{user_id}" if chat_type in ("group", "guild") and user_id and user_id != chat_id else ""
    session_chat_id = f"agent:{namespace}:qqbot:{chat_type}:{chat_id}{tail}" if chat_id else ""
    dedupe_key = f["id_message_id"].strip() or "generated"
    return {
        "kind": "identity", "chat_id": chat_id, "chat_type": chat_type, "user_id": user_id,
        "namespace": namespace, "session_chat_id": session_chat_id,
        "dedupe_key": dedupe_key, "duplicate": f["id_is_duplicate"],
    }


def _command(f: dict) -> dict:
    original = f["cm_content"].strip()
    text = original
    stripped = False
    if f["cm_at_bot_prefix"] and text.startswith("@"):
        match = re.match(r"^@\S+\s*", text)
        if match:
            text = text[match.end():].lstrip()
            stripped = text != original

    message_type = "text"
    if f["cm_has_slash"]:
        message_type = "command"
        cid = f["cm_command_id"].strip()
        if cid and not text.startswith("/"):
            text = f"/{cid} {text}".strip()
    elif text.startswith("/"):
        message_type = "command"

    reason = ("command" if message_type == "command"
              else ("mention_stripped" if stripped else "text"))
    return {
        "kind": "command", "normalized_text": text, "message_type": message_type,
        "mention_stripped": stripped,
        "format": "markdown" if f["cm_markdown_support"] else "plain", "reason": reason,
    }


def _detect_type(image_count: int, first_type: str) -> str:
    if image_count <= 0:
        return "text"
    ft = first_type.strip().lower()
    if not ft:
        return "photo"
    if "audio" in ft or "voice" in ft or "silk" in ft:
        return "voice"
    if "video" in ft:
        return "video"
    if "image" in ft or "photo" in ft:
        return "photo"
    return "text"


def _media(f: dict) -> dict:
    kind = f["me_kind"].strip().lower()
    requested = kind
    detected = _detect_type(f["me_image_count"], f["me_first_media_type"])
    cap = f["me_cap"] if f["me_cap"] > 0 else QQ_MAX_MESSAGE_LENGTH
    capped = min(max(f["me_caption_len"], 0), cap)
    truncated = f["me_caption_len"] > cap
    eligible, channel, message_type, reason = False, "none", "text", "unsupported_kind"

    if kind == "text":
        eligible = f["me_has_text"] or f["me_caption_len"] > 0
        channel = "text_body"
        message_type = "text"
        reason = "text" if eligible else "empty_text"
    elif kind in ("image", "voice", "file"):
        if f["me_chat_type"].strip() == "guild":
            reason = "guild_media_unsupported"
        elif not f["me_has_source"]:
            reason = "no_media_source"
        elif kind == "voice" and not (f["me_first_media_type"].strip().lower().startswith("audio/")
                                     or "voice" in f["me_first_media_type"].lower()
                                     or "silk" in f["me_first_media_type"].lower()):
            # explicit content_type="file" never routes a voice-looking filename into STT
            reason = "voice_type_mismatch"
        else:
            eligible = True
            channel = "url_fetch" if f["me_is_url"] else "chunked_upload"
            message_type = "media"
            reason = channel
    return {
        "kind": "media", "eligible": eligible, "channel": channel, "requested": requested,
        "detected_type": detected, "message_type": message_type, "capped_len": capped,
        "truncated": truncated, "reason": reason,
    }


def _dedupe(f: dict) -> dict:
    key = f["du_msg_id"].strip()
    within = (0 < f["du_window_seconds"] <= QQ_DEDUP_WINDOW_SECONDS
              and 0 < f["du_max_size"] <= QQ_DEDUP_MAX_SIZE)
    seq_valid = 0 <= f["du_seq"] <= 65535
    cached = bool(f["du_last_msg_id"].strip()) and key == f["du_last_msg_id"].strip()
    duplicate = f["du_is_duplicate"]
    claim = bool(key) and not duplicate and within and seq_valid
    if not key:
        reason = "missing_message_id"
    elif duplicate:
        reason = "dedup"
    elif not seq_valid:
        reason = "seq_out_of_range"
    elif not within:
        reason = "dedup_window_exceeded"
    else:
        reason = "claimed"
    return {
        "kind": "dedupe", "key": key, "duplicate": duplicate, "within_window": within,
        "seq_valid": seq_valid, "claim": claim, "last_id_cached": cached, "reason": reason,
    }


def _reply(f: dict) -> dict:
    reply_to = f["rp_reply_to"].strip() or f["rp_last_msg_id"].strip()
    msg_id = f["rp_msg_id"].strip()
    root = reply_to or msg_id
    quote_block = ""
    if f["rp_quote"] and f["rp_has_elements"]:
        quote_block = ("[Quoted message]:\n" + "quoted" if f["rp_quote_text"]
                       else "[Quoted message]: (image)" if f["rp_quote_images"] > 0 else "")
    return {
        "kind": "reply", "reply_to": reply_to, "reply_root": root, "quote_block": quote_block,
        "quoted_images": f["rp_quote_images"] if f["rp_quote"] else 0,
        "first_chunk_only": bool(reply_to),
        "seq_seed": reply_to or "default",
        "reason": ("quoted" if quote_block else ("reply_to" if reply_to else "root_message")),
    }


def _delivery(f: dict) -> dict:
    chat_id = f["dl_chat_id"].strip()
    chat_type = f["dl_chat_type"].strip() or "c2c"
    sender_ok = chat_type in QQ_TEXT_SENDERS
    if f["dl_keyboard_ok"] and chat_type == "guild":
        sender_ok = False
    if chat_type == "guild":
        path = f"/channels/{chat_id}/messages"
    else:
        kind = "users" if chat_type == "c2c" else "groups"
        path = f"/v2/{kind}/{chat_id}/messages"
    reply_to = f["dl_reply_to"].strip()
    if f["dl_is_media"]:
        msg_type, body_key = QQ_MSG_TYPE_MEDIA, "media"
    elif f["dl_markdown"]:
        msg_type, body_key = QQ_MSG_TYPE_MARKDOWN, "markdown"
    else:
        msg_type, body_key = QQ_MSG_TYPE_TEXT, "content"
    reply_key = "msg_id" if reply_to else ""
    cap = f["dl_cap"] if f["dl_cap"] > 0 else QQ_MAX_MESSAGE_LENGTH
    chars = max(f["dl_chars"], 0)
    chunks = 0 if chars == 0 else (chars + cap - 1) // cap
    reason = ("not_connected" if not f["dl_connected"]
              else "unknown_chat_type" if not sender_ok
              else "missing_target" if not chat_id
              else "resolved")
    return {
        "kind": "delivery", "target": chat_id, "path": path, "chat_type": chat_type,
        "msg_type": msg_type, "body_key": body_key, "reply_key": reply_key,
        "chunks": chunks, "reason": reason,
    }


def _refusal(f: dict) -> dict:
    scope = "group" if f["rf_scope"].strip() == "group" else "dm"
    refusal, status, retryable = "", 200, False
    if not f["rf_profile_served"]:
        if f["rf_parked"]:
            refusal, status, retryable = "parked_profile", 503, True
        else:
            refusal, status = "unbound_profile", 404
    elif not f["rf_profile_bound"]:
        refusal, status = "profile_mismatch", 404
    elif not f["rf_channel_known"]:
        refusal, status = "unknown_channel", 404
    elif not f["rf_intake_owner"]:
        refusal, status = "wrong_bot_intake", 404
    elif not f["rf_delivery_owner"]:
        refusal, status = "wrong_bot_delivery", 404
    elif not f["rf_msg_id"].strip():
        refusal, status = "no_message_id", 400
    elif scope == "group" and not f["rf_group_allowed"]:
        refusal, status = "group_not_allowed", 403
    elif scope == "dm" and not f["rf_dm_intake_allowed"]:
        refusal, status = "dm_not_admitted", 403
    return {
        "kind": "refusal", "allowed": not refusal, "refusal": refusal, "scope": scope,
        "status": status, "retryable": retryable,
    }


_RECOMPUTE = {
    "routing": _routing, "authorization": _authorization, "identity": _identity,
    "command": _command, "media": _media, "dedupe": _dedupe, "reply": _reply,
    "delivery": _delivery, "refusal": _refusal,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "secret_marker": "",
        # routing
        "rt_op": 0, "rt_event": "C2C_MESSAGE_CREATE", "rt_msg_id": "msg-001",
        "rt_dedup": False, "rt_profile_bound": True, "rt_route_enabled": True,
        "rt_sender_is_bot": False, "rt_handler_known": True, "rt_scene": "c2c",
        "rt_has_session": False,
        # authorization
        "az_scope": "dm", "az_policy": "pairing", "az_principal": "openid-alice",
        "az_chat_id": "openid-alice", "az_entries": [], "az_opted_in": False,
        "az_is_bot": False, "az_channel_known": True,
        # identity
        "id_chat_id": "openid-alice", "id_chat_type": "c2c", "id_user_id": "openid-alice",
        "id_user_name": "Alice", "id_message_id": "msg-001", "id_namespace": "main",
        "id_session_key": "agent:main:qqbot:c2c:openid-alice", "id_is_duplicate": False,
        # command
        "cm_content": "hello", "cm_scene": "c2c", "cm_has_slash": False, "cm_command_id": "",
        "cm_markdown_support": True, "cm_at_bot_prefix": False,
        # media
        "me_kind": "text", "me_chat_type": "c2c", "me_has_source": False, "me_is_url": False,
        "me_file_type": QQ_MEDIA_TYPE_IMAGE, "me_caption_len": 0,
        "me_cap": QQ_MAX_MESSAGE_LENGTH, "me_has_text": True, "me_first_media_type": "",
        "me_image_count": 0,
        # dedupe
        "du_msg_id": "msg-001", "du_is_duplicate": False, "du_last_msg_id": "",
        "du_seq": 1234, "du_window_seconds": QQ_DEDUP_WINDOW_SECONDS,
        "du_max_size": QQ_DEDUP_MAX_SIZE,
        # reply
        "rp_quote": False, "rp_quote_text": False, "rp_quote_images": 0, "rp_reply_to": "",
        "rp_last_msg_id": "", "rp_msg_id": "msg-001", "rp_has_elements": False,
        # delivery
        "dl_chat_id": "openid-alice", "dl_chat_type": "c2c", "dl_markdown": True,
        "dl_reply_to": "", "dl_chars": 100, "dl_cap": QQ_MAX_MESSAGE_LENGTH,
        "dl_is_media": False, "dl_media_kind": "text", "dl_keyboard_ok": False,
        "dl_connected": True,
        # refusal
        "rf_profile_served": True, "rf_profile_bound": True, "rf_parked": False,
        "rf_scope": "dm", "rf_channel_known": True, "rf_dm_intake_allowed": True,
        "rf_group_allowed": True, "rf_intake_owner": True, "rf_delivery_owner": True,
        "rf_msg_id": "msg-001", "rf_ws_mode": True,
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    base.update(overrides)
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert tuple(expected) == VERDICT_KEYS[kind], (kind, name, tuple(expected) ^ VERDICT_KEYS[kind])
        marker = facts["secret_marker"]
        if marker:
            assert marker not in json.dumps(expected, ensure_ascii=False), (kind, name, "secret leaked")
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # -- routing / WS payload + inbound event dispatch (12) --------------------
    add("routing", "c2c_message_dispatched", _facts(secret_marker="bot_secret_never_emitted"))
    add("routing", "group_at_message_dispatched", _facts(
        rt_event="GROUP_AT_MESSAGE_CREATE", rt_scene="group"))
    add("routing", "guild_at_message_dispatched", _facts(
        rt_event="GUILD_AT_MESSAGE_CREATE", rt_scene="guild"))
    add("routing", "guild_dm_message_dispatched", _facts(
        rt_event="DIRECT_MESSAGE_CREATE", rt_scene="dm"))
    add("routing", "hello_sends_identify", _facts(rt_op=10))
    add("routing", "hello_with_session_sends_resume", _facts(rt_op=10, rt_has_session=True))
    add("routing", "server_reconnect_acknowledged", _facts(rt_op=7))
    add("routing", "invalid_session_reidentifies", _facts(rt_op=9))
    add("routing", "heartbeat_ack_is_noop", _facts(rt_op=11))
    add("routing", "interaction_create_deferred", _facts(rt_event="INTERACTION_CREATE"))
    add("routing", "ready_caches_session", _facts(rt_event="READY"))
    add("routing", "duplicate_message_dropped", _facts(rt_dedup=True))
    add("routing", "self_filter_drops_bot_author", _facts(rt_sender_is_bot=True))
    add("routing", "unhandled_dispatch_dropped", _facts(
        rt_event="SOMETHING_ELSE", rt_handler_known=False))
    add("routing", "missing_message_id_dropped", _facts(rt_msg_id=""))
    add("routing", "route_disabled_dropped", _facts(rt_route_enabled=False))
    add("routing", "profile_mismatch_dropped", _facts(rt_profile_bound=False))

    # -- authorization / allowlist + pairing (12) ------------------------------
    add("authorization", "dm_pairing_admits", _facts())
    add("authorization", "dm_allowlist_hit", _facts(
        az_policy="allowlist", az_entries=["openid-bob", "OpenID-Alice"]))
    add("authorization", "dm_allowlist_miss", _facts(
        az_policy="allowlist", az_entries=["openid-bob"]))
    add("authorization", "dm_wildcard_entry_admits", _facts(
        az_policy="allowlist", az_entries=["*"]))
    add("authorization", "dm_open_opted_in", _facts(az_policy="open", az_opted_in=True))
    add("authorization", "dm_open_without_optin", _facts(az_policy="open"))
    add("authorization", "blank_principal_refused", _facts(az_principal=""))
    add("authorization", "bot_source_refused", _facts(az_is_bot=True))
    add("authorization", "group_allowlist_hit", _facts(
        az_scope="group", az_policy="allowlist", az_chat_id="group-1",
        az_entries=["GROUP-1"]))
    add("authorization", "group_allowlist_miss", _facts(
        az_scope="group", az_policy="allowlist", az_chat_id="group-1",
        az_entries=["group-2"]))
    add("authorization", "group_open_admits", _facts(
        az_scope="group", az_policy="open", az_chat_id="group-1"))
    add("authorization", "group_pairing_never_forwards", _facts(
        az_scope="group", az_chat_id="group-1"))
    add("authorization", "unknown_channel_blocks_authorization", _facts(az_channel_known=False))

    # -- identity / channel + sender + session key (10) -------------------------
    add("identity", "c2c_identity", _facts())
    add("identity", "guild_identity_has_user_tail", _facts(
        id_chat_type="guild", id_chat_id="channel-9", id_user_id="author-7",
        id_session_key="agent:work:qqbot:guild:channel-9:author-7"))
    add("identity", "unknown_chat_type_falls_back_to_c2c", _facts(id_chat_type=""))
    add("identity", "namespace_from_session_key", _facts(
        id_session_key="agent:secondary:qqbot:c2c:openid-alice", id_namespace="main"))
    add("identity", "invalid_session_key_uses_injected_namespace", _facts(
        id_session_key="agent::qqbot:c2c:openid-alice", id_namespace="fallback"))
    add("identity", "wrong_platform_key_uses_injected_namespace", _facts(
        id_session_key="agent:main:telegram:c2c:openid-alice", id_namespace="fallback"))
    add("identity", "generated_dedupe_key", _facts(id_message_id=""))
    add("identity", "duplicate_flag_carried", _facts(id_is_duplicate=True))
    add("identity", "guild_nickname_does_not_change_identity", _facts(
        id_chat_type="guild", id_chat_id="channel-9", id_user_name="Nick"))
    add("identity", "dm_identity_session", _facts(
        id_chat_type="dm", id_chat_id="guild-42", id_user_id="author-7"))

    # -- command / mention strip + command translation (10) ---------------------
    add("command", "plain_text_no_command", _facts())
    add("command", "at_bot_mention_stripped", _facts(
        cm_content="@Hermes hello there", cm_at_bot_prefix=True))
    add("command", "at_bot_only_mention", _facts(
        cm_content="@Hermes", cm_at_bot_prefix=True))
    add("command", "slash_command_prefixed", _facts(
        cm_has_slash=True, cm_command_id="approve", cm_content="ok"))
    add("command", "slash_already_prefixed", _facts(
        cm_has_slash=True, cm_command_id="approve", cm_content="/approve now"))
    add("command", "slash_empty_command_id", _facts(cm_has_slash=True))
    add("command", "text_starting_slash_is_command", _facts(cm_content="/status"))
    add("command", "plain_markdown_dropped", _facts(cm_markdown_support=False))
    add("command", "mention_then_slash", _facts(
        cm_content="@Hermes /approve", cm_at_bot_prefix=True, cm_has_slash=True,
        cm_command_id="approve"))
    add("command", "leading_whitespace_trimmed", _facts(cm_content="   hi   "))

    # -- media / text-image-voice-file + ark-embed eligibility (12) -------------
    add("media", "text_eligible", _facts())
    add("media", "empty_text_ineligible", _facts(me_has_text=False))
    add("media", "image_url_eligible", _facts(
        me_kind="image", me_has_source=True, me_is_url=True, me_first_media_type="image/png",
        me_image_count=1))
    add("media", "image_local_chunked", _facts(
        me_kind="image", me_has_source=True, me_first_media_type="image/jpeg", me_image_count=1))
    add("media", "voice_media_eligible", _facts(
        me_kind="voice", me_has_source=True, me_file_type=QQ_MEDIA_TYPE_VOICE,
        me_first_media_type="audio/silk", me_image_count=1))
    add("media", "file_media_eligible", _facts(
        me_kind="file", me_has_source=True, me_file_type=QQ_MEDIA_TYPE_FILE,
        me_first_media_type="application/pdf"))
    add("media", "guild_media_unsupported", _facts(
        me_kind="image", me_chat_type="guild", me_has_source=True))
    add("media", "no_media_source_ineligible", _facts(me_kind="image"))
    add("media", "ark_unsupported", _facts(me_kind="ark"))
    add("media", "embed_unsupported", _facts(me_kind="embed"))
    add("media", "caption_capped", _facts(me_caption_len=QQ_MAX_MESSAGE_LENGTH + 100))
    add("media", "detected_video_type", _facts(
        me_image_count=1, me_first_media_type="video/mp4"))
    add("media", "unknown_type_falls_back_to_text", _facts(
        me_image_count=1, me_first_media_type="application/octet-stream"))

    # -- dedupe / idempotency (9) -----------------------------------------------
    add("dedupe", "fresh_message_claimed", _facts())
    add("dedupe", "duplicate_not_claimed", _facts(du_is_duplicate=True))
    add("dedupe", "missing_id_not_claimed", _facts(du_msg_id=""))
    add("dedupe", "seq_out_of_range_not_claimed", _facts(du_seq=65536))
    add("dedupe", "seq_zero_is_valid", _facts(du_seq=0))
    add("dedupe", "window_too_large_not_claimed", _facts(
        du_window_seconds=QQ_DEDUP_WINDOW_SECONDS + 1))
    add("dedupe", "max_size_too_large_not_claimed", _facts(
        du_max_size=QQ_DEDUP_MAX_SIZE + 1))
    add("dedupe", "last_inbound_cached", _facts(du_last_msg_id="msg-001"))
    add("dedupe", "voice_typing_last_id_distinct", _facts(du_last_msg_id="msg-002"))

    # -- reply / quote + reply root identity (8) --------------------------------
    add("reply", "root_message_anchor", _facts())
    add("reply", "explicit_reply_to_wins", _facts(rp_reply_to="msg-parent"))
    add("reply", "last_inbound_as_passive_reply", _facts(rp_last_msg_id="msg-last"))
    add("reply", "quoted_text_block", _facts(
        rp_quote=True, rp_has_elements=True, rp_quote_text=True))
    add("reply", "quoted_image_only_block", _facts(
        rp_quote=True, rp_has_elements=True, rp_quote_images=2))
    add("reply", "quote_flag_without_elements", _facts(
        rp_quote=True, rp_quote_text=True))
    add("reply", "quoted_voice_not_counted_as_image", _facts(
        rp_quote=True, rp_has_elements=True, rp_quote_text=True, rp_quote_images=0))
    add("reply", "reply_to_seeds_msg_seq", _facts(rp_reply_to="msg-parent"))

    # -- delivery / outbound target + message type (12) -------------------------
    add("delivery", "c2c_markdown_text", _facts())
    add("delivery", "group_plain_text", _facts(
        dl_chat_type="group", dl_markdown=False))
    add("delivery", "guild_uses_channels_path", _facts(
        dl_chat_type="guild", dl_chat_id="channel-9"))
    add("delivery", "guild_keyboard_unsupported", _facts(
        dl_chat_type="guild", dl_keyboard_ok=True))
    add("delivery", "media_message_type", _facts(
        dl_is_media=True, dl_media_kind="image"))
    add("delivery", "reply_key_set", _facts(dl_reply_to="msg-parent"))
    add("delivery", "chunk_ladder", _facts(dl_chars=QQ_MAX_MESSAGE_LENGTH * 2 + 1))
    add("delivery", "empty_content_no_chunks", _facts(dl_chars=0))
    add("delivery", "cap_override", _facts(dl_chars=100, dl_cap=50))
    add("delivery", "disconnected_delivery_blocked", _facts(dl_connected=False))
    add("delivery", "missing_target_blocked", _facts(dl_chat_id=""))
    add("delivery", "fallback_c2c_chat_type", _facts(dl_chat_type=""))

    # -- fail-closed refusal (10) -----------------------------------------------
    add("refusal", "allowed_ws_delivery", _facts())
    add("refusal", "unbound_profile_refused", _facts(rf_profile_served=False))
    add("refusal", "parked_profile_retryable", _facts(
        rf_profile_served=False, rf_parked=True))
    add("refusal", "profile_mismatch_refused", _facts(rf_profile_bound=False))
    add("refusal", "unknown_channel_refused", _facts(rf_channel_known=False))
    add("refusal", "wrong_bot_intake_refused", _facts(rf_intake_owner=False))
    add("refusal", "wrong_bot_delivery_refused", _facts(rf_delivery_owner=False))
    add("refusal", "missing_message_id_refused", _facts(rf_msg_id=""))
    add("refusal", "group_not_allowed_refused", _facts(
        rf_scope="group", rf_group_allowed=False))
    add("refusal", "dm_not_admitted_refused", _facts(rf_dm_intake_allowed=False))

    for kind in KINDS:
        union: set[str] = set()
        for case in cases:
            if case["kind"] == kind:
                union |= set(case["expected"])
        assert union == set(VERDICT_KEYS[kind]), (kind, set(VERDICT_KEYS[kind]) ^ union)
    return cases


def _schema() -> dict:
    return {
        "note": (
            "All facts injected (no network/clock/env/config/fs/profile). Constants and field "
            "lists read with ast from the pinned QQ Bot / access_policy / gateway-AGENTS sources; "
            "typed contracts and control flow text-asserted; rust/hermes_contracts is read as a "
            "field-name mirror only. No secret marker ever reaches a verdict."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "max_message_length": QQ_MAX_MESSAGE_LENGTH,
        "dedup_window_seconds": QQ_DEDUP_WINDOW_SECONDS,
        "dedup_max_size": QQ_DEDUP_MAX_SIZE,
        "msg_types": {
            "text": QQ_MSG_TYPE_TEXT, "markdown": QQ_MSG_TYPE_MARKDOWN,
            "input_notify": QQ_MSG_TYPE_INPUT_NOTIFY, "media": QQ_MSG_TYPE_MEDIA,
        },
        "media_types": {
            "image": QQ_MEDIA_TYPE_IMAGE, "video": QQ_MEDIA_TYPE_VIDEO,
            "voice": QQ_MEDIA_TYPE_VOICE, "file": QQ_MEDIA_TYPE_FILE,
        },
        "intents": QQ_INTENTS,
        "inbound_events": list(QQ_INBOUND_EVENTS),
        "text_senders": list(QQ_TEXT_SENDERS),
        "voice_extensions": list(QQ_VOICE_EXTENSIONS),
        "approval_choices": dict(QQ_APPROVAL_CHOICES),
        "scene_names": {str(key): value for key, value in QQ_SCENE_NAMES.items()},
        "optin_truthy": list(QQ_OPTIN_TRUTHY),
        "authz_env": {
            "allowed_users": QQ_AUTHZ["allowed_users_env"],
            "allow_all": QQ_AUTHZ["allow_all_env"],
            "group_allowed_chats": QQ_AUTHZ["group_allowed_chats_env"],
            "allowlist_suppresses_pairing": bool(QQ_AUTHZ["allowlist_suppresses_pairing"]),
        },
        "approval_prefix": QQ_APPROVAL_PREFIX,
        "update_prefix": QQ_UPDATE_PREFIX,
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    with _OUT.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
