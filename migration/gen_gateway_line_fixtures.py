"""Record the LINE adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull config, aiohttp, filesystem and
network dependencies at import time):

  * ``plugins/platforms/line/adapter.py`` — webhook body cap + HMAC signature gate, event
    dispatch (message / postback / follow / unfollow / join / leave; beacon and memberJoined /
    memberLeft are ignored), three-list user/group/room allowlist, source identity, synthetic
    text for sticker / location / media / unsupported messages, ``webhookEventId`` dedupe, reply
    token stash, postback cache, outbound reply-then-push and media caps.
  * ``plugins/platforms/line/plugin.yaml`` — credential and allowlist env keys.
  * ``gateway/platforms/webhook.py`` — shared webhook helpers; LINE intentionally does NOT use
    its signature families (it owns ``verify_line_signature`` with base64 HMAC-SHA256).
  * ``gateway/platforms/shared_ingress.py`` / ``base.py`` / ``helpers.py`` / ``_shared.py`` —
    shared listener (`serves_profile_prefix`), the reply-anchor rule (no LINE branch), the
    bounded deduper and the one scoped secret / constant-time compare implementation.
  * ``gateway/AGENTS.md`` + ``plugins/AGENTS.md`` — one identity per event, token locks,
    multiplex fail-closed scoped reads, intake-vs-delivery bot and no-wrong-bot delivery.
  * ``rust/hermes_contracts/src/gateway_adapters.rs`` — field-name mirror, read for alignment
    and never duplicated (LINE is a plugin adapter and has no entry in that mirror yet).

The native decision core is ``rust/hermes_backend/src/gateway_line.rs``; its byte replay is
``rust/hermes_backend/tests/gateway_line_parity.rs``; the freshness guard is
``migration/test_gateway_line_parity.py``.

Everything in the fixture is an injected fact; the Python mirror below is the *same* pure
algorithm as the Rust core. No filesystem write except the fixture, no env, no clock, no
network, no aiohttp, no secrets, no token is ever emitted. The HMAC itself is never computed
here: ``signature_valid`` is an injected boolean fact, and only booleans/statuses/reasons are
recorded — never a channel secret or access token.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_line_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "line" / "adapter.py"
_PLUGIN_YAML = _REPO / "plugins" / "platforms" / "line" / "plugin.yaml"
_WEBHOOK = _REPO / "gateway" / "platforms" / "webhook.py"
_SHARED_INGRESS = _REPO / "gateway" / "platforms" / "shared_ingress.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_HELPERS = _REPO / "gateway" / "platforms" / "helpers.py"
_PLATFORM_SHARED = _REPO / "gateway" / "platforms" / "_shared.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_PLUGINS_DOC = _REPO / "plugins" / "AGENTS.md"
_MIRROR = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_line.json"

SCHEMA = "hermes-gateway-line-v1"
_LIFECYCLE = ("follow", "unfollow", "join", "leave")
_IGNORED = ("beacon", "memberJoined", "memberLeft")
_MESSAGE_TYPES = {
    "text": "TEXT", "image": "PHOTO", "video": "VIDEO", "audio": "VOICE",
    "file": "DOCUMENT", "location": "LOCATION", "sticker": "STICKER",
}
_INBOUND_MEDIA_EXT = {"image": ".jpg", "audio": ".m4a", "video": ".mp4", "file": ".bin"}
_PREFIX_KIND = {"U": "dm", "C": "group", "R": "channel"}
_TARGET_KIND = {"U": "dm", "C": "group", "R": "room"}


# --------------------------------------------------------------------------- #
# ast helpers — read the real Python, assert every pinned marker
# --------------------------------------------------------------------------- #


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus the small arithmetic wrappers the adapter uses."""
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
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _const(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _dict_keys(tree: ast.Module, name: str) -> tuple[str, ...]:
    """Literal keys of a module-level dict assignment, in source order."""
    for node in ast.walk(tree):
        value = None
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ):
            value = node.value
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.target.id == name:
            value = node.value
        if isinstance(value, ast.Dict):
            keys = []
            for key in value.keys:
                if not isinstance(key, ast.Constant) or not isinstance(key.value, str):
                    raise AssertionError(f"non-literal key in {name}")
                keys.append(key.value)
            return tuple(keys)
    raise AssertionError(f"missing dict assignment {name}")


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _verify_python_contract() -> dict[str, Any]:
    adapter = _module(_ADAPTER)
    functions = _all_functions(adapter)
    src = _source(_ADAPTER)
    yaml_src = _source(_PLUGIN_YAML)
    webhook_src = _source(_WEBHOOK)
    ingress_src = _source(_SHARED_INGRESS)
    base_src = _source(_BASE)
    helpers_src = _source(_HELPERS)
    shared_src = _source(_PLATFORM_SHARED)
    gateway_doc = _source(_GATEWAY_DOC)
    plugins_doc = _source(_PLUGINS_DOC)
    mirror_src = _source(_MIRROR)

    # --- adapter: pure helpers + every live handler we model ------------------
    for name in (
        "strip_markdown_preserving_urls", "split_for_line", "verify_line_signature",
        "_resolve_chat", "_allowed_for_source", "_text_message", "_text_messages",
        "build_postback_button_message", "_is_system_bypass", "_is_interim_send",
        "_csv_set", "_truthy_env", "_credentials", "_coerce", "_unlink_quietly",
        "_env_credentials_present", "check_requirements", "validate_config",
        "is_connected", "_env_enablement", "_standalone_send", "interactive_setup", "register",
        "connect", "disconnect", "_handle_health", "_handle_webhook", "_dispatch_event",
        "_handle_message_event", "_handle_postback_event", "_download_media", "send",
        "_send_text_chunks", "_consume_reply_token", "send_typing", "get_chat_info",
        "format_message", "_keep_typing", "interrupt_session_activity", "_register_media",
        "_media_url", "_serve_file", "_missing_public_url", "_check_media_file",
        "_handle_media", "send_image_file", "send_voice", "send_video", "_send_messages",
    ):
        assert name in functions, f"missing adapter function {name}"

    # --- pinned constants ------------------------------------------------------
    assert _assign_literal(adapter, "WEBHOOK_BODY_MAX_BYTES") == 1_048_576
    assert _assign_literal(adapter, "LINE_PER_BUBBLE_CHARS") == 5000
    assert _assign_literal(adapter, "LINE_SAFE_BUBBLE_CHARS") == 4500
    assert _assign_literal(adapter, "LINE_MAX_MESSAGES_PER_CALL") == 5
    assert _assign_literal(adapter, "LINE_REPLY_TOKEN_TTL_SECONDS") == 50
    assert _assign_literal(adapter, "LINE_IMAGE_MAX_BYTES") == 10 * 1024 * 1024
    assert _assign_literal(adapter, "LINE_AV_MAX_BYTES") == 200 * 1024 * 1024
    assert _assign_literal(adapter, "MEDIA_TOKEN_TTL_SECONDS") == 1800
    assert _assign_literal(adapter, "DEFAULT_WEBHOOK_PORT") == 8646
    assert _assign_literal(adapter, "DEFAULT_WEBHOOK_PATH") == "/line/webhook"
    assert _assign_literal(adapter, "DEFAULT_MEDIA_PATH_PREFIX") == "/line/media"
    assert _assign_literal(adapter, "DEFAULT_HOST") is None
    assert _assign_literal(adapter, "DEFAULT_SLOW_RESPONSE_THRESHOLD") == 45.0
    assert _dict_keys(adapter, "_SOURCE_KINDS") == ("group", "room", "user")
    assert _dict_keys(adapter, "_LINE_MESSAGE_TYPES") == (
        "text", "image", "video", "audio", "file", "location", "sticker",
    )
    assert _dict_keys(adapter, "_INBOUND_MEDIA_EXT") == ("image", "audio", "video", "file")
    assert _dict_keys(adapter, "_OUTBOUND_MEDIA") == ("image", "audio", "video")

    # --- signature / webhook gate ---------------------------------------------
    assert 'hmac.new(channel_secret.encode("utf-8"), body, hashlib.sha256).digest()' in src
    assert 'base64.b64encode(digest).decode("utf-8")' in src
    assert "return secrets_match(signature, expected)" in src
    assert "if not signature or not channel_secret or body is None:" in src
    assert "if len(body) > WEBHOOK_BODY_MAX_BYTES:" in src
    assert 'web.Response(status=413, text="payload too large")' in src
    assert 'web.Response(status=401, text="invalid signature")' in src
    assert 'web.Response(status=400, text="bad json")' in src
    assert 'web.Response(status=200, text="ok")' in src

    # --- dispatch / identity / allowlist / dedupe ------------------------------
    assert "if webhook_event_id and self._dedup.is_duplicate(webhook_event_id):" in src
    assert 'if self._bot_user_id and source.get("userId", "") == self._bot_user_id:' in src
    assert "if not _allowed_for_source(source, allow_all=self.allow_all," in src
    assert 'elif event_type == "postback":' in src
    assert "elif event_type in _LIFECYCLE_EVENTS:" in src
    assert '_LIFECYCLE_EVENTS = frozenset({"follow", "unfollow", "join", "leave"})' in src
    assert 'return ("", "dm") if kind is None else (source.get(kind[0], ""), kind[1])' in src
    assert 'return bool(sid) and sid in {"dm": user_ids, "group": group_ids, "room": room_ids}[chat_type]' in src
    assert 'self._dedup = MessageDeduplicator(max_size=1000, ttl_seconds=float("inf"))' in src
    assert 'self._reply_tokens[chat_id] = (reply_token, time.time() + LINE_REPLY_TOKEN_TTL_SECONDS)' in src
    assert 'user_id = source.get("userId", "") or chat_id' in src
    assert 'chat_type = {"U": "dm", "C": "group", "R": "channel"}.get((chat_id or "")[:1], "dm")' in src
    assert "serves_profile_prefix: bool = True" in src

    # --- synthetic text / message normalization / postback cache --------------
    assert 'text = f"[sticker: {\', \'.join(msg[\'keywords\'])}]" if msg.get("keywords") else "[sticker]"' in src
    assert 'text = f"[location: {msg.get(\'title\', \'\')} {msg.get(\'address\', \'\')}]".strip()' in src
    assert 'text = f"[unsupported message type: {msg_type}]"' in src
    assert "if chat_type == \"dm\" and self._client:  # best-effort typing indicator (DM only)" in src
    assert "if not chat_id or not chat_id.startswith(\"U\"):" in src
    assert "if entry is not None and entry.chat_id != chat_id:" in src
    assert '(metadata or {}).get("_interim_send")' in src
    assert 'chunks[-1] = chunks[-1][: max_chars - 1].rstrip() + "…"' in src
    assert "return (token, True) if token and time.time() < expires_at else (\"\", False)" in src

    # --- token lock / scoped reads (never emitted) ----------------------------
    assert 'tok_hash = hashlib.sha256(self.channel_access_token.encode()).hexdigest()[:16]' in src
    assert 'self._acquire_platform_lock("line", tok_hash, "LINE channel")' in src
    assert "_get_scoped_secret(env)" in src

    # --- plugin manifest keys --------------------------------------------------
    assert "name: line-platform" in yaml_src
    assert "kind: platform" in yaml_src
    for key in (
        "LINE_CHANNEL_ACCESS_TOKEN", "LINE_CHANNEL_SECRET", "LINE_ALLOWED_USERS",
        "LINE_ALLOWED_GROUPS", "LINE_ALLOWED_ROOMS", "LINE_ALLOW_ALL_USERS",
        "LINE_PUBLIC_URL", "LINE_SLOW_RESPONSE_THRESHOLD",
    ):
        assert key in yaml_src, key

    # --- shared gateway seams (read, not reimplemented) ------------------------
    assert "inbound-port platforms (Twilio, LINE, Teams, ...)" in webhook_src
    assert "X-Line-Signature" not in webhook_src  # LINE owns its verify_line_signature
    assert "async def bind_listener(" in ingress_src
    assert "def _reply_anchor_for_event(event)" in base_src
    assert 'platform == "line"' not in base_src  # LINE has no reply-anchor branch
    assert "class MessageDeduplicator:" in helpers_src
    assert "ttl_seconds: float = 300" in helpers_src
    assert "def secrets_match(" in shared_src
    assert "def get_scoped_secret(" in shared_src

    # --- gateway invariants and field-name mirror (read, not duplicated) -------
    assert "One identity per inbound event, canonicalized FIRST" in gateway_doc
    assert "Token locks." in gateway_doc
    assert "Multiplex profile-scoped env reads MUST fail closed" in gateway_doc
    assert "Never re-implement the reader in an" in gateway_doc
    assert "Intake vs delivery adapter." in gateway_doc
    assert "Platform adapters" in plugins_doc
    assert mirror_src.startswith("//! Generated by")
    assert "A contract MIRROR" in mirror_src
    assert "pub static ADAPTERS" in mirror_src
    assert "plugins.platforms.line" not in mirror_src  # LINE is not duplicated in the mirror

    return {
        "body_cap": 1_048_576,
        "bubble_chars": 5000,
        "safe_chars": 4500,
        "max_messages": 5,
        "reply_token_ttl_s": 50,
        "image_cap": 10 * 1024 * 1024,
        "av_cap": 200 * 1024 * 1024,
        "media_token_ttl_s": 1800,
        "dedup_cap": 1000,
        "slow_threshold": 45.0,
        "webhook_port": 8646,
    }


