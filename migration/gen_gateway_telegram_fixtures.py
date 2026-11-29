"""Record the TELEGRAM adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull config, the python-telegram-bot
SDK, filesystem and network dependencies at import time):

  * ``plugins/platforms/telegram/adapter.py`` — update/event dispatch, chat-type normalization,
    sender auth prefilter, mention/command extraction, callback/inline handling, media size and
    outbound parse-mode selection.
  * ``plugins/platforms/telegram/update_admission.py`` — the ``bot_id:update_id`` claim/receipt
    dedupe key, its 24h TTL and 4096-entry bounded cache.
  * ``plugins/platforms/telegram/telegram_addressing.py`` — leading-handle addressing,
    foreign command targets and ``@bot``-trigger cleanup.
  * ``plugins/platforms/telegram/telegram_entities.py`` — text/caption/rich addressing sources.
  * ``plugins/platforms/telegram/telegram_ids.py`` — numeric vs ``@username`` chat ids, send
    targets and positive reply anchors.
  * ``plugins/platforms/telegram/telegram_media_budget.py`` — media source keys and budgets.
  * ``hermes_cli/commands_platforms.py`` — Telegram command-name sanitizing, 32-char clamping,
    the 60-slot menu cap and description folding/truncation (registered-command resolution).
  * ``gateway/platforms/base.py`` — the Telegram thread/reply-anchor rule.
  * ``gateway/AGENTS.md`` + ``plugins/AGENTS.md`` — one identity per event, token locks,
    multiplex fail-closed scoped reads, intake-vs-delivery bot and no-wrong-bot delivery.

The native decision core is ``rust/hermes_backend/src/gateway_telegram.rs``; its byte replay is
``rust/hermes_backend/tests/gateway_telegram_parity.rs``; the freshness guard is
``migration/test_gateway_telegram_parity.py``. The field-name mirror
``rust/hermes_contracts/src/gateway_adapters.rs`` is read for alignment, never duplicated.

Everything in the fixture is an injected fact; the Python mirror below is the *same* pure
algorithm as the Rust core. No filesystem write except the fixture, no env, no clock, no
network, no PTB SDK, no secrets, no token is ever emitted.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_telegram_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "telegram" / "adapter.py"
_ADMISSION = _REPO / "plugins" / "platforms" / "telegram" / "update_admission.py"
_ADDRESSING = _REPO / "plugins" / "platforms" / "telegram" / "telegram_addressing.py"
_ENTITIES = _REPO / "plugins" / "platforms" / "telegram" / "telegram_entities.py"
_IDS = _REPO / "plugins" / "platforms" / "telegram" / "telegram_ids.py"
_MEDIA_BUDGET = _REPO / "plugins" / "platforms" / "telegram" / "telegram_media_budget.py"
_COMMANDS = _REPO / "hermes_cli" / "commands_platforms.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_PLUGINS_DOC = _REPO / "plugins" / "AGENTS.md"
_MIRROR = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_telegram.json"

SCHEMA = "hermes-gateway-telegram-v1"
_FOREIGN_BOT_RE = r'_FOREIGN_BOT_HANDLE_RE = re.compile(r"[a-z0-9_]{2,29}bot", re.IGNORECASE)'


# --------------------------------------------------------------------------- #
# ast helpers — read the real Python, assert every pinned marker
# --------------------------------------------------------------------------- #


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus simple arithmetic wrappers (`24 * 60 * 60`)."""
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


def _regex_pattern(tree: ast.Module, name: str) -> str:
    """The literal first argument of an ``re.compile(...)`` assignment."""
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and isinstance(node.value, ast.Call):
            if any(isinstance(target, ast.Name) and target.id == name for target in node.targets):
                if node.value.args and isinstance(node.value.args[0], ast.Constant):
                    return str(node.value.args[0].value)
    raise AssertionError(f"missing regex assignment {name}")


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _contains(tree: ast.Module, value: str) -> bool:
    return any(isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree))


