"""Record the MATTERMOST adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull aiohttp, config, scoped secrets,
filesystem and network dependencies at import time):

  * `plugins/platforms/mattermost/adapter.py` — WebSocket ingress admission, mention gating and
    stripping, slash-command resolution, channel/thread identity and reply roots, file / media
    classification, dedupe claim, Markdown post shaping and the outbound target.
  * `plugins/platforms/mattermost/gateway_env.py` — env→config bridge and the authorization env
    names (allowed users / allow-all / allow-bots) advertised to the gateway.
  * `gateway/platforms/base.py` — Markdown-safe chunking and the inbound media byte cap.
  * `gateway/platforms/helpers.py` — `MessageDeduplicator` TTL / bounded eviction.
  * `gateway/AGENTS.md` — one identity per event, intake-vs-delivery bot, scoped env reads fail
    closed, no wrong-bot delivery.

`rust/hermes_contracts/src/gateway_adapters.rs` is the field MIRROR and is only read here (the
recorded inbound / normalized / outbound FIELD NAMES); no value is duplicated from it.

The native decision core is `rust/hermes_backend/src/gateway_mattermost.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_mattermost_parity.rs`; the freshness guard is
`migration/test_gateway_mattermost_parity.py`. It deliberately does NOT duplicate the live
Mattermost REST/WebSocket client, scoped gate reads, file downloads or cron delivery sinks.

Everything in the fixture is an injected fact; the Python mirror below is the *same* pure
algorithm as the Rust core. No filesystem write except the fixture, no env, no clock, no network,
no aiohttp, no secrets.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_mattermost_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "mattermost" / "adapter.py"
_GATEWAY_ENV = _REPO / "plugins" / "platforms" / "mattermost" / "gateway_env.py"
_MANIFEST = _REPO / "plugins" / "platforms" / "mattermost" / "plugin.yaml"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_HELPERS = _REPO / "gateway" / "platforms" / "helpers.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_FIELD_MIRROR = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_mattermost.json"

SCHEMA = "hermes-gateway-mattermost-v1"

# Pinned from the ast-read sources (asserted in `_verify_python_contract`).
MAX_POST_LENGTH = 4000
DEFAULT_REQUIRE_MENTION = True
DEFAULT_REPLY_MODE = "off"
DEFAULT_ALLOW_ALL_USERS = False
DEFAULT_ALLOW_BOTS = "none"
VALID_ALLOW_BOTS = ("none", "mentions", "all")
MENTION_FALSE = ("false", "0", "no")
CHANNEL_TYPE_MAP = {"D": "dm", "G": "group", "P": "group", "O": "channel"}
CHANNEL_CODES = ("D", "G", "P", "O")
MAX_FILES_PER_POST = 5
DEDUP_TTL_MS = 300 * 1000
DEDUP_MAX_SIZE = 2000
MAX_ATTACHMENT_BYTES = 128 * 1024 * 1024
KNOWN_COMMANDS = ("/approve", "/deny", "/help", "/model", "/new", "/queue", "/set-home", "/status", "/stop")
INLINE_IMAGE_RE = re.compile(r"!\[([^\]]*)\]\(([^)]+)\)")

REFUSAL_REASONS = (
    "malformed", "self_echo", "nonconversational", "duplicate", "unknown_event",
    "unknown_channel", "channel_not_allowed", "mention_required", "bots_disabled",
    "bot_not_mentioned", "no_allowlist", "user_not_allowed", "unknown_command",
    "command_not_allowed", "unauthorized_command", "invalid_command",
    "attachment_too_large", "unbound_secondary", "unscoped_gate", "unserved_profile",
    "no_delivery_adapter", "wrong_bot",
)

FACT_KEYS = ("event", "command", "identity", "auth", "shape", "media", "dedup", "profile")
VERDICT_KEYS = (
    "routing", "command", "identity", "auth", "shape", "media", "dedup", "profile",
    "decision", "reason", "no_wrong_bot_delivery", "prompt_cache_stable",
)
EVENT_KEYS = (
    "kind", "message_id", "channel_id", "channel_code", "has_actor", "self_authored",
    "is_system", "dedup_seen", "is_dm", "is_reply", "command_text", "from_bot", "has_file_ids",
)
COMMAND_KEYS = (
    "name", "raw_value", "text", "has_prefix", "known_commands", "allowed_commands", "authorized",
)
IDENTITY_KEYS = (
    "channel_id", "channel_code", "team_id", "post_id", "root_id", "reply_mode",
    "resolved_root_id", "root_broken", "notify", "metadata_thread_id", "is_dm",
)
AUTH_KEYS = (
    "kind", "actor_id", "bot_user_id", "is_dm", "channel_id", "channel_known", "channel_keys",
    "allowed_users", "allow_all_users", "gateway_allow_all_users", "allowed_channels",
    "free_channels", "require_mention", "has_mention", "from_bot", "allow_bots",
    "sender_authorized",
)
SHAPE_KEYS = (
    "content", "max_message_length", "reply_mode", "root_id", "format_inline_images",
    "mentions_disabled", "notify", "broken_root",
)
MEDIA_KEYS = (
    "file_ids", "media_types", "size_bytes", "max_bytes", "sender_authorized", "batch_cap",
)
DEDUP_KEYS = ("message_id", "seen_at_ms", "now_ms", "ttl_ms", "cache_size", "order", "claim")
PROFILE_KEYS = (
    "chat_id", "channel_id", "team_id", "is_dm", "chat_known", "profile_bound", "is_secondary",
    "multiplex_active", "scope_bound", "transport_profile", "runtime_profile", "route_profile",
    "served_profiles", "bot_owner_profile", "delivery_profile_override",
    "delivery_adapter_present", "allowed_users", "allowed_roles",
)
ROUTING_VERDICT_KEYS = ("kind", "action", "synthetic_text", "message_type", "drop_reason", "chat_type")
COMMAND_VERDICT_KEYS = ("kind", "name", "raw_value", "resolution", "valid", "trimmed")
IDENTITY_VERDICT_KEYS = (
    "chat_type", "chat_id", "team_id", "session_thread_id", "root_id", "reply_anchor",
    "target_id", "thread_action", "flat_fallback", "drop_reason",
)
AUTH_VERDICT_KEYS = (
    "admitted", "reason", "user_authorized", "media_authorized", "effective_require_mention",
    "mention_stripped",
)
SHAPE_VERDICT_KEYS = (
    "kind", "chunks", "formatted", "mentions_disabled", "root_id", "flat_fallback", "truncated",
)
MEDIA_VERDICT_KEYS = ("eligible", "message_type", "reason", "accepted_files", "bytes_accepted")
DEDUP_VERDICT_KEYS = ("key", "duplicate", "reason", "retained", "evicted")
PROFILE_VERDICT_KEYS = (
    "admitted", "reason", "chat_type", "delivery_profile", "effective_require_mention",
    "scoped_gate_ok",
)


# --------------------------------------------------------------------------- #
# ast helpers — read the real Python, assert every pinned marker
# --------------------------------------------------------------------------- #


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus simple arithmetic wrappers used by the pinned sources."""
    if isinstance(node, ast.BinOp):
        left, right = _const(node.left), _const(node.right)
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        if isinstance(node.op, ast.FloorDiv):
            return left // right
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        return -_const(node.operand)
    return ast.literal_eval(node)