CONTRACT = _verify_python_contract()

BODY_CAP = CONTRACT["body_cap"]
BUBBLE_CHARS = CONTRACT["bubble_chars"]
SAFE_CHARS = CONTRACT["safe_chars"]
MAX_MESSAGES = CONTRACT["max_messages"]
REPLY_TOKEN_TTL_S = CONTRACT["reply_token_ttl_s"]
IMAGE_CAP = CONTRACT["image_cap"]
AV_CAP = CONTRACT["av_cap"]
MEDIA_TOKEN_TTL_S = CONTRACT["media_token_ttl_s"]
DEDUP_CAP = CONTRACT["dedup_cap"]
SLOW_THRESHOLD = CONTRACT["slow_threshold"]
WEBHOOK_PORT = CONTRACT["webhook_port"]

REFUSAL_REASONS = frozenset({
    "payload_too_large", "invalid_signature", "bad_json", "duplicate", "self_echo",
    "missing_source", "unknown_chat", "missing_credentials", "unbound_secondary",
    "unscoped_profile", "unserved_profile", "missing_sender", "authz_denied",
    "no_delivery_adapter", "wrong_bot", "media_ineligible", "unknown_event",
})

# --- fact / verdict field order (mirrored by the Rust structs) -----------------
FACT_KEYS = ("signature", "event", "identity", "auth", "message", "dedup", "outbound", "postback")
SIGNATURE_KEYS = (
    "body_bytes", "body_cap", "signature_present", "secret_present", "signature_valid", "json_valid",
)
EVENT_KEYS = (
    "kind", "dedup_seen", "self_message", "bot_user_id_present", "source_type",
    "source_id_present", "reply_token_present", "message_type", "message_id_present",
)
IDENTITY_KEYS = ("source_type", "source_user_id", "group_id", "room_id", "reply_token_present")
AUTH_KEYS = (
    "credentials_present", "allow_all", "allowed_users", "allowed_groups", "allowed_rooms",
    "source_type", "resolved_chat_id", "chat_type", "source_id_present", "multiplex_active",
    "scope_bound", "profile_bound", "is_secondary", "transport_profile", "route_profile",
    "served_profiles", "delivery_profile", "delivery_adapter_present", "chat_known",
)
MESSAGE_KEYS = (
    "msg_type", "raw_text", "sticker_keywords", "location_title", "location_address",
    "message_id_present", "client_present",
)
DEDUP_KEYS = ("key", "seen", "order", "cap", "accepted")
OUTBOUND_KEYS = (
    "target_ref", "reply_token_present", "reply_token_unexpired", "force_push", "content",
    "pending_state", "is_interim", "media_kind", "media_bytes", "media_file_exists", "image_cap",
    "av_cap", "public_url_present", "public_url_https", "wildcard_bind", "safe_chars",
    "max_messages",
)
POSTBACK_KEYS = (
    "action", "request_id", "entry_present", "entry_chat_id", "entry_state",
    "reply_token_present", "target_chat_id", "pending_button_matches", "client_present",
    "reply_send_ok",
)