def _verify_python_contract() -> dict[str, Any]:
    adapter = _module(_ADAPTER)
    admission = _module(_ADMISSION)
    addressing = _module(_ADDRESSING)
    entities = _module(_ENTITIES)
    ids = _module(_IDS)
    budget = _module(_MEDIA_BUDGET)
    commands = _module(_COMMANDS)
    adapter_src = _source(_ADAPTER)
    admission_src = _source(_ADMISSION)
    addressing_src = _source(_ADDRESSING)
    ids_src = _source(_IDS)
    commands_src = _source(_COMMANDS)
    base_src = _source(_BASE)

    # --- adapter: routing, auth, chat type, parse mode, media ------------------
    for name in (
        "_normalize_chat_type", "_gateway_chat_type", "_source_from_message_for_auth",
        "_source_from_reaction_for_auth", "_is_user_authorized_from_message",
        "_is_callback_user_authorized", "_should_process_message", "_build_message_event",
        "_extract_bot_mention_usernames", "_message_mentions_bot",
        "_explicit_bot_mentions_exclude_self", "_register_command_menu", "_bot_commands",
        "_menu_fingerprint", "_notification_kwargs", "_download_observed_media",
        "_send_chunk_markdown_or_plain", "_chunk_reply_routing", "_parse_page",
        "_handle_inline_query", "_handle_callback_query",
    ):
        assert name in _all_functions(adapter), f"missing adapter helper {name}"

    assert 'if normalized == "private":' in adapter_src
    assert 'return "forum" if is_forum else "group"' in adapter_src
    assert 'thread_id = str(thread_id_raw)' in adapter_src
    assert 'if mode == "off":' in adapter_src
    assert 'return chunk_index == 0  # "first" (default)' in adapter_src
    assert '"disable_notification": True' in adapter_src
    assert 'return await send(chunk, ParseMode.MARKDOWN_V2)' in adapter_src
    assert 'return await send(_strip_mdv2(chunk), None)' in adapter_src
    assert 'if not (0 < self._int_or_zero(file_size) <= getattr(self, "_max_doc_bytes", 20 * 1024 * 1024)):' in adapter_src
    assert 'self._max_doc_bytes: int = 2 * 1024 * 1024 * 1024 if extra.get("base_url") else 20 * 1024 * 1024' in adapter_src
    assert 'RICH_MESSAGE_MAX_CHARS = 32768' in adapter_src
    assert 'return int(text) if text.isascii() and text.isdigit() and int(text) > 0 else None' in ids_src
    assert _assign_literal(adapter, "_BOT_COMMAND_DESCRIPTION_LIMIT") == 256
    assert _FOREIGN_BOT_RE in adapter_src

    # --- update admission: dedupe / idempotency --------------------------------
    for name in (
        "_receipt_path", "_load_receipts", "_field_names", "_record_receipt", "_flush_receipts",
        "_topic_lane", "build_update_processor",
    ):
        assert name in _all_functions(admission), f"missing admission helper {name}"
    assert _assign_literal(admission, "RECEIPT_TTL_SECONDS") == 86400
    assert _assign_literal(admission, "_SEEN_CAP") == 4096
    assert _assign_literal(admission, "DEFAULT_MAX_CONCURRENT_UPDATES") == 32
    assert 'key = f"{bot_id}:{update.update_id}"' in admission_src
    assert 'if key in seen or key in pending:' in admission_src
    assert 'if claim.accepted or (claim.completed and not claim.failed):' in admission_src
    assert 'return bool(getattr(message, "is_topic_message", False))' not in admission_src
    assert 'if getattr(message, "is_topic_message", False) is not True' in admission_src

    # --- addressing / entities / ids -------------------------------------------
    for name in (
        "_leading_handles", "leading_bot_handles", "foreign_command_target",
        "clean_bot_trigger_text", "_command_after_address",
    ):
        assert name in _all_functions(addressing), f"missing addressing helper {name}"
    assert _assign_literal(addressing, "_SEPARATORS") == " \t\n\r,:;"
    for name in ("addressing_sources", "addressing_text", "expand_link_entities", "rich_message_text"):
        assert name in _all_functions(entities), f"missing entity helper {name}"
    assert _assign_literal(entities, "_MAX_RICH_DEPTH") == 64
    for name in (
        "normalize_telegram_chat_id", "looks_like_telegram_username", "parse_telegram_username_target",
        "parse_send_target", "parse_telegram_message_id",
    ):
        assert name in _all_functions(ids), f"missing id helper {name}"
    assert _regex_pattern(ids, "_TELEGRAM_USERNAME_RE") == r"@[A-Za-z0-9_]{4,32}"
    assert _regex_pattern(ids, "_SEND_TARGET_RE") == r"^\s*(-?\d+)(?::(\d+))?\s*$"
    assert _regex_pattern(ids, "_NAMED_DM_TOPIC_TARGET_RE") == r"^\s*(\d+):([^:\s][^:]*?)\s*$"

    # --- media budget ----------------------------------------------------------
    for name in ("media_sources", "scaled_budgets"):
        assert name in _all_functions(budget), f"missing media budget helper {name}"
    assert _assign_literal(budget, "_MEDIA_KEYS") == (
        "animation", "audio", "document", "photo", "sticker", "video", "video_note", "voice", "thumbnail"
    )
    assert _assign_literal(budget, "MEDIA_READ_TIMEOUT") == 60.0
    assert _assign_literal(budget, "MEDIA_WRITE_TIMEOUT") == 60.0

    # --- command registry / menu ------------------------------------------------
    for name in (
        "_sanitize_telegram_name", "_normalize_telegram_desc", "_truncate_desc",
        "_clamp_command_names", "telegram_bot_commands", "telegram_menu_commands",
        "telegram_menu_max_commands",
    ):
        assert name in _all_functions(commands), f"missing command helper {name}"
    assert _assign_literal(commands, "_CMD_NAME_LIMIT") == 32
    assert _assign_literal(commands, "_DEFAULT_TELEGRAM_MENU_MAX_COMMANDS") == 60
    assert _assign_literal(commands, "_TELEGRAM_BOT_API_MAX_COMMANDS") == 100
    assert _regex_pattern(commands, "_TG_INVALID_CHARS") == r"[^a-z0-9_]"
    assert _regex_pattern(commands, "_TG_MULTI_UNDERSCORE") == r"_{2,}"
    assert len(_assign_literal(commands, "_TELEGRAM_MENU_PRIORITY")) > 0
    assert '"desc_limit=40"' in commands_src or 'desc_limit=40' in commands_src
    assert 'max(1, min(_TELEGRAM_BOT_API_MAX_COMMANDS, max_commands))' in commands_src

    # --- gateway invariants and field-name mirror (read, not duplicated) -------
    assert "One identity per inbound event, canonicalized FIRST" in _source(_GATEWAY_DOC)
    assert "Token locks." in _source(_GATEWAY_DOC)
    assert "Multiplex profile-scoped env reads MUST fail closed" in _source(_GATEWAY_DOC)
    assert "Never re-implement the reader in an" in _source(_GATEWAY_DOC)
    assert "Intake vs delivery adapter." in _source(_GATEWAY_DOC)
    assert "Platform adapters" in _source(_PLUGINS_DOC)
    assert 'if platform == "telegram" and thread_id:' in base_src
    assert 'if getattr(source, "chat_type", None) != "dm":' in base_src
    assert 'return getattr(event, "message_id", None) or getattr(event, "reply_to_message_id", None)' in base_src
    mirror = _source(_MIRROR)
    assert '"telegram",' in mirror
    assert "plugins.platforms.telegram.adapter:TelegramAdapter._normalize_chat_type" in mirror
    assert '&["chat_id", "outcome", "parse_mode", "text"]' in mirror
    # The mirror names these fields; our outbound/identity verdicts align with them.
    for field in ("chat_id", "parse_mode", "text", "message_id", "reply_to_message_id"):
        assert field in mirror, field

    return {
        "receipt_ttl_seconds": 86400,
        "seen_cap": 4096,
        "max_concurrent_updates": 32,
        "menu_max": 60,
        "bot_api_max": 100,
        "name_limit": 32,
        "command_desc_cap": 256,
        "menu_desc_cap": 40,
        "max_doc_bytes": 20 * 1024 * 1024,
        "self_hosted_max_doc_bytes": 2 * 1024 * 1024 * 1024,
    }


CONTRACT = _verify_python_contract()

# Python defaults pinned from the parsed sources.
DEFAULT_DEDUP_TTL_MS = CONTRACT["receipt_ttl_seconds"] * 1000
DEFAULT_SEEN_CAP = CONTRACT["seen_cap"]
DEFAULT_MENU_MAX_COMMANDS = CONTRACT["menu_max"]
BOT_API_MAX_COMMANDS = CONTRACT["bot_api_max"]
CMD_NAME_LIMIT = CONTRACT["name_limit"]
COMMAND_DESC_CAP = CONTRACT["command_desc_cap"]
MENU_DESC_CAP = CONTRACT["menu_desc_cap"]
DEFAULT_MAX_DOC_BYTES = CONTRACT["max_doc_bytes"]
SELF_HOSTED_MAX_DOC_BYTES = CONTRACT["self_hosted_max_doc_bytes"]
DEFAULT_UNAUTHORIZED_DM = "ignore"
MEDIA_KINDS = ("photo", "video", "video_note", "audio", "voice", "document", "sticker", "animation")
REFUSAL_REASONS = frozenset({
    "unbound_secondary", "unscoped_profile", "unknown_chat", "unserved_profile", "missing_sender",
    "bots_disabled", "bot_not_mentioned", "no_delivery_adapter", "wrong_bot", "authz_denied",
})