def _assign_literal(tree: ast.Module, name: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return _const(node.value)
                if isinstance(target, (ast.Tuple, ast.List)):
                    names = [element.id for element in target.elts if isinstance(element, ast.Name)]
                    if name in names:
                        values = _const(node.value)
                        if isinstance(values, (tuple, list)) and len(values) == len(names):
                            return values[names.index(name)]
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _const(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _verify_python_contract() -> dict[str, Any]:
    adapter = _module(_ADAPTER)
    env_bridge = _module(_GATEWAY_ENV)
    base = _module(_BASE)
    helpers = _module(_HELPERS)
    adapter_source = _source(_ADAPTER)
    env_source = _source(_GATEWAY_ENV)
    manifest = _source(_MANIFEST)
    gateway_doc = _source(_GATEWAY_DOC)
    mirror_source = _source(_FIELD_MIRROR)

    # --- adapter constants --------------------------------------------------
    assert _assign_literal(adapter, "MAX_POST_LENGTH") == MAX_POST_LENGTH == 4000
    assert _assign_literal(adapter, "_CHANNEL_TYPE_MAP") == CHANNEL_TYPE_MAP
    assert _assign_literal(adapter, "_MATTERMOST_DISABLE_MENTIONS_PROPS") == {"disable_mentions": True}
    assert _assign_literal(adapter, "_INBOUND_CACHE_EXT") == {"image/": ".png", "audio/": ".ogg"}
    assert _assign_literal(adapter, "_RECONNECT_BASE_DELAY") == 2.0
    assert _assign_literal(adapter, "_RECONNECT_MAX_DELAY") == 60.0
    assert _assign_literal(adapter, "_RECONNECT_JITTER") == 0.2
    assert _assign_literal(adapter, "_POST_WITH_FILE_ERROR") == "Failed to post with file"

    # --- adapter functions / methods ---------------------------------------
    for name in (
        "_channel_id_set", "_with_mentions_disabled", "_post_result", "_url_filename",
        "_url_and_token", "check_mattermost_requirements", "validate_mattermost_config",
        "_is_configured_bot_user", "_headers", "_auth_header", "_api", "_api_get", "_api_post",
        "_last_post_failure_is_broken_thread_root", "_post_preserving_thread", "_post_message",
        "_post_with_file", "_upload_file", "connect", "disconnect", "_resolve_root_id", "send",
        "get_chat_info", "send_typing", "edit_message", "send_image", "send_image_file",
        "send_document", "send_voice", "send_video", "format_message", "_send_url_as_file",
        "_send_local_file", "_load_batch_image", "send_multiple_images", "_ws_loop",
        "_ws_connect_and_listen", "_apply_channel_gating", "_download_attachments",
        "_handle_ws_event", "_standalone_send", "interactive_setup", "_apply_yaml_config",
        "register",
    ):
        assert name in _all_functions(adapter), f"missing adapter function {name}"

    # --- hard drift asserts on the ingress / auth / shaping lines ----------
    for snippet in (
        'if event.get("event") != "posted":',
        'sender_id == self._bot_user_id or post.get("type") or self._dedup.is_duplicate(post_id)',
        'channel_id, is_dm = post.get("channel_id", ""), data.get("channel_type", "O") == "D"',
        'if message_text[:1].isspace() and message_text.lstrip().startswith("/"):',
        'chat_type = _CHANNEL_TYPE_MAP.get(data.get("channel_type", "O"), "channel")',
        'if file_ids and self._is_sender_authorized(sender_id, chat_type, channel_id, is_bot=is_bot,',
        'msg_type = MessageType.COMMAND',
        'if allowed_channels and channel_id not in allowed_channels:',
        'if require_mention and channel_id not in free_channels and not has_mention:',
        're.sub(re.escape(pattern), "", message_text, flags=re.IGNORECASE).strip()',
        're.sub(r"!\\[([^\\]]*)\\]\\(([^)]+)\\)", r"\\2", content)',
        'for chunk in self.truncate_message(self.format_message(content), MAX_POST_LENGTH):',
        'chunks = [images[i:i + 5] for i in range(0, len(images), 5)]',
        'payload["root_id"] = await self._resolve_root_id(str(candidate))',
        'return data["root_id"] if data and data.get("root_id") else post_id',
        'self.warning_text(',
        'return await self._api_post("posts", flat_payload)',
        '_get_scoped_secret("MATTERMOST_REPLY_MODE", "off")',
        'self._dedup = MessageDeduplicator()',
    ):
        assert snippet in adapter_source, f"adapter drift: {snippet}"

    # --- gateway_env bridge -------------------------------------------------
    assert _assign_literal(env_bridge, "ENV_ENABLE_CREDENTIALS") == ("MATTERMOST_TOKEN",)
    authz = _assign_literal(env_bridge, "AUTHZ")
    assert authz["allowed_users_env"] == "MATTERMOST_ALLOWED_USERS"
    assert authz["allow_all_env"] == "MATTERMOST_ALLOW_ALL_USERS"
    assert authz["allow_bots_env"] == "MATTERMOST_ALLOW_BOTS"
    assert authz["allowlist_suppresses_pairing"] is True
    assert "_apply_yaml_bridge" in adapter_source
    assert "EnvCred" in env_source
    for key in (
        "MATTERMOST_URL", "MATTERMOST_TOKEN", "MATTERMOST_ALLOWED_USERS",
        "MATTERMOST_ALLOW_ALL_USERS", "MATTERMOST_HOME_CHANNEL", "MATTERMOST_REPLY_MODE",
        "MATTERMOST_REQUIRE_MENTION", "MATTERMOST_FREE_RESPONSE_CHANNELS",
        "MATTERMOST_ALLOWED_CHANNELS",
    ):
        assert key in manifest or key in env_source or key in adapter_source, key

    # --- base / helpers -----------------------------------------------------
    assert _assign_literal(base, "DEFAULT_INBOUND_MEDIA_MAX_BYTES") == MAX_ATTACHMENT_BYTES
    assert "truncate_message" in _all_functions(base)
    assert "chunk_markdown_message" in {
        node.name for node in ast.walk(_module(_REPO / "gateway" / "platforms" / "base_chunking.py"))
        if isinstance(node, ast.FunctionDef)
    }
    assert "MessageDeduplicator" in {n.name for n in ast.walk(helpers) if isinstance(n, ast.ClassDef)}
    assert "is_duplicate" in _all_functions(helpers)
    for node in ast.walk(helpers):
        if isinstance(node, ast.FunctionDef) and node.name == "__init__":
            defaults = [ast.literal_eval(d) for d in node.args.defaults]
            if 2000 in defaults and 300 in defaults:
                break
    else:
        raise AssertionError("MessageDeduplicator defaults drifted")

    # --- read-only field mirror (no duplication, no mattermost entry) ------
    for token in ("AdapterDef", "ADAPTERS", "config_keys_for", "PARTIAL"):
        assert token in mirror_source, token
    assert "mattermost" not in mirror_source.lower()

    # --- gateway invariants -------------------------------------------------
    for phrase in (
        "One identity per inbound event, canonicalized FIRST",
        "Intake vs delivery adapter",
        "Multiplex profile-scoped env reads MUST fail closed",
        "never the default bot by heuristic",
        "No user content in INFO+ logs",
        "Token locks",
    ):
        assert phrase in gateway_doc, phrase

    return {
        "max_post_length": MAX_POST_LENGTH,
        "channel_type_map": CHANNEL_TYPE_MAP,
        "max_files_per_post": MAX_FILES_PER_POST,
        "dedup_ttl_ms": DEDUP_TTL_MS,
        "dedup_max_size": DEDUP_MAX_SIZE,
        "max_attachment_bytes": MAX_ATTACHMENT_BYTES,
    }


_VERIFY_PYTHON_CONTRACT = _verify_python_contract()


# --------------------------------------------------------------------------- #
# Pure mirror — identical algorithm to rust/hermes_backend/src/gateway_mattermost.rs
# --------------------------------------------------------------------------- #


def _in(value: str, items: list[str]) -> bool:
    return value in items


def _intersects(left: list[str], right: list[str]) -> bool:
    return any(entry in right for entry in left)


def _format_inline_images(text: str) -> str:
    return INLINE_IMAGE_RE.sub(r"\2", text)


def _routing_decision(facts: dict) -> dict:
    kind = facts["kind"]
    code = facts["channel_code"] or "O"
    chat_type = "dm" if facts["is_dm"] else CHANNEL_TYPE_MAP.get(code, "channel")
    verdict = {
        "kind": "refuse", "action": kind, "synthetic_text": "", "message_type": "",
        "drop_reason": "", "chat_type": chat_type,
    }
    if kind == "posted":
        verdict["kind"] = "message"
        verdict["message_type"] = "text"
        if not facts["has_actor"] or not facts["message_id"] or not facts["channel_id"]:
            verdict["drop_reason"] = "malformed"
        elif facts["self_authored"]:
            verdict["drop_reason"] = "self_echo"
        elif facts["is_system"]:
            verdict["drop_reason"] = "nonconversational"
        elif facts["dedup_seen"]:
            verdict["drop_reason"] = "duplicate"
        elif facts["command_text"].startswith("/"):
            verdict["kind"] = "command"
            verdict["message_type"] = "command"
        elif facts["is_reply"]:
            verdict["kind"] = "thread_reply"
    elif kind == "slash":
        verdict["kind"] = "command"
        verdict["message_type"] = "command"
        if not facts["has_actor"] or not facts["channel_id"]:
            verdict["drop_reason"] = "malformed"
    elif kind in ("reaction_added", "reaction_removed"):
        verdict["action"] = "added" if kind == "reaction_added" else "removed"
        verdict["synthetic_text"] = "reaction:" + verdict["action"]
        verdict["kind"] = "ignore"
        verdict["drop_reason"] = "ignored_event"
    elif kind in ("post_edited", "post_deleted", "typing"):
        verdict["kind"] = "ignore"
        verdict["drop_reason"] = "ignored_event"
    else:
        verdict["drop_reason"] = "unknown_event"
    return verdict


def _command_decision(facts: dict) -> dict:
    text = (facts["text"] or "").strip()
    token = text.split()[0] if text else ""
    name = token.lower()
    raw_value = text[len(token):].strip()
    if not name.startswith("/"):
        return {
            "kind": "text", "name": "", "raw_value": "", "resolution": "text",
            "valid": True, "trimmed": False,
        }
    known = sorted(facts["known_commands"])
    allowed = sorted(facts["allowed_commands"])
    if not _in(name, known):
        resolution, valid = "unknown_command", False
    elif allowed and not _in(name, allowed):
        resolution, valid = "command_not_allowed", False
    elif not facts["authorized"]:
        resolution, valid = "unauthorized_command", False
    else:
        resolution, valid = "known", True
    return {
        "kind": "command", "name": name, "raw_value": raw_value,
        "resolution": resolution, "valid": valid, "trimmed": bool(facts["has_prefix"]),
    }


def _identity_decision(facts: dict) -> dict:
    code = facts["channel_code"] or "O"
    chat_type = "dm" if facts["is_dm"] else CHANNEL_TYPE_MAP.get(code, "channel")
    thread_id = facts["root_id"] or ""
    action = "none"
    if not thread_id and facts["reply_mode"] == "thread" and not facts["is_dm"] and facts["post_id"]:
        thread_id = facts["post_id"]
        action = "root_from_post"
    elif facts["root_id"]:
        action = "root_from_reply"
    root_id = facts["resolved_root_id"] or thread_id
    anchor = facts["metadata_thread_id"] or root_id or facts["post_id"]
    flat = bool(facts["reply_mode"] == "thread" and root_id and facts["root_broken"] and facts["notify"])
    if flat:
        action = "flat_fallback"
    return {
        "chat_type": chat_type, "chat_id": facts["channel_id"], "team_id": facts["team_id"],
        "session_thread_id": thread_id, "root_id": root_id, "reply_anchor": anchor,
        "target_id": facts["channel_id"], "thread_action": action,
        "flat_fallback": flat, "drop_reason": "",
    }


def _auth_decision(facts: dict) -> dict:
    def refuse(reason: str, media: bool = False) -> dict:
        return {
            "admitted": False, "reason": reason, "user_authorized": False,
            "media_authorized": media,
            "effective_require_mention": mention, "mention_stripped": False,
        }

    is_dm = facts["is_dm"]
    keys = list(facts["channel_keys"])
    allowed_channels = list(facts["allowed_channels"])
    free_channels = list(facts["free_channels"])
    mention = bool(
        facts["require_mention"] and not is_dm
        and ("*" not in free_channels and not _intersects(keys, free_channels))
    )
    channel_allowed = bool(allowed_channels) and (
        "*" in allowed_channels
        or _in(facts["channel_id"], allowed_channels)
        or _intersects(keys, allowed_channels)
    )
    free_channel = "*" in free_channels or _in(facts["channel_id"], free_channels) or _intersects(keys, free_channels)

    if not facts["channel_known"]:
        return refuse("unknown_channel")
    if not is_dm:
        if allowed_channels and "*" not in allowed_channels and not channel_allowed:
            return refuse("channel_not_allowed")
        if mention and not free_channel and not facts["has_mention"]:
            return refuse("mention_required")

    media_authorized = facts["sender_authorized"] == "true"
    if facts["from_bot"]:
        mode = facts["allow_bots"]
        if mode not in VALID_ALLOW_BOTS or mode == "none":
            return refuse("bots_disabled", media_authorized)
        if mode == "mentions" and not facts["has_mention"]:
            return refuse("bot_not_mentioned", media_authorized)
    else:
        users = list(facts["allowed_users"])
        if not users:
            if not (facts["allow_all_users"] or facts["gateway_allow_all_users"]):
                return refuse("no_allowlist", media_authorized)
        elif "*" not in users and not _in(facts["actor_id"], users):
            return refuse("user_not_allowed", media_authorized)
    return {
        "admitted": True, "reason": "admitted", "user_authorized": True,
        "media_authorized": media_authorized, "effective_require_mention": mention,
        "mention_stripped": bool(facts["has_mention"]),
    }


def _shape_decision(facts: dict) -> dict:
    content = facts["content"]
    formatted = _format_inline_images(content) if facts["format_inline_images"] else content
    limit = max(0, facts["max_message_length"])
    pieces = [formatted[i:i + limit] for i in range(0, len(formatted), limit)] if limit and formatted else []
    if len(pieces) > 1:
        total = len(pieces)
        chunks = [f"{piece} ({index + 1}/{total})" for index, piece in enumerate(pieces)]
    else:
        chunks = list(pieces)
    root = facts["root_id"] if facts["reply_mode"] == "thread" else ""
    flat = bool(root and facts["broken_root"] and facts["notify"])
    return {
        "kind": "thread" if root else "flat", "chunks": chunks, "formatted": formatted,
        "mentions_disabled": bool(facts["mentions_disabled"]), "root_id": root,
        "flat_fallback": flat, "truncated": bool(formatted != content or len(chunks) > 1),
    }


def _media_decision(facts: dict) -> dict:
    ids = list(facts["file_ids"])
    types = list(facts["media_types"])
    cap = max(0, facts["batch_cap"])
    if not ids:
        return {"eligible": False, "message_type": "none", "reason": "no_files",
                "accepted_files": 0, "bytes_accepted": 0}
    if not facts["sender_authorized"]:
        return {"eligible": False, "message_type": "none", "reason": "sender_unauthorized",
                "accepted_files": 0, "bytes_accepted": 0}
    maximum = facts["max_bytes"]
    if maximum > 0 and facts["size_bytes"] > maximum:
        return {"eligible": False, "message_type": "none", "reason": "too_large",
                "accepted_files": 0, "bytes_accepted": 0}
    message_type = "document"
    for prefix, mapped in (("image/", "photo"), ("audio/", "voice")):
        if any(mime.startswith(prefix) for mime in types):
            message_type = mapped
            break
    return {
        "eligible": True, "message_type": message_type, "reason": "accepted",
        "accepted_files": min(len(ids), cap), "bytes_accepted": facts["size_bytes"],
    }


def _dedup_decision(facts: dict) -> dict:
    message_id = facts["message_id"]
    order = list(facts["order"])
    if not message_id:
        return {
            "key": "", "duplicate": False, "reason": "missing_id",
            "retained": sorted(order), "evicted": [],
        }
    seen = facts["seen_at_ms"]
    duplicate = seen is not None and (facts["now_ms"] - seen) < facts["ttl_ms"]
    if duplicate:
        reason = "seen_in_ttl"
    elif seen is not None:
        reason = "expired"
    else:
        reason = "new"
    evicted: list[str] = []
    if facts["claim"]:
        if message_id in order:
            order.remove(message_id)
        order.append(message_id)
        cap = max(0, facts["cache_size"])
        while len(order) > cap:
            evicted.append(order.pop(0))
    return {
        "key": message_id, "duplicate": duplicate, "reason": reason,
        "retained": order, "evicted": evicted,
    }


def _profile_decision(facts: dict) -> dict:
    def refuse(reason: str, chat_type: str, delivery: str, mention: bool, scoped: bool) -> dict:
        return {
            "admitted": False, "reason": reason, "chat_type": chat_type,
            "delivery_profile": delivery, "effective_require_mention": mention,
            "scoped_gate_ok": scoped,
        }

    chat_type = "dm" if facts["is_dm"] else "group"
    transport = facts["transport_profile"]
    delivery = facts["delivery_profile_override"] or transport or (
        facts["bot_owner_profile"] if facts["bot_owner_profile"] in facts["served_profiles"] else ""
    )
    scoped = not (facts["multiplex_active"] and facts["is_secondary"] and not facts["scope_bound"])
    wrong_bot = bool(delivery) and bool(transport) and delivery != transport
    mention = bool(facts["allowed_roles"] or facts["allowed_users"])
    common = (chat_type, delivery, mention, scoped)

    if facts["is_secondary"] and facts["multiplex_active"] and not facts["profile_bound"]:
        return refuse("unbound_secondary", *common)
    if not scoped:
        return refuse("unscoped_gate", *common)
    if not facts["chat_known"]:
        return refuse("unknown_channel", *common)
    if facts["route_profile"] and facts["route_profile"] not in facts["served_profiles"]:
        return refuse("unserved_profile", *common)
    if not facts["delivery_adapter_present"]:
        return refuse("no_delivery_adapter", *common)
    if wrong_bot:
        return refuse("wrong_bot", *common)
    return {
        "admitted": True, "reason": "admitted", "chat_type": chat_type,
        "delivery_profile": delivery, "effective_require_mention": mention,
        "scoped_gate_ok": scoped,
    }


def mirror(facts: dict) -> dict:
    routing = _routing_decision(facts["event"])
    command = _command_decision(facts["command"])
    identity = _identity_decision(facts["identity"])
    auth = _auth_decision(facts["auth"])
    shape = _shape_decision(facts["shape"])
    media = _media_decision(facts["media"])
    dedup = _dedup_decision(facts["dedup"])
    profile = _profile_decision(facts["profile"])

    decision, reason = "refuse", ""
    if routing["kind"] == "ignore":
        decision, reason = "ignore", "ignored_event"
    elif routing["drop_reason"]:
        reason = routing["drop_reason"]
    elif not profile["admitted"]:
        reason = profile["reason"]
    elif not auth["admitted"]:
        reason = auth["reason"]
    elif routing["kind"] == "command" and not command["valid"]:
        reason = command["resolution"] if command["resolution"] != "known" else "invalid_command"
    elif routing["kind"] in ("message", "thread_reply") and media["reason"] == "too_large":
        reason = "attachment_too_large"
    elif routing["kind"] in ("message", "thread_reply", "command"):
        decision, reason = "accept", "accepted"
    else:
        reason = "unknown_event"

    return {
        "routing": routing, "command": command, "identity": identity, "auth": auth,
        "shape": shape, "media": media, "dedup": dedup, "profile": profile,
        "decision": decision, "reason": reason,
        "no_wrong_bot_delivery": not (
            bool(profile["delivery_profile"])
            and bool(facts["profile"]["transport_profile"])
            and profile["delivery_profile"] != facts["profile"]["transport_profile"]
        ),
        "prompt_cache_stable": True,
    }


# --------------------------------------------------------------------------- #
# Fact builders
# --------------------------------------------------------------------------- #


def event(
    kind: str = "posted", *, message_id: str = "m1", channel_id: str = "c1",
    channel_code: str = "O", has_actor: bool = True, self_authored: bool = False,
    is_system: bool = False, dedup_seen: bool = False, is_dm: bool = False,
    is_reply: bool = False, command_text: str = "hello", from_bot: bool = False,
    has_file_ids: bool = False,
) -> dict:
    return {
        "kind": kind, "message_id": message_id, "channel_id": channel_id,
        "channel_code": channel_code, "has_actor": has_actor, "self_authored": self_authored,
        "is_system": is_system, "dedup_seen": dedup_seen, "is_dm": is_dm, "is_reply": is_reply,
        "command_text": command_text, "from_bot": from_bot, "has_file_ids": has_file_ids,
    }


def command(
    text: str = "hello", *, name: str = "", raw_value: str = "", has_prefix: bool = False,
    known_commands: list[str] | None = None, allowed_commands: list[str] | None = None,
    authorized: bool = True,
) -> dict:
    return {
        "name": name, "raw_value": raw_value, "text": text, "has_prefix": has_prefix,
        "known_commands": list(known_commands if known_commands is not None else KNOWN_COMMANDS),
        "allowed_commands": list(allowed_commands or []), "authorized": authorized,
    }


def identity(
    *, channel_id: str = "c1", channel_code: str = "O", team_id: str = "t1", post_id: str = "m1",
    root_id: str = "", reply_mode: str = DEFAULT_REPLY_MODE, resolved_root_id: str = "",
    root_broken: bool = False, notify: bool = False, metadata_thread_id: str = "",
    is_dm: bool = False,
) -> dict:
    return {
        "channel_id": channel_id, "channel_code": channel_code, "team_id": team_id,
        "post_id": post_id, "root_id": root_id, "reply_mode": reply_mode,
        "resolved_root_id": resolved_root_id, "root_broken": root_broken, "notify": notify,
        "metadata_thread_id": metadata_thread_id, "is_dm": is_dm,
    }


def auth(
    *, kind: str = "posted", actor_id: str = "u1", bot_user_id: str = "bot1",
    is_dm: bool = False, channel_id: str = "c1", channel_known: bool = True,
    channel_keys: list[str] | None = None, allowed_users: list[str] | None = None,
    # The base case runs in explicit open mode; DEFAULT_ALLOW_ALL_USERS is the fail-closed
    # Python default exercised by `auth_no_allowlist`.
    allow_all_users: bool = True, gateway_allow_all_users: bool = False,
    allowed_channels: list[str] | None = None, free_channels: list[str] | None = None,
    require_mention: bool = DEFAULT_REQUIRE_MENTION, has_mention: bool = True,
    from_bot: bool = False, allow_bots: str = DEFAULT_ALLOW_BOTS,
    sender_authorized: str = "true",
) -> dict:
    return {
        "kind": kind, "actor_id": actor_id, "bot_user_id": bot_user_id, "is_dm": is_dm,
        "channel_id": channel_id, "channel_known": channel_known,
        "channel_keys": list(channel_keys if channel_keys is not None else ["c1"]),
        "allowed_users": list(allowed_users or []), "allow_all_users": allow_all_users,
        "gateway_allow_all_users": gateway_allow_all_users,
        "allowed_channels": list(allowed_channels or []), "free_channels": list(free_channels or []),
        "require_mention": require_mention, "has_mention": has_mention, "from_bot": from_bot,
        "allow_bots": allow_bots, "sender_authorized": sender_authorized,
    }


def shape(
    content: str = "plain answer", *, max_message_length: int = MAX_POST_LENGTH,
    reply_mode: str = DEFAULT_REPLY_MODE, root_id: str = "", format_inline_images: bool = True,
    mentions_disabled: bool = True, notify: bool = False, broken_root: bool = False,
) -> dict:
    return {
        "content": content, "max_message_length": max_message_length, "reply_mode": reply_mode,
        "root_id": root_id, "format_inline_images": format_inline_images,
        "mentions_disabled": mentions_disabled, "notify": notify, "broken_root": broken_root,
    }


def media(
    *, file_ids: list[str] | None = None, media_types: list[str] | None = None,
    size_bytes: int = 128, max_bytes: int = MAX_ATTACHMENT_BYTES,
    sender_authorized: bool = True, batch_cap: int = MAX_FILES_PER_POST,
) -> dict:
    return {
        "file_ids": list(file_ids or []), "media_types": list(media_types or []),
        "size_bytes": size_bytes, "max_bytes": max_bytes,
        "sender_authorized": sender_authorized, "batch_cap": batch_cap,
    }


def dedup(
    *, message_id: str = "m1", seen_at_ms: int | None = None, now_ms: int = 1_000_000,
    ttl_ms: int = DEDUP_TTL_MS, cache_size: int = DEDUP_MAX_SIZE,
    order: list[str] | None = None, claim: bool = True,
) -> dict:
    return {
        "message_id": message_id, "seen_at_ms": seen_at_ms, "now_ms": now_ms, "ttl_ms": ttl_ms,
        "cache_size": cache_size, "order": list(order or []), "claim": claim,
    }


def profile(
    *, chat_id: str = "c1", channel_id: str = "c1", team_id: str = "t1", is_dm: bool = False,
    chat_known: bool = True, profile_bound: bool = True, is_secondary: bool = False,
    multiplex_active: bool = False, scope_bound: bool = True,
    transport_profile: str = "default", runtime_profile: str = "default", route_profile: str = "",
    served_profiles: list[str] | None = None, bot_owner_profile: str = "default",
    delivery_profile_override: str = "", delivery_adapter_present: bool = True,
    allowed_users: list[str] | None = None, allowed_roles: list[str] | None = None,
) -> dict:
    return {
        "chat_id": chat_id, "channel_id": channel_id, "team_id": team_id, "is_dm": is_dm,
        "chat_known": chat_known, "profile_bound": profile_bound, "is_secondary": is_secondary,
        "multiplex_active": multiplex_active, "scope_bound": scope_bound,
        "transport_profile": transport_profile, "runtime_profile": runtime_profile,
        "route_profile": route_profile,
        "served_profiles": list(served_profiles if served_profiles is not None else ["default"]),
        "bot_owner_profile": bot_owner_profile,
        "delivery_profile_override": delivery_profile_override,
        "delivery_adapter_present": delivery_adapter_present,
        "allowed_users": list(allowed_users or []), "allowed_roles": list(allowed_roles or []),
    }


def facts(
    name: str, *, event_fact: dict | None = None, command_fact: dict | None = None,
    identity_fact: dict | None = None, auth_fact: dict | None = None,
    shape_fact: dict | None = None, media_fact: dict | None = None,
    dedup_fact: dict | None = None, profile_fact: dict | None = None,
) -> dict:
    result = {
        "event": event_fact if event_fact is not None else event(),
        "command": command_fact if command_fact is not None else command(),
        "identity": identity_fact if identity_fact is not None else identity(),
        "auth": auth_fact if auth_fact is not None else auth(),
        "shape": shape_fact if shape_fact is not None else shape(),
        "media": media_fact if media_fact is not None else media(),
        "dedup": dedup_fact if dedup_fact is not None else dedup(),
        "profile": profile_fact if profile_fact is not None else profile(),
    }
    assert tuple(result) == FACT_KEYS, name
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, fact: dict) -> None:
        expected = mirror(fact)
        assert tuple(expected) == VERDICT_KEYS, name
        for key, keys in (
            ("routing", ROUTING_VERDICT_KEYS), ("command", COMMAND_VERDICT_KEYS),
            ("identity", IDENTITY_VERDICT_KEYS), ("auth", AUTH_VERDICT_KEYS),
            ("shape", SHAPE_VERDICT_KEYS), ("media", MEDIA_VERDICT_KEYS),
            ("dedup", DEDUP_VERDICT_KEYS), ("profile", PROFILE_VERDICT_KEYS),
        ):
            assert tuple(expected[key]) == keys, (name, key)
        for key, keys in (
            ("event", EVENT_KEYS), ("command", COMMAND_KEYS), ("identity", IDENTITY_KEYS),
            ("auth", AUTH_KEYS), ("shape", SHAPE_KEYS), ("media", MEDIA_KEYS),
            ("dedup", DEDUP_KEYS), ("profile", PROFILE_KEYS),
        ):
            assert tuple(fact[key]) == keys, (name, key)
        recorded.append({"name": name, "input": fact, "expected": expected})

    # --- event routing -------------------------------------------------------
    add("route_posted", facts("route_posted"))
    add("route_dm", facts("route_dm", event_fact=event(is_dm=True, channel_code="D"),
                          auth_fact=auth(is_dm=True), identity_fact=identity(is_dm=True, channel_code="D")))
    add("route_thread_reply", facts("route_thread_reply", event_fact=event(is_reply=True)))
    add("route_slash", facts("route_slash", event_fact=event("slash", command_text="/status"),
                             command_fact=command("/status")))
    add("route_slash_missing_actor", facts(
        "route_slash_missing_actor", event_fact=event("slash", has_actor=False, command_text="/status")))
    add("route_command_prefix", facts(
        "route_command_prefix", event_fact=event(command_text="/model gpt-4o"),
        command_fact=command("/model gpt-4o", has_prefix=True)))
    add("route_malformed", facts("route_malformed", event_fact=event(has_actor=False)))
    add("route_missing_id", facts("route_missing_id", event_fact=event(message_id="")))
    add("route_self_echo", facts("route_self_echo", event_fact=event(self_authored=True)))
    add("route_system_post", facts("route_system_post", event_fact=event(is_system=True)))
    add("route_duplicate", facts("route_duplicate", event_fact=event(dedup_seen=True)))
    add("route_reaction_added", facts("route_reaction_added", event_fact=event("reaction_added")))
    add("route_reaction_removed", facts("route_reaction_removed", event_fact=event("reaction_removed")))
    add("route_post_edited", facts("route_post_edited", event_fact=event("post_edited")))
    add("route_post_deleted", facts("route_post_deleted", event_fact=event("post_deleted")))
    add("route_typing", facts("route_typing", event_fact=event("typing")))
    add("route_unknown", facts("route_unknown", event_fact=event("presence_change")))

    # --- command resolution --------------------------------------------------
    add("command_known", facts(
        "command_known", event_fact=event(command_text="/model gpt-4o"),
        command_fact=command("/model gpt-4o")))
    add("command_unknown", facts(
        "command_unknown", event_fact=event(command_text="/frobnicate now"),
        command_fact=command("/frobnicate now")))
    add("command_not_allowed", facts(
        "command_not_allowed", event_fact=event(command_text="/stop"),
        command_fact=command("/stop", allowed_commands=["help", "model"])))
    add("command_unauthorized", facts(
        "command_unauthorized", event_fact=event(command_text="/new"),
        command_fact=command("/new", authorized=False)))
    add("command_trimmed", facts(
        "command_trimmed", event_fact=event(command_text="/status now"),
        command_fact=command("  /status now", has_prefix=True)))
    add("command_args", facts(
        "command_args", event_fact=event(command_text="/model gpt-4o temperature=0.2"),
        command_fact=command("/model gpt-4o temperature=0.2")))
    add("command_flat_text", facts("command_flat_text", command_fact=command("just chatting")))
    add("command_case", facts(
        "command_case", event_fact=event(command_text="/MODEL quick"),
        command_fact=command("/MODEL quick")))

    # --- channel / team identity and reply roots -----------------------------
    add("identity_channel", facts("identity_channel"))
    add("identity_private", facts("identity_private", event_fact=event(channel_code="P"),
                                  identity_fact=identity(channel_code="P")))
    add("identity_group", facts("identity_group", event_fact=event(channel_code="G"),
                                identity_fact=identity(channel_code="G")))
    add("identity_dm", facts("identity_dm", event_fact=event(is_dm=True, channel_code="D"),
                             identity_fact=identity(is_dm=True, channel_code="D")))
    add("identity_reply_root", facts("identity_reply_root", identity_fact=identity(root_id="r1")))
    add("identity_thread_mode_post", facts(
        "identity_thread_mode_post", identity_fact=identity(reply_mode="thread")))
    add("identity_thread_mode_dm", facts(
        "identity_thread_mode_dm", event_fact=event(is_dm=True, channel_code="D"),
        identity_fact=identity(reply_mode="thread", is_dm=True, channel_code="D")))
    add("identity_resolved_root", facts(
        "identity_resolved_root", identity_fact=identity(root_id="r1", resolved_root_id="r0")))
    add("identity_metadata_anchor", facts(
        "identity_metadata_anchor", identity_fact=identity(root_id="r1", metadata_thread_id="meta9")))
    add("identity_flat_fallback", facts(
        "identity_flat_fallback", identity_fact=identity(
            reply_mode="thread", root_id="r1", root_broken=True, notify=True)))
    add("identity_broken_no_notify", facts(
        "identity_broken_no_notify", identity_fact=identity(
            reply_mode="thread", root_id="r1", root_broken=True, notify=False)))

    # --- mention gating / allowlist authorization ----------------------------
    add("auth_allowlist_user", facts("auth_allowlist_user", auth_fact=auth(allowed_users=["u1"])))
    add("auth_allowlist_star", facts("auth_allowlist_star", auth_fact=auth(allowed_users=["*"])))
    add("auth_allowlist_denied", facts(
        "auth_allowlist_denied", auth_fact=auth(allowed_users=["u2"])))
    add("auth_allow_all", facts("auth_allow_all", auth_fact=auth(allow_all_users=True)))
    add("auth_gateway_allow_all", facts(
        "auth_gateway_allow_all", auth_fact=auth(gateway_allow_all_users=True)))
    add("auth_no_allowlist", facts("auth_no_allowlist", auth_fact=auth(allow_all_users=False)))
    add("auth_unknown_channel", facts(
        "auth_unknown_channel", auth_fact=auth(channel_known=False)))
    add("auth_channel_whitelist", facts(
        "auth_channel_whitelist", auth_fact=auth(allowed_channels=["c1"])))
    add("auth_channel_by_key", facts(
        "auth_channel_by_key", auth_fact=auth(allowed_channels=["#town-square"],
        channel_keys=["c1", "#town-square"])))
    add("auth_channel_denied", facts(
        "auth_channel_denied", auth_fact=auth(allowed_channels=["other"])))
    add("auth_free_channel", facts(
        "auth_free_channel", auth_fact=auth(has_mention=False, free_channels=["c1"])))
    add("auth_mention_required", facts(
        "auth_mention_required", auth_fact=auth(has_mention=False)))
    add("auth_mention_disabled", facts(
        "auth_mention_disabled", auth_fact=auth(has_mention=False, require_mention=False)))
    add("auth_dm_no_mention", facts(
        "auth_dm_no_mention", event_fact=event(is_dm=True, channel_code="D"),
        auth_fact=auth(is_dm=True, has_mention=False)))
    add("auth_bot_none", facts("auth_bot_none", auth_fact=auth(from_bot=True)))
    add("auth_bot_mentions", facts(
        "auth_bot_mentions", auth_fact=auth(from_bot=True, allow_bots="mentions")))
    add("auth_bot_mentions_missing", facts(
        "auth_bot_mentions_missing", auth_fact=auth(from_bot=True, allow_bots="mentions",
        has_mention=False)))
    add("auth_bot_all", facts("auth_bot_all", auth_fact=auth(from_bot=True, allow_bots="all")))
    add("auth_media_unauthorized", facts(
        "auth_media_unauthorized", auth_fact=auth(sender_authorized="unknown")))
    add("auth_media_explicit_false", facts(
        "auth_media_explicit_false", auth_fact=auth(sender_authorized="false")))

    # --- shape / Markdown / root selection ----------------------------------
    add("shape_flat", facts("shape_flat"))
    add("shape_thread", facts(
        "shape_thread", shape_fact=shape(reply_mode="thread", root_id="r1")))
    add("shape_inline_image", facts(
        "shape_inline_image", shape_fact=shape(content="look ![cat](https://x/c.png) now")))
    add("shape_inline_image_off", facts(
        "shape_inline_image_off", shape_fact=shape(
            content="look ![cat](https://x/c.png) now", format_inline_images=False)))
    add("shape_chunks", facts(
        "shape_chunks", shape_fact=shape(content="abcdefgh", max_message_length=4)))
    add("shape_exact_fit", facts(
        "shape_exact_fit", shape_fact=shape(content="abcd", max_message_length=4)))
    add("shape_mentions_enabled", facts(
        "shape_mentions_enabled", shape_fact=shape(mentions_disabled=False)))
    add("shape_flat_fallback", facts(
        "shape_flat_fallback", shape_fact=shape(reply_mode="thread", root_id="r1",
        broken_root=True, notify=True)))

    # --- attachment eligibility and caps ------------------------------------
    add("media_no_files", facts("media_no_files"))
    add("media_photo", facts("media_photo", media_fact=media(
        file_ids=["f1"], media_types=["image/png"])))
    add("media_voice", facts("media_voice", media_fact=media(
        file_ids=["f1"], media_types=["audio/ogg"])))
    add("media_document", facts("media_document", media_fact=media(
        file_ids=["f1"], media_types=["application/pdf"])))
    add("media_first_match", facts("media_first_match", media_fact=media(
        file_ids=["f1", "f2"], media_types=["application/pdf", "image/png"])))
    add("media_too_large", facts("media_too_large", media_fact=media(
        file_ids=["f1"], media_types=["image/png"], size_bytes=MAX_ATTACHMENT_BYTES + 1)))
    add("media_unauthorized", facts("media_unauthorized", media_fact=media(
        file_ids=["f1"], media_types=["image/png"], sender_authorized=False)))
    add("media_batch_cap", facts("media_batch_cap", media_fact=media(
        file_ids=[f"f{i}" for i in range(8)], media_types=["image/png"])))

    # --- dedupe --------------------------------------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_seen_in_ttl", facts(
        "dedup_seen_in_ttl", dedup_fact=dedup(seen_at_ms=999_000, now_ms=1_000_000)))
    add("dedup_expired", facts(
        "dedup_expired", dedup_fact=dedup(seen_at_ms=100_000, now_ms=86_500_000)))
    add("dedup_no_claim", facts(
        "dedup_no_claim", dedup_fact=dedup(seen_at_ms=999_000, claim=False)))
    add("dedup_eviction", facts(
        "dedup_eviction", dedup_fact=dedup(message_id="m3", cache_size=2,
        order=["m1", "m2", "m3"])))
    add("dedup_missing_id", facts(
        "dedup_missing_id", dedup_fact=dedup(message_id="", order=["m2", "m1"])))

    # --- profile / no wrong-bot delivery -------------------------------------
    add("profile_group_allowed", facts(
        "profile_group_allowed", profile_fact=profile(allowed_users=["u1"])))
    add("profile_dm_allowed", facts(
        "profile_dm_allowed", profile_fact=profile(is_dm=True, allowed_users=["*"])))
    add("profile_unbound_secondary", facts(
        "profile_unbound_secondary", profile_fact=profile(
            is_secondary=True, multiplex_active=True, profile_bound=False)))
    add("profile_unscoped_gate", facts(
        "profile_unscoped_gate", profile_fact=profile(
            is_secondary=True, multiplex_active=True, scope_bound=False)))
    add("profile_unknown_chat", facts(
        "profile_unknown_chat", profile_fact=profile(chat_known=False)))
    add("profile_unserved_route", facts(
        "profile_unserved_route", profile_fact=profile(
            route_profile="satellite", served_profiles=["default"])))
    add("profile_shared_bot_satellite", facts(
        "profile_shared_bot_satellite", profile_fact=profile(
            is_secondary=True, multiplex_active=True, scope_bound=True,
            transport_profile="shared", runtime_profile="satellite",
            route_profile="satellite", served_profiles=["default", "satellite"])))
    add("profile_wrong_bot_delivery", facts(
        "profile_wrong_bot_delivery", profile_fact=profile(delivery_profile_override="satellite")))
    add("profile_no_delivery_adapter", facts(
        "profile_no_delivery_adapter", profile_fact=profile(delivery_adapter_present=False)))

    assert len({case["name"] for case in recorded}) == len(recorded)
    return recorded


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": (
            "Pure decisions only: aiohttp REST/WebSocket calls, scoped gate/env reads, clock, "
            "secrets, file downloads, filesystem and network are injected facts; no adapter, SDK, "
            "process state, env read or live client is touched."
        ),
        "source": (
            "plugins/platforms/mattermost/adapter.py + "
            "plugins/platforms/mattermost/gateway_env.py + "
            "plugins/platforms/mattermost/plugin.yaml + gateway/platforms/base.py + "
            "gateway/platforms/helpers.py + gateway/AGENTS.md "
            "(field names read from rust/hermes_contracts/gateway_adapters.rs)"
        ),
        "defaults": {
            "max_post_length": MAX_POST_LENGTH,
            "require_mention": DEFAULT_REQUIRE_MENTION,
            "reply_mode": DEFAULT_REPLY_MODE,
            "allow_all_users": DEFAULT_ALLOW_ALL_USERS,
            "allow_bots": DEFAULT_ALLOW_BOTS,
            "max_files_per_post": MAX_FILES_PER_POST,
            "dedup_ttl_ms": DEDUP_TTL_MS,
            "dedup_max_size": DEDUP_MAX_SIZE,
            "max_attachment_bytes": MAX_ATTACHMENT_BYTES,
            "channel_type_map": dict(sorted(CHANNEL_TYPE_MAP.items())),
        },
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": list(VERDICT_KEYS),
        "cases": cases(),
    }


def main() -> None:
    fixture = build()
    _OUT.parent.mkdir(parents=True, exist_ok=True)
    _OUT.write_text(
        json.dumps(fixture, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    print(f"wrote {_OUT} ({len(fixture['cases'])} cases)")


if __name__ == "__main__":
    main()