VERDICT_KEYS = (
    "signature", "routing", "identity", "auth", "message", "dedup", "outbound", "postback",
    "decision", "reason", "no_wrong_bot_delivery", "prompt_cache_stable",
)
SIGNATURE_VERDICT_KEYS = ("verified", "status", "reason")
ROUTING_KEYS = ("kind", "action", "drop_reason", "event_class", "message_type")
IDENTITY_VERDICT_KEYS = (
    "chat_id", "chat_type", "user_id", "identity_kind", "chat_type_from_prefix",
    "reply_token_stashable", "loading_eligible", "thread_id",
)
AUTH_VERDICT_KEYS = ("admitted", "reason", "grant", "chat_type", "delivery_profile")
MESSAGE_VERDICT_KEYS = (
    "text", "message_type", "media_kind", "media_reason", "media_eligible", "synthetic",
    "is_command", "command_name", "mentions_stripped",
)
DEDUP_VERDICT_KEYS = ("key", "duplicate", "reason", "receipt", "retained", "evicted")
OUTBOUND_VERDICT_KEYS = (
    "target", "target_kind", "route", "reply_token_used", "chunk_count", "media_eligible",
    "media_reason", "send_kind",
)
POSTBACK_VERDICT_KEYS = (
    "action_kind", "request_id", "delivery", "notice", "entry_settled", "pending_mapping_cleared",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_line.rs
# --------------------------------------------------------------------------- #


def _signature_decision(facts: dict) -> dict:
    if facts["body_bytes"] > facts["body_cap"]:
        status, reason = 413, "payload_too_large"
    elif not (facts["signature_present"] and facts["secret_present"] and facts["signature_valid"]):
        status, reason = 401, "invalid_signature"
    elif not facts["json_valid"]:
        status, reason = 400, "bad_json"
    else:
        status, reason = 200, "ok"
    return {"verified": status == 200, "status": status, "reason": reason}


def _routing_decision(facts: dict) -> dict:
    result = {"kind": "refuse", "action": "", "drop_reason": "", "event_class": "", "message_type": ""}
    if facts["dedup_seen"]:
        result["drop_reason"] = "duplicate"
    elif facts["self_message"] and facts["bot_user_id_present"]:
        result["drop_reason"] = "self_echo"
        return result
    kind = facts["kind"]
    if kind == "message":
        result["kind"] = "message"
        result["action"] = "message"
        result["event_class"] = "message"
        result["message_type"] = _MESSAGE_TYPES.get(facts["message_type"], "TEXT")
        if not facts["source_id_present"]:
            result["drop_reason"] = "missing_source"
    elif kind == "postback":
        result["kind"] = "postback"
        result["action"] = "postback"
        result["event_class"] = "postback"
        result["message_type"] = "command"
    elif kind in _LIFECYCLE:
        result["kind"] = "lifecycle"
        result["action"] = kind
        result["event_class"] = "lifecycle"
    elif kind in _IGNORED:
        result["kind"] = "ignore"
        result["action"] = kind
        result["event_class"] = "ignored"
        result["drop_reason"] = "ignored_event"
    else:
        result["kind"] = "ignore"
        result["action"] = kind
        result["event_class"] = "ignored"
        result["drop_reason"] = "unknown_event"
    return result


def _identity_decision(facts: dict) -> dict:
    source_type = facts["source_type"]
    if source_type == "group":
        chat_id, chat_type, kind = facts["group_id"], "group", "group"
    elif source_type == "room":
        chat_id, chat_type, kind = facts["room_id"], "room", "room"
    elif source_type == "user":
        chat_id, chat_type, kind = facts["source_user_id"], "dm", "user"
    else:
        chat_id, chat_type, kind = "", "dm", "fallback"
    user_id = facts["source_user_id"] or chat_id
    prefix = chat_id[:1]
    return {
        "chat_id": chat_id,
        "chat_type": chat_type,
        "user_id": user_id,
        "identity_kind": kind,
        "chat_type_from_prefix": _PREFIX_KIND.get(prefix, "dm"),
        "reply_token_stashable": bool(chat_id) and facts["reply_token_present"],
        "loading_eligible": chat_type == "dm" and chat_id.startswith("U"),
        "thread_id": "",  # LINE has no threads; reply tokens carry reply identity
    }


def _auth_decision(facts: dict) -> dict:
    def refuse(reason: str) -> dict:
        return {
            "admitted": False, "reason": reason, "grant": "", "chat_type": facts["chat_type"],
            "delivery_profile": facts["delivery_profile"],
        }

    if not facts["credentials_present"]:
        return refuse("missing_credentials")
    if facts["is_secondary"] and facts["multiplex_active"] and not facts["profile_bound"]:
        return refuse("unbound_secondary")
    if facts["multiplex_active"] and not facts["scope_bound"]:
        return refuse("unscoped_profile")
    if not facts["chat_known"]:
        return refuse("unknown_chat")
    if facts["route_profile"] and facts["route_profile"] not in facts["served_profiles"]:
        return refuse("unserved_profile")
    if not facts["source_id_present"] or not facts["resolved_chat_id"]:
        return refuse("missing_sender")

    chat_type = facts["chat_type"] if facts["chat_type"] in ("dm", "group", "room") else "dm"
    lists = {
        "dm": facts["allowed_users"], "group": facts["allowed_groups"], "room": facts["allowed_rooms"],
    }
    sid = facts["resolved_chat_id"]
    member = bool(sid) and sid in lists[chat_type]
    if facts["allow_all"]:
        grant = "allow_all"
    elif member:
        grant = {"dm": "user_allowlist", "group": "group_allowlist", "room": "room_allowlist"}[chat_type]
    else:
        return refuse("authz_denied")
    if not facts["delivery_adapter_present"]:
        return refuse("no_delivery_adapter")
    wrong_bot = (
        bool(facts["delivery_profile"])
        and bool(facts["transport_profile"])
        and facts["delivery_profile"] != facts["transport_profile"]
    )
    if wrong_bot:
        return refuse("wrong_bot")
    return {
        "admitted": True, "reason": "accepted", "grant": grant, "chat_type": chat_type,
        "delivery_profile": facts["delivery_profile"] or facts["transport_profile"] or "",
    }


def _message_decision(facts: dict) -> dict:
    msg_type = facts["msg_type"]
    if msg_type == "text":
        text = facts["raw_text"]
    elif msg_type in _INBOUND_MEDIA_EXT:
        text = f"[{msg_type}]"
    elif msg_type == "sticker":
        text = f"[sticker: {', '.join(facts['sticker_keywords'])}]" if facts["sticker_keywords"] else "[sticker]"
    elif msg_type == "location":
        text = f"[location: {facts['location_title']} {facts['location_address']}]".strip()
    else:
        text = f"[unsupported message type: {msg_type}]"
    media_kind = _INBOUND_MEDIA_EXT.get(msg_type, "")
    if not media_kind:
        media_reason = "none"
        media_eligible = False
    elif not facts["message_id_present"]:
        media_reason = "missing_id"
        media_eligible = False
    elif not facts["client_present"]:
        media_reason = "no_client"
        media_eligible = False
    else:
        media_reason = "eligible"
        media_eligible = True
    is_command = text.startswith("/")
    name = text[1:].split()[0].split("@", 1)[0].lower() if is_command and text[1:].split() else ""
    return {
        "text": text,
        "message_type": _MESSAGE_TYPES.get(msg_type, "TEXT"),
        "media_kind": media_kind,
        "media_reason": media_reason,
        "media_eligible": media_eligible,
        "synthetic": msg_type != "text",
        "is_command": is_command,
        "command_name": name,
        "mentions_stripped": False,  # LINE never strips @mentions; text passes verbatim
    }


def _dedup_decision(facts: dict) -> dict:
    key = facts["key"]
    duplicate = bool(facts["seen"])
    if not key:
        reason = "missing_id"
    elif duplicate:
        reason = "seen"
    else:
        reason = "new"
    receipt = bool(facts["accepted"]) and not duplicate and bool(key)
    order = list(facts["order"])
    if receipt and key not in order:
        order.append(key)
    evicted: list[str] = []
    cap = max(0, facts["cap"])
    while len(order) > cap:
        evicted.append(order.pop(0))
    return {
        "key": key, "duplicate": duplicate, "reason": reason, "receipt": receipt,
        "retained": order, "evicted": evicted,
    }


def _split_count(text: str, max_chars: int, max_messages: int) -> int:
    """Count the bubbles ``split_for_line`` would emit (same breaks, same budget)."""
    if not text:
        return 0
    if len(text) <= max_chars:
        return 1
    chunks = 0
    remaining = text
    limit = max(1, max_chars)
    while remaining and chunks < max_messages and len(remaining) > limit:
        cuts = [remaining.rfind(sep, 0, limit) for sep in ("\n\n", "\n", " ")]
        cut = next((c for c in cuts if c >= int(limit * 0.5)), cuts[-1])
        if cut <= 0:
            cut = limit
        chunks += 1
        remaining = remaining[cut:].lstrip()
    if remaining and chunks < max_messages:
        chunks += 1
    return chunks


def _outbound_decision(facts: dict) -> dict:
    target = facts["target_ref"].strip()
    kind = _TARGET_KIND.get(target[:1], "dm")
    pending = facts["pending_state"]
    if not target:
        route = "none"
    elif pending == "pending" and not facts["is_interim"]:
        route = "cache"
    elif facts["reply_token_present"] and facts["reply_token_unexpired"] and not facts["force_push"]:
        route = "reply"
    else:
        route = "push"
    chunk_count = _split_count(facts["content"], facts["safe_chars"], facts["max_messages"]) if route != "cache" else 0

    media_kind = facts["media_kind"]
    if not media_kind:
        media_eligible, media_reason = True, "none"
    elif not facts["media_file_exists"]:
        media_eligible, media_reason = False, "missing_file"
    else:
        cap = facts["image_cap"] if media_kind == "image" else facts["av_cap"]
        if facts["media_bytes"] > cap:
            media_eligible, media_reason = False, "oversized"
        elif not facts["public_url_present"] and facts["wildcard_bind"]:
            media_eligible, media_reason = False, "no_public_url"
        elif facts["public_url_present"] and not facts["public_url_https"]:
            media_eligible, media_reason = False, "not_https"
        else:
            media_eligible, media_reason = True, "eligible"
    return {
        "target": target,
        "target_kind": kind,
        "route": route,
        "reply_token_used": route == "reply",
        "chunk_count": chunk_count,
        "media_eligible": media_eligible,
        "media_reason": media_reason,
        "send_kind": media_kind if media_eligible else "text",
    }


def _postback_decision(facts: dict) -> dict:
    request_id = facts["request_id"]
    if not facts["client_present"] or not facts["reply_token_present"]:
        return {
            "action_kind": "no_token", "request_id": request_id, "delivery": "none",
            "notice": "", "entry_settled": False, "pending_mapping_cleared": False,
        }
    usable = (
        facts["entry_present"]
        and facts["action"] == "show_response"
        and bool(request_id)
        and facts["entry_chat_id"] == facts["target_chat_id"]
    )
    if not usable:
        delivery = "reply" if facts["reply_send_ok"] else "none"
        return {
            "action_kind": "expired", "request_id": request_id, "delivery": delivery,
            "notice": "expired", "entry_settled": False,
            "pending_mapping_cleared": bool(facts["pending_button_matches"]),
        }
    state = facts["entry_state"]
    if state in ("ready", "error"):
        if facts["reply_send_ok"]:
            delivery, settled = "reply", True
        elif state == "ready":
            delivery, settled = "push", True
        else:
            delivery, settled = "none", False
        return {
            "action_kind": "deliver", "request_id": request_id, "delivery": delivery,
            "notice": "" if state == "ready" else "error", "entry_settled": settled,
            "pending_mapping_cleared": settled,
        }
    notice = "delivered" if state == "delivered" else "pending"
    return {
        "action_kind": "notice", "request_id": request_id,
        "delivery": "reply" if facts["reply_send_ok"] else "none",
        "notice": notice, "entry_settled": False, "pending_mapping_cleared": False,
    }


def mirror(facts: dict) -> dict:
    signature = _signature_decision(facts["signature"])
    routing = _routing_decision(facts["event"])
    identity = _identity_decision(facts["identity"])
    auth = _auth_decision(facts["auth"])
    message = _message_decision(facts["message"])
    dedup = _dedup_decision(facts["dedup"])
    outbound = _outbound_decision(facts["outbound"])
    postback = _postback_decision(facts["postback"])

    if signature["status"] != 200:
        decision, reason = "refuse", signature["reason"]
    elif routing["drop_reason"]:
        decision = "ignore" if routing["kind"] == "ignore" else "refuse"
        reason = routing["drop_reason"]
    elif not auth["admitted"]:
        decision, reason = "refuse", auth["reason"]
    elif dedup["duplicate"] and routing["event_class"] in ("message", "postback", "lifecycle"):
        decision, reason = "refuse", "duplicate"
    elif routing["event_class"] == "message" and message["media_kind"] and not message["media_eligible"]:
        decision, reason = "refuse", "media_ineligible"
    elif routing["event_class"] == "message" and not message["text"]:
        decision, reason = "refuse", "empty_message"
    elif routing["event_class"] == "postback" and postback["action_kind"] == "no_token":
        decision, reason = "ignore", "no_reply_token"
    elif routing["kind"] == "lifecycle":
        decision, reason = "accept", "lifecycle_event"
    elif routing["event_class"] in ("message", "postback"):
        decision, reason = "accept", "accepted"
    else:
        decision, reason = "refuse", "unknown_event"

    a = facts["auth"]
    wrong_bot = bool(a["delivery_profile"]) and bool(a["transport_profile"]) and (
        a["delivery_profile"] != a["transport_profile"]
    )
    return {
        "signature": signature, "routing": routing, "identity": identity, "auth": auth,
        "message": message, "dedup": dedup, "outbound": outbound, "postback": postback,
        "decision": decision, "reason": reason,
        "no_wrong_bot_delivery": not wrong_bot,
        "prompt_cache_stable": True,
    }


# --------------------------------------------------------------------------- #
# Fact builders
# --------------------------------------------------------------------------- #

_USER = "U1234567890"


def signature(body_bytes: int = 512, *, body_cap: int = BODY_CAP, signature_present: bool = True,
              secret_present: bool = True, signature_valid: bool = True, json_valid: bool = True) -> dict:
    return {
        "body_bytes": body_bytes, "body_cap": body_cap, "signature_present": signature_present,
        "secret_present": secret_present, "signature_valid": signature_valid, "json_valid": json_valid,
    }


def event(kind: str = "message", *, dedup_seen: bool = False, self_message: bool = False,
          bot_user_id_present: bool = True, source_type: str = "user",
          source_id_present: bool = True, reply_token_present: bool = True,
          message_type: str = "text", message_id_present: bool = True) -> dict:
    return {
        "kind": kind, "dedup_seen": dedup_seen, "self_message": self_message,
        "bot_user_id_present": bot_user_id_present, "source_type": source_type,
        "source_id_present": source_id_present, "reply_token_present": reply_token_present,
        "message_type": message_type, "message_id_present": message_id_present,
    }


def identity(source_type: str = "user", *, source_user_id: str = _USER, group_id: str = "",
             room_id: str = "", reply_token_present: bool = True) -> dict:
    return {
        "source_type": source_type, "source_user_id": source_user_id, "group_id": group_id,
        "room_id": room_id, "reply_token_present": reply_token_present,
    }


def auth(*, credentials_present: bool = True, allow_all: bool = False,
         allowed_users: list[str] | None = None, allowed_groups: list[str] | None = None,
         allowed_rooms: list[str] | None = None, source_type: str = "user",
         resolved_chat_id: str = _USER, chat_type: str = "dm", source_id_present: bool = True,
         multiplex_active: bool = False, scope_bound: bool = True, profile_bound: bool = True,
         is_secondary: bool = False, transport_profile: str = "default", route_profile: str = "",
         served_profiles: list[str] | None = None, delivery_profile: str = "",
         delivery_adapter_present: bool = True, chat_known: bool = True) -> dict:
    return {
        "credentials_present": credentials_present, "allow_all": allow_all,
        "allowed_users": list(allowed_users if allowed_users is not None else [_USER]),
        "allowed_groups": list(allowed_groups or []), "allowed_rooms": list(allowed_rooms or []),
        "source_type": source_type, "resolved_chat_id": resolved_chat_id, "chat_type": chat_type,
        "source_id_present": source_id_present, "multiplex_active": multiplex_active,
        "scope_bound": scope_bound, "profile_bound": profile_bound, "is_secondary": is_secondary,
        "transport_profile": transport_profile, "route_profile": route_profile,
        "served_profiles": list(served_profiles if served_profiles is not None else ["default"]),
        "delivery_profile": delivery_profile, "delivery_adapter_present": delivery_adapter_present,
        "chat_known": chat_known,
    }


def message(msg_type: str = "text", *, raw_text: str = "hello", sticker_keywords: list[str] | None = None,
            location_title: str = "", location_address: str = "", message_id_present: bool = True,
            client_present: bool = True) -> dict:
    return {
        "msg_type": msg_type, "raw_text": raw_text,
        "sticker_keywords": list(sticker_keywords or []), "location_title": location_title,
        "location_address": location_address, "message_id_present": message_id_present,
        "client_present": client_present,
    }


def dedup(key: str = "evt-1", *, seen: bool = False, order: list[str] | None = None,
          cap: int = DEDUP_CAP, accepted: bool = True) -> dict:
    return {"key": key, "seen": seen, "order": list(order or []), "cap": cap, "accepted": accepted}


def outbound(target_ref: str = _USER, *, reply_token_present: bool = True,
             reply_token_unexpired: bool = True, force_push: bool = False,
             content: str = "answer", pending_state: str = "", is_interim: bool = False,
             media_kind: str = "", media_bytes: int = 0, media_file_exists: bool = True,
             image_cap: int = IMAGE_CAP, av_cap: int = AV_CAP, public_url_present: bool = True,
             public_url_https: bool = True, wildcard_bind: bool = False,
             safe_chars: int = SAFE_CHARS, max_messages: int = MAX_MESSAGES) -> dict:
    return {
        "target_ref": target_ref, "reply_token_present": reply_token_present,
        "reply_token_unexpired": reply_token_unexpired, "force_push": force_push,
        "content": content, "pending_state": pending_state, "is_interim": is_interim,
        "media_kind": media_kind, "media_bytes": media_bytes,
        "media_file_exists": media_file_exists, "image_cap": image_cap, "av_cap": av_cap,
        "public_url_present": public_url_present, "public_url_https": public_url_https,
        "wildcard_bind": wildcard_bind, "safe_chars": safe_chars, "max_messages": max_messages,
    }


def postback(*, action: str = "show_response", request_id: str = "rid-1", entry_present: bool = True,
             entry_chat_id: str = _USER, entry_state: str = "ready", reply_token_present: bool = True,
             target_chat_id: str = _USER, pending_button_matches: bool = True,
             client_present: bool = True, reply_send_ok: bool = True) -> dict:
    return {
        "action": action, "request_id": request_id, "entry_present": entry_present,
        "entry_chat_id": entry_chat_id, "entry_state": entry_state,
        "reply_token_present": reply_token_present, "target_chat_id": target_chat_id,
        "pending_button_matches": pending_button_matches, "client_present": client_present,
        "reply_send_ok": reply_send_ok,
    }


def facts(name: str, *, signature_fact: dict | None = None, event_fact: dict | None = None,
          identity_fact: dict | None = None, auth_fact: dict | None = None,
          message_fact: dict | None = None, dedup_fact: dict | None = None,
          outbound_fact: dict | None = None, postback_fact: dict | None = None) -> dict:
    result = {
        "signature": signature_fact if signature_fact is not None else signature(),
        "event": event_fact if event_fact is not None else event(),
        "identity": identity_fact if identity_fact is not None else identity(),
        "auth": auth_fact if auth_fact is not None else auth(),
        "message": message_fact if message_fact is not None else message(),
        "dedup": dedup_fact if dedup_fact is not None else dedup(),
        "outbound": outbound_fact if outbound_fact is not None else outbound(),
        "postback": postback_fact if postback_fact is not None else postback(),
    }
    assert tuple(result) == FACT_KEYS, name
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, fact: dict) -> None:
        expected = mirror(fact)
        assert tuple(expected) == VERDICT_KEYS, name
        for key, keys in (
            ("signature", SIGNATURE_VERDICT_KEYS), ("routing", ROUTING_KEYS),
            ("identity", IDENTITY_VERDICT_KEYS), ("auth", AUTH_VERDICT_KEYS),
            ("message", MESSAGE_VERDICT_KEYS), ("dedup", DEDUP_VERDICT_KEYS),
            ("outbound", OUTBOUND_VERDICT_KEYS), ("postback", POSTBACK_VERDICT_KEYS),
        ):
            assert tuple(expected[key]) == keys, (name, key)
        for key, keys in (
            ("signature", SIGNATURE_KEYS), ("event", EVENT_KEYS), ("identity", IDENTITY_KEYS),
            ("auth", AUTH_KEYS), ("message", MESSAGE_KEYS), ("dedup", DEDUP_KEYS),
            ("outbound", OUTBOUND_KEYS), ("postback", POSTBACK_KEYS),
        ):
            assert tuple(fact[key]) == keys, (name, key)
        recorded.append({"name": name, "input": fact, "expected": expected})

    # --- body cap + HMAC signature gate ---------------------------------------
    add("sig_ok", facts("sig_ok"))
    add("sig_at_cap", facts("sig_at_cap", signature_fact=signature(body_bytes=BODY_CAP)))
    add("sig_oversized", facts("sig_oversized", signature_fact=signature(body_bytes=BODY_CAP + 1)))
    add("sig_missing_signature", facts(
        "sig_missing_signature", signature_fact=signature(signature_present=False)))
    add("sig_missing_secret", facts("sig_missing_secret", signature_fact=signature(secret_present=False)))
    add("sig_hmac_mismatch", facts("sig_hmac_mismatch", signature_fact=signature(signature_valid=False)))
    add("sig_bad_json", facts("sig_bad_json", signature_fact=signature(json_valid=False)))

    # --- webhook event routing -------------------------------------------------
    add("route_message", facts("route_message"))
    add("route_message_missing_source", facts(
        "route_message_missing_source", event_fact=event(source_id_present=False)))
    add("route_message_image", facts(
        "route_message_image", event_fact=event(message_type="image"), message_fact=message("image")))
    add("route_message_sticker", facts(
        "route_message_sticker", event_fact=event(message_type="sticker"),
        message_fact=message("sticker", sticker_keywords=["hi", "ok"])))
    add("route_postback", facts("route_postback", event_fact=event("postback")))
    add("route_follow", facts("route_follow", event_fact=event("follow")))
    add("route_unfollow", facts("route_unfollow", event_fact=event("unfollow")))
    add("route_group_join", facts("route_group_join", event_fact=event("join")))
    add("route_group_leave", facts("route_group_leave", event_fact=event("leave")))
    add("route_room_join", facts("route_room_join", event_fact=event("join")))
    add("route_room_leave", facts("route_room_leave", event_fact=event("leave")))
    add("route_beacon_ignored", facts("route_beacon_ignored", event_fact=event("beacon")))
    add("route_member_joined_ignored", facts(
        "route_member_joined_ignored", event_fact=event("memberJoined")))
    add("route_unknown_event", facts("route_unknown_event", event_fact=event("something_else")))
    add("route_duplicate", facts("route_duplicate", event_fact=event(dedup_seen=True)))
    add("route_self_echo", facts("route_self_echo", event_fact=event(self_message=True)))
    add("route_self_echo_no_bot_id", facts(
        "route_self_echo_no_bot_id", event_fact=event(self_message=True, bot_user_id_present=False)))

    # --- user / group / room identity -----------------------------------------
    group = "C1234567890"
    room = "R1234567890"
    add("identity_dm_user", facts("identity_dm_user"))
    add("identity_group_source", facts(
        "identity_group_source", identity_fact=identity("group", group_id=group),
        auth_fact=auth(resolved_chat_id=group, chat_type="group", allowed_groups=[group])))
    add("identity_room_source", facts(
        "identity_room_source", identity_fact=identity("room", room_id=room),
        auth_fact=auth(resolved_chat_id=room, chat_type="room", allowed_rooms=[room])))
    add("identity_unknown_source", facts(
        "identity_unknown_source", identity_fact=identity("unknown"),
        auth_fact=auth(resolved_chat_id="", chat_known=False)))
    add("identity_user_id_fallback", facts(
        "identity_user_id_fallback", identity_fact=identity(source_user_id="")))
    add("identity_prefix_u", facts("identity_prefix_u"))
    add("identity_prefix_c", facts(
        "identity_prefix_c", outbound_fact=outbound(target_ref=group)))
    add("identity_prefix_r", facts(
        "identity_prefix_r", outbound_fact=outbound(target_ref=room)))
    add("identity_reply_token_stash", facts(
        "identity_reply_token_stash", identity_fact=identity(reply_token_present=True)))
    add("identity_no_reply_token", facts(
        "identity_no_reply_token", identity_fact=identity(reply_token_present=False)))
    add("identity_loading_dm", facts("identity_loading_dm"))
    add("identity_loading_group_denied", facts(
        "identity_loading_group_denied", identity_fact=identity("group", group_id=group),
        auth_fact=auth(resolved_chat_id=group, chat_type="group", allowed_groups=[group])))

    # --- three-list allowlist / fail-closed multiplex --------------------------
    add("auth_allow_all", facts("auth_allow_all", auth_fact=auth(allow_all=True, allowed_users=[])))
    add("auth_user_allowlist", facts("auth_user_allowlist"))
    add("auth_group_allowlist", facts(
        "auth_group_allowlist", auth_fact=auth(resolved_chat_id=group, chat_type="group",
                                               allowed_groups=[group], allowed_users=[])))
    add("auth_room_allowlist", facts(
        "auth_room_allowlist", auth_fact=auth(resolved_chat_id=room, chat_type="room",
                                              allowed_rooms=[room], allowed_users=[])))
    add("auth_wrong_list_denied", facts(
        "auth_wrong_list_denied", auth_fact=auth(resolved_chat_id=group, chat_type="group",
                                                 allowed_groups=[_USER], allowed_users=[])))
    add("auth_group_list_denied", facts(
        "auth_group_list_denied", auth_fact=auth(resolved_chat_id=group, chat_type="group",
                                                 allowed_groups=[], allowed_users=[group])))
    add("auth_room_list_denied", facts(
        "auth_room_list_denied", auth_fact=auth(resolved_chat_id=room, chat_type="room",
                                               allowed_rooms=[], allowed_users=[room])))
    add("auth_missing_credentials", facts(
        "auth_missing_credentials", auth_fact=auth(credentials_present=False)))
    add("auth_unbound_secondary", facts(
        "auth_unbound_secondary", auth_fact=auth(is_secondary=True, multiplex_active=True,
                                                 profile_bound=False)))
    add("auth_unscoped_multiplex", facts(
        "auth_unscoped_multiplex", auth_fact=auth(multiplex_active=True, scope_bound=False)))
    add("auth_unknown_chat", facts("auth_unknown_chat", auth_fact=auth(chat_known=False)))
    add("auth_unserved_route", facts(
        "auth_unserved_route", auth_fact=auth(route_profile="satellite", served_profiles=["default"])))
    add("auth_wrong_bot_delivery", facts(
        "auth_wrong_bot_delivery", auth_fact=auth(delivery_profile="satellite")))
    add("auth_no_delivery_adapter", facts(
        "auth_no_delivery_adapter", auth_fact=auth(delivery_adapter_present=False)))
    add("auth_missing_sender", facts(
        "auth_missing_sender", auth_fact=auth(source_id_present=False)))

    # --- text / sticker / media / location normalization ----------------------
    add("message_text", facts("message_text"))
    add("message_slash_text_is_text", facts(
        "message_slash_text_is_text", message_fact=message(raw_text="/help please")))
    add("message_mentions_passthrough", facts(
        "message_mentions_passthrough", message_fact=message(raw_text="@bot hello")))
    add("message_image_eligible", facts(
        "message_image_eligible", message_fact=message("image")))
    add("message_image_missing_id", facts(
        "message_image_missing_id", message_fact=message("image", message_id_present=False)))
    add("message_audio_eligible", facts(
        "message_audio_eligible", message_fact=message("audio")))
    add("message_video_eligible", facts(
        "message_video_eligible", message_fact=message("video")))
    add("message_file_eligible", facts("message_file_eligible", message_fact=message("file")))
    add("message_file_no_client", facts(
        "message_file_no_client", message_fact=message("file", client_present=False)))
    add("message_sticker_keywords", facts(
        "message_sticker_keywords", message_fact=message("sticker", sticker_keywords=["hi", "ok"])))
    add("message_sticker_plain", facts(
        "message_sticker_plain", message_fact=message("sticker")))
    add("message_location", facts(
        "message_location", message_fact=message("location", location_title="Home",
                                                 location_address="1 Main St")))
    add("message_unsupported", facts(
        "message_unsupported", message_fact=message("mystery")))

    # --- webhookEventId dedupe -------------------------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_seen", facts("dedup_seen", event_fact=event(dedup_seen=True),
                            dedup_fact=dedup(seen=True)))
    add("dedup_missing_id", facts("dedup_missing_id", dedup_fact=dedup(key="")))
    add("dedup_receipt_recorded", facts(
        "dedup_receipt_recorded", dedup_fact=dedup(key="evt-new")))
    add("dedup_no_accept", facts(
        "dedup_no_accept", dedup_fact=dedup(key="evt-new", accepted=False)))
    add("dedup_eviction", facts(
        "dedup_eviction", dedup_fact=dedup(key="evt-new", cap=2, order=["evt-old", "evt-mid"])))

    # --- reply token / outbound target resolution / media caps ----------------
    add("outbound_reply_text", facts("outbound_reply_text"))
    add("outbound_push_expired_token", facts(
        "outbound_push_expired_token", outbound_fact=outbound(reply_token_unexpired=False)))
    add("outbound_push_no_token", facts(
        "outbound_push_no_token", outbound_fact=outbound(reply_token_present=False)))
    add("outbound_push_forced", facts(
        "outbound_push_forced", outbound_fact=outbound(force_push=True)))
    add("outbound_cache_pending", facts(
        "outbound_cache_pending", outbound_fact=outbound(pending_state="pending")))
    add("outbound_interim_bypasses_cache", facts(
        "outbound_interim_bypasses_cache",
        outbound_fact=outbound(pending_state="pending", is_interim=True)))
    add("outbound_no_target", facts(
        "outbound_no_target", outbound_fact=outbound(target_ref="")))
    add("outbound_chunk_single", facts("outbound_chunk_single"))
    add("outbound_chunk_two", facts(
        "outbound_chunk_two", outbound_fact=outbound(content="x" * (SAFE_CHARS + 100))))
    add("outbound_chunk_budget", facts(
        "outbound_chunk_budget", outbound_fact=outbound(content="x" * (SAFE_CHARS * 10))))
    add("outbound_target_group", facts(
        "outbound_target_group", outbound_fact=outbound(target_ref=group)))
    add("outbound_target_room", facts(
        "outbound_target_room", outbound_fact=outbound(target_ref=room)))
    add("outbound_image_ok", facts(
        "outbound_image_ok", outbound_fact=outbound(media_kind="image", media_bytes=1024)))
    add("outbound_image_oversized", facts(
        "outbound_image_oversized", outbound_fact=outbound(media_kind="image",
                                                           media_bytes=IMAGE_CAP + 1)))
    add("outbound_audio_ok", facts(
        "outbound_audio_ok", outbound_fact=outbound(media_kind="audio", media_bytes=AV_CAP)))
    add("outbound_video_ok", facts(
        "outbound_video_ok", outbound_fact=outbound(media_kind="video", media_bytes=1024)))
    add("outbound_media_missing_file", facts(
        "outbound_media_missing_file",
        outbound_fact=outbound(media_kind="image", media_file_exists=False)))
    add("outbound_media_no_public_url", facts(
        "outbound_media_no_public_url",
        outbound_fact=outbound(media_kind="image", public_url_present=False, wildcard_bind=True)))
    add("outbound_media_not_https", facts(
        "outbound_media_not_https",
        outbound_fact=outbound(media_kind="image", public_url_https=False)))

    # --- postback cache / command translation ---------------------------------
    add("postback_ready_deliver", facts("postback_ready_deliver"))
    add("postback_ready_push_fallback", facts(
        "postback_ready_push_fallback", postback_fact=postback(reply_send_ok=False)))
    add("postback_error_deliver", facts(
        "postback_error_deliver", postback_fact=postback(entry_state="error")))
    add("postback_error_reply_failed", facts(
        "postback_error_reply_failed",
        postback_fact=postback(entry_state="error", reply_send_ok=False)))
    add("postback_delivered_notice", facts(
        "postback_delivered_notice", postback_fact=postback(entry_state="delivered")))
    add("postback_pending_notice", facts(
        "postback_pending_notice", postback_fact=postback(entry_state="pending")))
    add("postback_unknown_expired", facts(
        "postback_unknown_expired", postback_fact=postback(entry_present=False)))
    add("postback_wrong_chat", facts(
        "postback_wrong_chat", postback_fact=postback(entry_chat_id="Uother")))
    add("postback_no_token", facts(
        "postback_no_token", postback_fact=postback(reply_token_present=False)))
    add("postback_cancel", facts(
        "postback_cancel", postback_fact=postback(action="cancel")))

    assert len({case["name"] for case in recorded}) == len(recorded)
    return recorded


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": (
            "Pure decisions only: aiohttp objects, HMAC computation, channel tokens/secrets, "
            "network, clock, filesystem, env reads and process state are injected facts; no live "
            "adapter or client is touched and no secret is ever emitted."
        ),
        "source": (
            "plugins/platforms/line/adapter.py + plugin.yaml + gateway/platforms/webhook.py + "
            "shared_ingress.py + base.py + helpers.py + _shared.py + gateway/AGENTS.md + "
            "plugins/AGENTS.md + rust/hermes_contracts/src/gateway_adapters.rs"
        ),
        "defaults": {
            "body_cap": BODY_CAP,
            "bubble_chars": BUBBLE_CHARS,
            "safe_chars": SAFE_CHARS,
            "max_messages": MAX_MESSAGES,
            "reply_token_ttl_s": REPLY_TOKEN_TTL_S,
            "image_cap": IMAGE_CAP,
            "av_cap": AV_CAP,
            "media_token_ttl_s": MEDIA_TOKEN_TTL_S,
            "dedup_cap": DEDUP_CAP,
            "slow_threshold_s": SLOW_THRESHOLD,
            "webhook_port": WEBHOOK_PORT,
            "lifecycle_events": list(_LIFECYCLE),
            "ignored_events": list(_IGNORED),
            "inbound_media_ext": dict(_INBOUND_MEDIA_EXT),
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