# --- fact / verdict field order (mirrored by the Rust structs) ---------------
FACT_KEYS = ("event", "command", "auth", "identity", "media", "dedup", "outbound")
EVENT_KEYS = (
    "kind", "update_id", "bot_id", "has_message", "has_sender", "sender_id_present",
    "chat_id_present", "callback_id_present", "inline_id_present", "chat_member_action",
    "is_service", "seen", "pending", "failed",
)
COMMAND_KEYS = (
    "raw_text", "bot_username", "leading_handles", "mentioned_usernames",
    "foreign_command_target", "entries", "menu_max",
)
ENTRY_KEYS = ("name", "description")
AUTH_KEYS = (
    "user_id", "chat_type", "allow_from", "group_allow_from", "allow_from_present",
    "group_allow_from_present", "env_allowed_users", "env_allow_all_users", "env_configured",
    "unauthorized_dm_behavior", "auth_check_decision", "is_bot", "allow_bots", "mentioned_bot",
    "multiplex_active", "scope_bound", "profile_bound", "is_secondary", "transport_profile",
    "route_profile", "served_profiles", "delivery_profile", "delivery_adapter_present", "chat_known",
)
IDENTITY_KEYS = (
    "raw_chat_type", "is_forum", "thread_id_raw", "is_topic_message", "reply_to_raw",
    "chat_id_raw", "message_id", "internal",
)
MEDIA_KEYS = ("kind", "file_size", "max_bytes", "has_file", "caption_present")
DEDUP_KEYS = (
    "key", "seen", "pending", "seen_at_ms", "now_ms", "ttl_ms", "order", "cap", "accepted",
    "completed", "failed",
)
OUTBOUND_KEYS = (
    "target_ref", "content", "thread_id", "reply_mode", "chunk_index", "reply_to",
    "markdown_requested", "entity_parse_ok", "html_template", "notifications_mode", "notify",
    "is_approval_prompt",
)

VERDICT_KEYS = (
    "routing", "command", "auth", "identity", "media", "dedup", "outbound", "decision", "reason",
    "no_wrong_bot_delivery", "prompt_cache_stable",
)
ROUTING_KEYS = ("kind", "action", "drop_reason", "synthetic_text", "message_type")
COMMAND_VERDICT_KEYS = (
    "text", "name", "is_command", "registered", "addressed_to_self", "excluded_by_address",
    "effective_type", "menu_commands", "hidden_count", "menu_max",
)
AUTH_VERDICT_KEYS = (
    "admitted", "reason", "chat_type", "delivery_profile", "effective_allow_bots",
)
IDENTITY_VERDICT_KEYS = (
    "chat_type", "thread_id", "reply_to_message_id", "chat_id", "chat_id_kind", "reply_anchor",
    "topic_signal",
)
MEDIA_VERDICT_KEYS = ("kind", "eligible", "reason")
DEDUP_VERDICT_KEYS = ("key", "duplicate", "reason", "receipt", "retained", "evicted")
OUTBOUND_VERDICT_KEYS = (
    "chat_id", "chat_id_kind", "thread_id", "reply_to_message_id", "parse_mode", "parse_reason",
    "disable_notification",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_telegram.rs
# --------------------------------------------------------------------------- #


def _normalize_chat_type(chat_type: str, is_forum: bool) -> str:
    normalized = (chat_type or "dm").strip().lower() or "dm"
    if normalized == "private":
        return "dm"
    if normalized == "supergroup":
        return "forum" if is_forum else "group"
    return normalized if normalized in {"group", "forum", "channel"} else "dm"


def _strip_handle(text: str, username: str) -> str:
    """Drop our ``@handle`` from trigger text (entity-free model of clean_bot_trigger_text)."""
    if not text or not username:
        return text
    handle = username.lower()
    out: list[str] = []
    i = 0
    while i < len(text):
        if text[i] == "@" and text[i + 1:i + 1 + len(handle)].lower() == handle:
            end = i + 1 + len(handle)
            if end == len(text) or not (text[end].isalnum() or text[end] == "_"):
                out.append(" ")
                i = end
                while i < len(text) and text[i] in " \t\n\r,:;-":
                    i += 1
                continue
        out.append(text[i])
        i += 1
    collapsed = " ".join("".join(out).split())
    return collapsed if collapsed else text


def _sanitize_name(raw: str) -> str:
    lowered = raw.lower().replace("-", "_")
    for ch in lowered:
        if ch.isalnum() and not ch.isascii():
            return ""
    kept = "".join(ch for ch in lowered if ch.isascii() and (ch.isalpha() or ch.isdigit()) or ch == "_")
    folded: list[str] = []
    for ch in kept:
        if ch == "_" and folded and folded[-1] == "_":
            continue
        folded.append(ch)
    return "".join(folded).strip("_")


def _truncate_desc(desc: str, limit: int) -> str:
    return desc if len(desc) <= limit else desc[:limit - 3] + "..."


def _clamp_entries(entries: list[tuple[str, str]], reserved: set[str]) -> list[tuple[str, str]]:
    used = set(reserved)
    result: list[tuple[str, str]] = []
    for name, desc in entries:
        if len(name) > CMD_NAME_LIMIT:
            candidate = name[:CMD_NAME_LIMIT]
            if candidate in used:
                prefix = name[:CMD_NAME_LIMIT - 1]
                for digit in "0123456789":
                    candidate = prefix + digit
                    if candidate not in used:
                        break
                else:
                    continue
            name = candidate
        if name in used:
            continue
        used.add(name)
        result.append((name, desc))
    return result


def _command_decision(facts: dict) -> dict:
    text = _strip_handle(facts["raw_text"], facts["bot_username"])
    is_command = text.startswith("/")
    name = ""
    if is_command:
        rest = text[1:].split()
        token = rest[0] if rest else ""
        if "@" in token:
            token = token.split("@", 1)[0]
        name = token.lower()
    clamped = _clamp_entries(
        [(clean, entry["description"]) for entry in facts["entries"]
         if (clean := _sanitize_name(entry["name"]))], set())
    menu_max = max(1, min(BOT_API_MAX_COMMANDS, facts["menu_max"]))
    desc_cap = min(MENU_DESC_CAP, COMMAND_DESC_CAP)
    menu_commands = [f"{n}:{_truncate_desc(desc, desc_cap)}" for n, desc in clamped[:menu_max]]
    hidden_count = max(0, len(clamped) - len(menu_commands))

    own = facts["bot_username"].lower()
    foreign = facts["foreign_command_target"].lower()
    leading = [handle.lower() for handle in facts["leading_handles"]]
    mentioned = [handle.lower() for handle in facts["mentioned_usernames"]]
    addressed = bool(own) and not foreign and (own in leading or own in mentioned)
    excluded = bool(foreign) or (bool(leading) and not addressed)
    registered = name in {entry[0] for entry in clamped}
    if not is_command:
        effective = "text"
    elif registered:
        effective = "command"
    else:
        effective = "unknown_command"
    return {
        "text": text, "name": name, "is_command": is_command, "registered": registered,
        "addressed_to_self": addressed, "excluded_by_address": excluded, "effective_type": effective,
        "menu_commands": menu_commands, "hidden_count": hidden_count, "menu_max": menu_max,
    }


def _routing_decision(facts: dict) -> dict:
    kind = facts["kind"]
    base = {"kind": "refuse", "action": "", "drop_reason": "", "synthetic_text": "", "message_type": ""}
    message_kinds = ("message", "edited_message", "channel_post")
    if kind in message_kinds:
        base["kind"] = "message"
        base["action"] = kind
        base["message_type"] = "text"
        if not facts["has_message"] or not facts["has_sender"] or not facts["sender_id_present"]:
            base["drop_reason"] = "malformed"
        elif not facts["chat_id_present"]:
            base["drop_reason"] = "missing_chat"
    elif kind == "callback_query":
        base["kind"] = "callback_query"
        base["message_type"] = "command"
        base["synthetic_text"] = "/callback"
        if not facts["callback_id_present"]:
            base["drop_reason"] = "missing_callback_id"
    elif kind == "inline_query":
        base["kind"] = "inline_query"
        base["message_type"] = "command"
        base["synthetic_text"] = "/inline"
        if not facts["inline_id_present"]:
            base["drop_reason"] = "missing_inline_id"
    elif kind in ("chat_member", "my_chat_member"):
        base["kind"] = "chat_member"
        base["message_type"] = "command"
        action = facts["chat_member_action"] or "update"
        base["action"] = action
        base["synthetic_text"] = "/member " + action
    elif kind == "message_reaction":
        base["kind"] = "reaction"
        base["message_type"] = "command"
        base["synthetic_text"] = "/reaction"
        if not facts["chat_id_present"]:
            base["drop_reason"] = "missing_ids"
    elif kind == "service_message":
        base["kind"] = "ignore"
        base["drop_reason"] = "ignored_event"
    else:
        base["drop_reason"] = "unknown_event"
    return base


def _auth_decision(facts: dict) -> dict:
    def refuse(reason: str, *, delivery: str, bots: str) -> dict:
        return {
            "admitted": False, "reason": reason, "chat_type": facts["chat_type"],
            "delivery_profile": delivery, "effective_allow_bots": bots,
        }

    chat_type = facts["chat_type"]
    is_group = chat_type in ("group", "forum", "channel")
    bots = facts["allow_bots"] if facts["allow_bots"] in ("none", "mentions", "all") else "none"
    delivery = facts["delivery_profile"] or facts["transport_profile"] or ""
    wrong_bot = bool(delivery) and bool(facts["transport_profile"]) and delivery != facts["transport_profile"]
    common = {"delivery": delivery, "bots": bots}

    if facts["is_secondary"] and facts["multiplex_active"] and not facts["profile_bound"]:
        return refuse("unbound_secondary", **common)
    if facts["multiplex_active"] and not facts["scope_bound"]:
        return refuse("unscoped_profile", **common)
    if not facts["chat_known"]:
        return refuse("unknown_chat", **common)
    if facts["route_profile"] and facts["route_profile"] not in facts["served_profiles"]:
        return refuse("unserved_profile", **common)
    if not facts["user_id"]:
        return refuse("missing_sender", **common)
    if facts["is_bot"] and bots == "none":
        return refuse("bots_disabled", **common)
    if facts["is_bot"] and bots == "mentions" and not facts["mentioned_bot"]:
        return refuse("bot_not_mentioned", **common)

    allow = set(facts["allow_from"])
    if is_group:
        allow |= set(facts["group_allow_from"])
    allow_present = facts["allow_from_present"] or (is_group and facts["group_allow_from_present"])
    if allow_present and (facts["user_id"] in allow or "*" in allow):
        admit_reason = "allowlist_grant"
    elif facts["env_allowed_users"] and facts["user_id"] in facts["env_allowed_users"]:
        admit_reason = "env_allowlist_grant"
    elif facts["env_allow_all_users"]:
        admit_reason = "env_allow_all"
    elif facts["auth_check_decision"] is True:
        admit_reason = "auth_check_grant"
    elif not allow_present and not facts["env_configured"]:
        admit_reason = "no_policy"
    elif not is_group and facts["unauthorized_dm_behavior"] in ("pair", "decline"):
        admit_reason = "pairing_pass"
    else:
        return refuse("authz_denied", **common)

    if not facts["delivery_adapter_present"]:
        return refuse("no_delivery_adapter", **common)
    if wrong_bot:
        return refuse("wrong_bot", **common)
    return {
        "admitted": True, "reason": admit_reason, "chat_type": chat_type,
        "delivery_profile": delivery, "effective_allow_bots": bots,
    }


def _identity_decision(facts: dict) -> dict:
    chat_type = _normalize_chat_type(facts["raw_chat_type"], facts["is_forum"])
    thread_raw = facts["thread_id_raw"]
    forum_signal = thread_raw is not None and (facts["is_topic_message"] or facts["is_forum"])
    thread_id = ""
    if thread_raw is not None and (
        (chat_type == "forum" and forum_signal) or (chat_type == "dm" and facts["is_topic_message"])
    ):
        thread_id = str(thread_raw)
    reply_to = ""
    raw = facts["reply_to_raw"]
    if isinstance(raw, bool):
        pass
    elif isinstance(raw, int):
        if raw > 0:
            reply_to = str(raw)
    elif raw and raw.strip().isascii() and raw.strip().isdigit() and int(raw.strip()) > 0:
        reply_to = str(int(raw.strip()))
    chat_raw = str(facts["chat_id_raw"]).strip()
    is_int = chat_raw.lstrip("-").isdigit() and chat_raw.lstrip("-").isascii()
    chat_id = str(int(chat_raw)) if is_int and chat_raw else chat_raw
    chat_kind = "numeric" if is_int else "username"
    if facts["internal"]:
        anchor = ""
    elif chat_type == "forum" and thread_id:
        anchor = ""
    else:
        anchor = reply_to or facts["message_id"] or ""
    return {
        "chat_type": chat_type, "thread_id": thread_id, "reply_to_message_id": reply_to,
        "chat_id": chat_id, "chat_id_kind": chat_kind, "reply_anchor": anchor,
        "topic_signal": bool(forum_signal),
    }


def _media_decision(facts: dict) -> dict:
    kind = facts["kind"]
    if not kind:
        return {"kind": "", "eligible": False, "reason": "none"}
    if kind not in MEDIA_KINDS:
        return {"kind": kind, "eligible": False, "reason": "unsupported"}
    if not facts["has_file"]:
        return {"kind": kind, "eligible": False, "reason": "missing_file"}
    if not (0 < facts["file_size"] <= facts["max_bytes"]):
        return {"kind": kind, "eligible": False, "reason": "oversized"}
    return {"kind": kind, "eligible": True, "reason": "eligible"}


def _dedup_decision(facts: dict) -> dict:
    key = facts["key"]
    duplicate = bool(facts["seen"] or facts["pending"])
    if not key:
        reason = "missing_id"
    elif duplicate:
        reason = "seen_or_pending"
    else:
        reason = "new"
    order = list(facts["order"])
    seen_at = facts["seen_at_ms"]
    if seen_at is not None and facts["now_ms"] - seen_at >= facts["ttl_ms"]:
        order = [entry for entry in order if entry != key]
    receipt = (bool(facts["accepted"]) or bool(facts["completed"])) and not facts["failed"]
    if receipt and key and key not in order:
        order.append(key)
    evicted: list[str] = []
    cap = max(0, facts["cap"])
    while len(order) > cap:
        evicted.append(order.pop(0))
    return {
        "key": key, "duplicate": duplicate, "reason": reason, "receipt": receipt,
        "retained": order, "evicted": evicted,
    }


def _outbound_decision(facts: dict) -> dict:
    ref = facts["target_ref"].strip()
    chat_raw = ref
    topic = facts["thread_id"]
    numeric = re.fullmatch(r"\s*(-?\d+)(?::(\d+))?\s*", ref)
    named = re.fullmatch(r"\s*(\d+):([^:\s][^:]*?)\s*", ref)
    username = re.fullmatch(r"@[A-Za-z0-9_]{4,32}", ref)
    if numeric:
        chat_raw = numeric.group(1)
        if numeric.group(2):
            topic = numeric.group(2)
        kind = "numeric"
    elif named:
        chat_raw = named.group(1)
        topic = named.group(2)
        kind = "named_dm_topic"
    elif username:
        chat_raw = ref
        kind = "username"
    else:
        kind = "username" if ref.startswith("@") else "numeric"
    chat_id = str(int(chat_raw)) if chat_raw.lstrip("-").isdigit() and chat_raw else chat_raw
    is_dm = chat_raw.lstrip("-").isdigit() and chat_raw and chat_id.isdigit() and int(chat_id) > 0
    reply_to = ""
    mode = facts["reply_mode"]
    if mode == "all":
        reply_to = str(facts["reply_to"])
    elif mode == "first" and facts["chunk_index"] == 0:
        reply_to = str(facts["reply_to"])
    elif mode != "off" and is_dm and topic and facts["reply_to"]:
        reply_to = str(facts["reply_to"])
    if facts["html_template"]:
        parse_mode, parse_reason = "HTML", "html_template"
    elif facts["markdown_requested"]:
        if facts["entity_parse_ok"]:
            parse_mode, parse_reason = "MarkdownV2", "markdown"
        else:
            parse_mode, parse_reason = "", "markdown_parse_fallback"
    else:
        parse_mode, parse_reason = "", "plain"
    disable_notification = (
        facts["notifications_mode"] == "important" and not facts["notify"] and not facts["is_approval_prompt"]
    )
    return {
        "chat_id": chat_id, "chat_id_kind": kind, "thread_id": str(topic) if topic else "",
        "reply_to_message_id": reply_to, "parse_mode": parse_mode, "parse_reason": parse_reason,
        "disable_notification": disable_notification,
    }


def mirror(facts: dict) -> dict:
    routing = _routing_decision(facts["event"])
    command = _command_decision(facts["command"])
    auth = _auth_decision(facts["auth"])
    identity = _identity_decision(facts["identity"])
    media = _media_decision(facts["media"])
    dedup = _dedup_decision(facts["dedup"])
    outbound = _outbound_decision(facts["outbound"])

    decision, reason = "refuse", ""
    if routing["kind"] == "ignore":
        decision, reason = "ignore", "ignored_event"
    elif routing["drop_reason"]:
        reason = routing["drop_reason"]
    elif not auth["admitted"]:
        reason = auth["reason"]
    elif routing["kind"] == "message" and dedup["duplicate"]:
        reason = "duplicate"
    elif routing["kind"] == "message" and command["excluded_by_address"]:
        reason = "wrong_bot_address"
    elif routing["kind"] == "message" and media["kind"] and not media["eligible"]:
        reason = "media_ineligible"
    elif routing["kind"] in (
        "message", "callback_query", "inline_query", "chat_member", "reaction",
    ):
        decision, reason = "accept", "accepted"
    else:
        reason = "unknown_event"

    return {
        "routing": routing, "command": command, "auth": auth, "identity": identity,
        "media": media, "dedup": dedup, "outbound": outbound, "decision": decision, "reason": reason,
        "no_wrong_bot_delivery": not (
            bool(auth["delivery_profile"])
            and bool(facts["auth"]["transport_profile"])
            and auth["delivery_profile"] != facts["auth"]["transport_profile"]
        ),
        "prompt_cache_stable": True,
    }


# --------------------------------------------------------------------------- #
# Fact builders
# --------------------------------------------------------------------------- #


def event(kind: str = "message", *, update_id: int = 1, bot_id: str = "bot1", has_message: bool = True,
          has_sender: bool = True, sender_id_present: bool = True, chat_id_present: bool = True,
          callback_id_present: bool = False, inline_id_present: bool = False,
          chat_member_action: str = "", is_service: bool = False, seen: bool = False,
          pending: bool = False, failed: bool = False) -> dict:
    return {
        "kind": kind, "update_id": update_id, "bot_id": bot_id, "has_message": has_message,
        "has_sender": has_sender, "sender_id_present": sender_id_present,
        "chat_id_present": chat_id_present, "callback_id_present": callback_id_present,
        "inline_id_present": inline_id_present, "chat_member_action": chat_member_action,
        "is_service": is_service, "seen": seen, "pending": pending, "failed": failed,
    }


def entry(name: str, description: str = "") -> dict:
    return {"name": name, "description": description}


def command(raw_text: str = "hello", *, bot_username: str = "hermes_bot", leading_handles: list[str] | None = None,
            mentioned_usernames: list[str] | None = None, foreign_command_target: str = "",
            entries: list[dict] | None = None, menu_max: int = DEFAULT_MENU_MAX_COMMANDS) -> dict:
    return {
        "raw_text": raw_text, "bot_username": bot_username,
        "leading_handles": list(leading_handles or []), "mentioned_usernames": list(mentioned_usernames or []),
        "foreign_command_target": foreign_command_target,
        "entries": list(entries if entries is not None else [entry("help", "Show help"), entry("new", "New session")]),
        "menu_max": menu_max,
    }


def auth(user_id: str = "42", *, chat_type: str = "dm", allow_from: list[str] | None = None,
         group_allow_from: list[str] | None = None, allow_from_present: bool = False,
         group_allow_from_present: bool = False, env_allowed_users: list[str] | None = None,
         env_allow_all_users: bool = False, env_configured: bool = False,
         unauthorized_dm_behavior: str = DEFAULT_UNAUTHORIZED_DM, auth_check_decision: bool | None = None,
         is_bot: bool = False, allow_bots: str = "none", mentioned_bot: bool = True,
         multiplex_active: bool = False, scope_bound: bool = True, profile_bound: bool = True,
         is_secondary: bool = False, transport_profile: str = "default", route_profile: str = "",
         served_profiles: list[str] | None = None, delivery_profile: str = "",
         delivery_adapter_present: bool = True, chat_known: bool = True) -> dict:
    return {
        "user_id": user_id, "chat_type": chat_type, "allow_from": list(allow_from or []),
        "group_allow_from": list(group_allow_from or []), "allow_from_present": allow_from_present,
        "group_allow_from_present": group_allow_from_present,
        "env_allowed_users": list(env_allowed_users or []), "env_allow_all_users": env_allow_all_users,
        "env_configured": env_configured, "unauthorized_dm_behavior": unauthorized_dm_behavior,
        "auth_check_decision": auth_check_decision, "is_bot": is_bot, "allow_bots": allow_bots,
        "mentioned_bot": mentioned_bot, "multiplex_active": multiplex_active,
        "scope_bound": scope_bound, "profile_bound": profile_bound, "is_secondary": is_secondary,
        "transport_profile": transport_profile, "route_profile": route_profile,
        "served_profiles": list(served_profiles if served_profiles is not None else ["default"]),
        "delivery_profile": delivery_profile, "delivery_adapter_present": delivery_adapter_present,
        "chat_known": chat_known,
    }


def identity(raw_chat_type: str = "private", *, is_forum: bool = False, thread_id_raw: int | None = None,
             is_topic_message: bool = False, reply_to_raw: str = "", chat_id_raw: str = "12345",
             message_id: str = "101", internal: bool = False) -> dict:
    return {
        "raw_chat_type": raw_chat_type, "is_forum": is_forum, "thread_id_raw": thread_id_raw,
        "is_topic_message": is_topic_message, "reply_to_raw": reply_to_raw,
        "chat_id_raw": chat_id_raw, "message_id": message_id, "internal": internal,
    }


def media(kind: str = "", *, file_size: int = 0, max_bytes: int = DEFAULT_MAX_DOC_BYTES,
          has_file: bool = True, caption_present: bool = False) -> dict:
    return {
        "kind": kind, "file_size": file_size, "max_bytes": max_bytes, "has_file": has_file,
        "caption_present": caption_present,
    }


def dedup(key: str = "bot1:1", *, seen: bool = False, pending: bool = False, seen_at_ms: int | None = None,
          now_ms: int = 1_000_000, ttl_ms: int = DEFAULT_DEDUP_TTL_MS, order: list[str] | None = None,
          cap: int = DEFAULT_SEEN_CAP, accepted: bool = True, completed: bool = False,
          failed: bool = False) -> dict:
    return {
        "key": key, "seen": seen, "pending": pending, "seen_at_ms": seen_at_ms, "now_ms": now_ms,
        "ttl_ms": ttl_ms, "order": list(order or []), "cap": cap, "accepted": accepted,
        "completed": completed, "failed": failed,
    }


def outbound(target_ref: str = "12345", *, content: str = "answer", thread_id: str = "",
             reply_mode: str = "first", chunk_index: int = 0, reply_to: str = "101",
             markdown_requested: bool = True, entity_parse_ok: bool = True, html_template: bool = False,
             notifications_mode: str = "important", notify: bool = False,
             is_approval_prompt: bool = False) -> dict:
    return {
        "target_ref": target_ref, "content": content, "thread_id": thread_id, "reply_mode": reply_mode,
        "chunk_index": chunk_index, "reply_to": reply_to, "markdown_requested": markdown_requested,
        "entity_parse_ok": entity_parse_ok, "html_template": html_template,
        "notifications_mode": notifications_mode, "notify": notify,
        "is_approval_prompt": is_approval_prompt,
    }


def facts(name: str, *, event_fact: dict | None = None, command_fact: dict | None = None,
          auth_fact: dict | None = None, identity_fact: dict | None = None,
          media_fact: dict | None = None, dedup_fact: dict | None = None,
          outbound_fact: dict | None = None) -> dict:
    result = {
        "event": event_fact if event_fact is not None else event(),
        "command": command_fact if command_fact is not None else command(),
        "auth": auth_fact if auth_fact is not None else auth(),
        "identity": identity_fact if identity_fact is not None else identity(),
        "media": media_fact if media_fact is not None else media(),
        "dedup": dedup_fact if dedup_fact is not None else dedup(),
        "outbound": outbound_fact if outbound_fact is not None else outbound(),
    }
    assert tuple(result) == FACT_KEYS, name
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, fact: dict) -> None:
        expected = mirror(fact)
        assert tuple(expected) == VERDICT_KEYS, name
        for key, keys in (
            ("routing", ROUTING_KEYS), ("command", COMMAND_VERDICT_KEYS), ("auth", AUTH_VERDICT_KEYS),
            ("identity", IDENTITY_VERDICT_KEYS), ("media", MEDIA_VERDICT_KEYS),
            ("dedup", DEDUP_VERDICT_KEYS), ("outbound", OUTBOUND_VERDICT_KEYS),
        ):
            assert tuple(expected[key]) == keys, (name, key)
        assert tuple(fact["event"]) == EVENT_KEYS, name
        assert tuple(fact["command"]) == COMMAND_KEYS, name
        assert tuple(fact["auth"]) == AUTH_KEYS, name
        assert tuple(fact["identity"]) == IDENTITY_KEYS, name
        assert tuple(fact["media"]) == MEDIA_KEYS, name
        assert tuple(fact["dedup"]) == DEDUP_KEYS, name
        assert tuple(fact["outbound"]) == OUTBOUND_KEYS, name
        for row in fact["command"]["entries"]:
            assert tuple(row) == ENTRY_KEYS, name
        recorded.append({"name": name, "input": fact, "expected": expected})

    # --- update/event routing --------------------------------------------------
    add("route_message", facts("route_message"))
    add("route_message_malformed", facts("route_message_malformed", event_fact=event(has_sender=False)))
    add("route_message_missing_chat", facts("route_message_missing_chat", event_fact=event(chat_id_present=False)))
    add("route_edited_message", facts("route_edited_message", event_fact=event("edited_message")))
    add("route_channel_post", facts(
        "route_channel_post",
        event_fact=event("channel_post"), auth_fact=auth(chat_type="channel"),
        identity_fact=identity("channel")))
    add("route_callback_query", facts(
        "route_callback_query", event_fact=event("callback_query", callback_id_present=True)))
    add("route_callback_missing_id", facts("route_callback_missing_id", event_fact=event("callback_query")))
    add("route_inline_query", facts(
        "route_inline_query", event_fact=event("inline_query", inline_id_present=True)))
    add("route_chat_member_join", facts(
        "route_chat_member_join", event_fact=event("chat_member", chat_member_action="joined")))
    add("route_chat_member_leave", facts(
        "route_chat_member_leave", event_fact=event("my_chat_member", chat_member_action="left")))
    add("route_reaction", facts("route_reaction", event_fact=event("message_reaction")))
    add("route_service_ignored", facts("route_service_ignored", event_fact=event("service_message", is_service=True)))
    add("route_unknown", facts("route_unknown", event_fact=event("something_else")))

    # --- command parsing / registered-command resolution -----------------------
    add("command_plain_text", facts("command_plain_text"))
    add("command_registered", facts(
        "command_registered", command_fact=command("/help please")))
    add("command_unknown", facts(
        "command_unknown", command_fact=command("/frobnicate now")))
    add("command_bot_suffix_stripped", facts(
        "command_bot_suffix_stripped", command_fact=command("/help@hermes_bot now", mentioned_usernames=["hermes_bot"])))
    add("command_foreign_target_excluded", facts(
        "command_foreign_target_excluded",
        command_fact=command("/status@other_bot now", foreign_command_target="other_bot")))
    add("command_leading_foreign_excluded", facts(
        "command_leading_foreign_excluded",
        command_fact=command("@other_bot do this", leading_handles=["other_bot"])))
    add("command_own_mention_wins", facts(
        "command_own_mention_wins",
        command_fact=command("@hermes_bot hello", leading_handles=["hermes_bot"], mentioned_usernames=["hermes_bot"])))
    add("command_trigger_cleanup", facts(
        "command_trigger_cleanup", command_fact=command("@hermes_bot, deploy now", mentioned_usernames=["hermes_bot"])))
    add("menu_sanitize_and_dedupe", facts(
        "menu_sanitize_and_dedupe",
        command_fact=command(entries=[entry("Help-Me", "Show help"), entry("help_me", "Duplicate"),
                                     entry("中文helper", "Dropped"), entry("new", "New session")])))
    add("menu_hidden_overflow", facts(
        "menu_hidden_overflow",
        command_fact=command(entries=[entry("help", "Show help"), entry("new", "New session"),
                                     entry("stop", "Stop"), entry("status", "Status")], menu_max=2)))
    add("menu_long_name_clamp", facts(
        "menu_long_name_clamp",
        command_fact=command(entries=[entry("a" * 40, "Long name"), entry("a" * 40, "Collision")])))
    add("menu_desc_truncate", facts(
        "menu_desc_truncate", command_fact=command(entries=[entry("help", "x" * 80)])))

    # --- allowlist / authz chain ----------------------------------------------
    add("auth_allow_from_grant", facts(
        "auth_allow_from_grant", auth_fact=auth(allow_from=["42"], allow_from_present=True)))
    add("auth_group_allow_from_grant", facts(
        "auth_group_allow_from_grant",
        auth_fact=auth(chat_type="group", group_allow_from=["42"], group_allow_from_present=True),
        identity_fact=identity("supergroup")))
    add("auth_env_allowlist_grant", facts(
        "auth_env_allowlist_grant", auth_fact=auth(env_allowed_users=["42"], env_configured=True)))
    add("auth_env_allow_all", facts(
        "auth_env_allow_all", auth_fact=auth(env_allow_all_users=True)))
    add("auth_no_policy_passes", facts("auth_no_policy_passes"))
    add("auth_dm_pairing_pass", facts(
        "auth_dm_pairing_pass",
        auth_fact=auth(auth_check_decision=False, unauthorized_dm_behavior="pair", env_configured=True)))
    add("auth_denied", facts(
        "auth_denied",
        auth_fact=auth(auth_check_decision=False, unauthorized_dm_behavior="ignore", env_configured=True)))
    add("auth_bots_disabled", facts(
        "auth_bots_disabled", auth_fact=auth(is_bot=True)))
    add("auth_bot_mentions_ok", facts(
        "auth_bot_mentions_ok", auth_fact=auth(is_bot=True, allow_bots="mentions")))
    add("auth_bot_not_mentioned", facts(
        "auth_bot_not_mentioned", auth_fact=auth(is_bot=True, allow_bots="mentions", mentioned_bot=False)))
    add("auth_unbound_secondary", facts(
        "auth_unbound_secondary",
        auth_fact=auth(is_secondary=True, multiplex_active=True, profile_bound=False)))
    add("auth_unscoped_multiplex", facts(
        "auth_unscoped_multiplex", auth_fact=auth(multiplex_active=True, scope_bound=False)))
    add("auth_unknown_chat", facts("auth_unknown_chat", auth_fact=auth(chat_known=False)))
    add("auth_unserved_route", facts(
        "auth_unserved_route", auth_fact=auth(route_profile="satellite", served_profiles=["default"])))
    add("auth_wrong_bot_delivery", facts(
        "auth_wrong_bot_delivery", auth_fact=auth(delivery_profile="satellite")))
    add("auth_no_delivery_adapter", facts(
        "auth_no_delivery_adapter", auth_fact=auth(delivery_adapter_present=False)))

    # --- chat type / thread / reply identity ----------------------------------
    add("identity_private_to_dm", facts("identity_private_to_dm"))
    add("identity_supergroup_to_group", facts(
        "identity_supergroup_to_group", identity_fact=identity("supergroup"), auth_fact=auth(chat_type="group")))
    add("identity_supergroup_forum", facts(
        "identity_supergroup_forum", identity_fact=identity("supergroup", is_forum=True),
        auth_fact=auth(chat_type="forum")))
    add("identity_forum_topic_thread", facts(
        "identity_forum_topic_thread",
        identity_fact=identity("supergroup", is_forum=True, thread_id_raw=777, is_topic_message=True,
                               reply_to_raw="55"), auth_fact=auth(chat_type="forum")))
    add("identity_group_reply_no_thread", facts(
        "identity_group_reply_no_thread",
        identity_fact=identity("supergroup", thread_id_raw=777, reply_to_raw="55"),
        auth_fact=auth(chat_type="group")))
    add("identity_dm_topic_thread", facts(
        "identity_dm_topic_thread",
        identity_fact=identity("private", thread_id_raw=9, is_topic_message=True, reply_to_raw="55")))
    add("identity_username_chat_id", facts(
        "identity_username_chat_id", identity_fact=identity(chat_id_raw=" @my_channel ")))
    add("identity_synthetic_no_anchor", facts(
        "identity_synthetic_no_anchor", identity_fact=identity(internal=True, reply_to_raw="55")))
    add("identity_invalid_reply_anchor", facts(
        "identity_invalid_reply_anchor", identity_fact=identity(reply_to_raw="agent:main:xyz")))
    add("identity_forum_no_reply_anchor", facts(
        "identity_forum_no_reply_anchor",
        identity_fact=identity("supergroup", is_forum=True, thread_id_raw=777, is_topic_message=True,
                               reply_to_raw="55"), auth_fact=auth(chat_type="forum")))

    # --- media type / size eligibility ----------------------------------------
    add("media_photo_ok", facts(
        "media_photo_ok", media_fact=media("photo", file_size=1024)))
    add("media_document_ok", facts(
        "media_document_ok", media_fact=media("document", file_size=1024)))
    add("media_voice_kind", facts(
        "media_voice_kind", media_fact=media("voice", file_size=4096)))
    add("media_oversized", facts(
        "media_oversized", media_fact=media("document", file_size=DEFAULT_MAX_DOC_BYTES + 1)))
    add("media_zero_size", facts(
        "media_zero_size", media_fact=media("video", file_size=0)))
    add("media_missing_file", facts(
        "media_missing_file", media_fact=media("photo", file_size=1024, has_file=False)))
    add("media_none", facts("media_none"))
    add("media_self_hosted_large", facts(
        "media_self_hosted_large",
        media_fact=media("video", file_size=100 * 1024 * 1024, max_bytes=SELF_HOSTED_MAX_DOC_BYTES)))

    # --- dedupe / idempotency --------------------------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_seen", facts("dedup_seen", event_fact=event(seen=True), dedup_fact=dedup(seen=True)))
    add("dedup_pending", facts("dedup_pending", event_fact=event(pending=True), dedup_fact=dedup(pending=True)))
    add("dedup_receipt_recorded", facts(
        "dedup_receipt_recorded", dedup_fact=dedup(completed=True, accepted=False)))
    add("dedup_failed_no_receipt", facts(
        "dedup_failed_no_receipt", dedup_fact=dedup(accepted=False, failed=True)))
    add("dedup_expired", facts(
        "dedup_expired", dedup_fact=dedup(seen_at_ms=100_000, now_ms=86_600_000, order=["bot1:1"])))
    add("dedup_eviction", facts(
        "dedup_eviction",
        dedup_fact=dedup(key="bot1:new", cap=2, order=["bot1:old", "bot1:mid"])))

    # --- outbound target / parse-mode -----------------------------------------
    add("outbound_numeric_target", facts("outbound_numeric_target"))
    add("outbound_username_target", facts(
        "outbound_username_target", outbound_fact=outbound(target_ref="@my_channel")))
    add("outbound_topic_target", facts(
        "outbound_topic_target", outbound_fact=outbound(target_ref="-100123:777")))
    add("outbound_named_dm_topic", facts(
        "outbound_named_dm_topic", outbound_fact=outbound(target_ref="12345:general")))
    add("outbound_parse_markdown", facts("outbound_parse_markdown"))
    add("outbound_parse_fallback", facts(
        "outbound_parse_fallback", outbound_fact=outbound(entity_parse_ok=False)))
    add("outbound_parse_html", facts(
        "outbound_parse_html", outbound_fact=outbound(html_template=True)))
    add("outbound_plain", facts(
        "outbound_plain", outbound_fact=outbound(markdown_requested=False)))
    add("outbound_reply_off", facts(
        "outbound_reply_off", outbound_fact=outbound(reply_mode="off")))
    add("outbound_reply_first_later_chunk", facts(
        "outbound_reply_first_later_chunk", outbound_fact=outbound(chunk_index=1)))
    add("outbound_reply_all", facts(
        "outbound_reply_all", outbound_fact=outbound(reply_mode="all", chunk_index=3)))
    add("outbound_notify_important", facts(
        "outbound_notify_important", outbound_fact=outbound(notify=True)))
    add("outbound_approval_prompt", facts(
        "outbound_approval_prompt", outbound_fact=outbound(is_approval_prompt=True)))

    assert len({case["name"] for case in recorded}) == len(recorded)
    return recorded


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": (
            "Pure decisions only: PTB objects, bot tokens, network, clock, filesystem, secrets, "
            "env reads and process state are injected facts; no live adapter or client is touched."
        ),
        "source": (
            "plugins/platforms/telegram/adapter.py + update_admission.py + telegram_addressing.py + "
            "telegram_entities.py + telegram_ids.py + telegram_media_budget.py + "
            "hermes_cli/commands_platforms.py + gateway/platforms/base.py + gateway/AGENTS.md"
        ),
        "defaults": {
            "dedup_ttl_ms": DEFAULT_DEDUP_TTL_MS,
            "seen_cap": DEFAULT_SEEN_CAP,
            "menu_max_commands": DEFAULT_MENU_MAX_COMMANDS,
            "bot_api_max_commands": BOT_API_MAX_COMMANDS,
            "command_name_limit": CMD_NAME_LIMIT,
            "command_desc_cap": COMMAND_DESC_CAP,
            "menu_desc_cap": MENU_DESC_CAP,
            "max_doc_bytes": DEFAULT_MAX_DOC_BYTES,
            "self_hosted_max_doc_bytes": SELF_HOSTED_MAX_DOC_BYTES,
            "unauthorized_dm_behavior": DEFAULT_UNAUTHORIZED_DM,
            "media_kinds": list(MEDIA_KINDS),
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
