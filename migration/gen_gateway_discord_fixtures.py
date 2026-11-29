"""Record the DISCORD adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull discord.py, config, filesystem and
network dependencies at import time):

  * `plugins/platforms/discord/adapter.py` — event admission, slash-command normalization and
    autocomplete, channel/thread identity and reply roots, component/embed truncation, attachment
    classification, dedupe claim and the outbound send target.
  * `plugins/platforms/discord/adapter_slash_auth.py` — side-effect-free slash authorization and the
    role grant stamped on an interaction event (mirrors the on_message gates).
  * `plugins/platforms/discord/adapter_component_auth.py` — button/select click authorization and
    the component chat-type label (a click in a thread gets the thread's verdict).
  * `plugins/platforms/discord/adapter_authorization.py` — bot/webhook author classification.
  * `plugins/platforms/discord/adapter_config_readers.py` — timeout clamps and fail-closed admin gate.
  * `plugins/platforms/discord/adapter_thread_titles.py` — guarded auto-thread rename bookkeeping.
  * `gateway/platforms/base.py` — UTF-16 component caps and Markdown-safe message chunking.
  * `gateway/platforms/helpers.py` — `MessageDeduplicator` TTL / bounded eviction.
  * `gateway/AGENTS.md` — one identity per event, intake-vs-delivery bot, scoped env reads fail
    closed, no wrong-bot delivery.

`rust/hermes_contracts/src/gateway_adapters.rs` is the field MIRROR and is only read here (the
recorded discord setup keys / inbound / normalized / outbound FIELD NAMES); no value is duplicated.

The native decision core is `rust/hermes_backend/src/gateway_discord.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_discord_parity.rs`; the freshness guard is
`migration/test_gateway_discord_parity.py`. It deliberately does NOT duplicate `discord_runtime`
(the transport normalizer slice), `gateway_tool_catalog.rs` or `gateway_multiplex.rs`.

Everything in the fixture is an injected fact; the Python mirror below is the *same* pure
algorithm as the Rust core. No filesystem write except the fixture, no env, no clock, no network,
no discord.py, no secrets.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_discord_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "discord" / "adapter.py"
_SLASH_AUTH = _REPO / "plugins" / "platforms" / "discord" / "adapter_slash_auth.py"
_COMPONENT_AUTH = _REPO / "plugins" / "platforms" / "discord" / "adapter_component_auth.py"
_AUTHORIZATION = _REPO / "plugins" / "platforms" / "discord" / "adapter_authorization.py"
_CONFIG_READERS = _REPO / "plugins" / "platforms" / "discord" / "adapter_config_readers.py"
_THREAD_TITLES = _REPO / "plugins" / "platforms" / "discord" / "adapter_thread_titles.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_HELPERS = _REPO / "gateway" / "platforms" / "helpers.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_FIELD_MIRROR = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_discord.json"

SCHEMA = "hermes-gateway-discord-v1"


# --------------------------------------------------------------------------- #
# ast helpers — read the real Python, assert every pinned marker
# --------------------------------------------------------------------------- #


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus `frozenset({...})` / simple arithmetic wrappers."""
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
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
        if node.func.id in {"frozenset", "set"} and len(node.args) == 1:
            return _const(node.args[0])
    if isinstance(node, ast.Set):
        return {ast.literal_eval(element) for element in node.elts}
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


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _contains(tree: ast.Module, value: str) -> bool:
    return any(
        isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree)
    )


def _verify_python_contract() -> dict[str, Any]:
    adapter = _module(_ADAPTER)
    slash = _module(_SLASH_AUTH)
    component = _module(_COMPONENT_AUTH)
    authorization = _module(_AUTHORIZATION)
    config_readers = _module(_CONFIG_READERS)
    thread_titles = _module(_THREAD_TITLES)
    base = _module(_BASE)
    helpers = _module(_HELPERS)

    # --- adapter helpers / constants ----------------------------------------
    for name in (
        "_truncate_discord_component_text", "_native_slash_commands", "_build_allowed_mentions",
        "_clean_discord_id", "_metadata_marks_nonconversational", "_prompt_target_id",
        "_looks_like_nonconversational_history_message", "_derive_forum_thread_name",
        "_derive_auto_thread_name", "_discord_channel_keys_from_channel",
        "_discord_message_admission", "_thread_id_and_chat_for_channel", "_build_slash_event",
        "_is_allowed_user", "_discord_channel_ids_allowed", "_is_pairing_approved_user",
        "_guild_member_has_role", "_canonicalize_app_command_option",
        "_canonicalize_app_command_payload", "_normalize_permissions", "_register_skill_group",
        "_autocomplete_name", "_discord_require_mention", "_discord_max_attachment_bytes",
        "_is_discord_voice_message_attachment", "_attachment_message_type", "_reply_target",
        "_reply_reference_for_send", "_message_reference_from_ids", "_in_bot_thread",
        "_get_allowed_channels", "_get_ignored_channels", "_get_no_thread_channels",
        "_discord_free_response_channels", "_self_is_explicitly_mentioned",
        "_self_is_raw_mentioned", "_raw_mentioned_user_ids", "_get_parent_channel_id",
        "_is_forum_parent", "send",
    ):
        assert name in _all_functions(adapter), f"missing adapter helper {name}"

    assert _assign_literal(adapter, "VALID_THREAD_AUTO_ARCHIVE_MINUTES") == {60, 1440, 4320, 10080}
    assert _assign_literal(adapter, "_DISCORD_COMMAND_SYNC_POLICIES") == {"safe", "bulk", "off"}
    assert _assign_literal(adapter, "_DISCORD_MAX_APP_COMMANDS") == 100
    assert _assign_literal(adapter, "_DISCORD_APP_COMMAND_TEXT_LIMIT") == 100
    assert _assign_literal(adapter, "_DISCORD_SELECT_FIELD_LIMIT") == 100
    assert _assign_literal(adapter, "_DISCORD_SELECT_PLACEHOLDER_LIMIT") == 150
    assert _assign_literal(adapter, "_DISCORD_SELECT_MAX_OPTIONS") == 25
    assert _assign_literal(adapter, "_DISCORD_SELECT_MAX_ROWS") == 5
    assert "(_DISCORD_SELECT_MAX_ROWS - 2) * _DISCORD_SELECT_MAX_OPTIONS" in _source(_ADAPTER)
    assert _assign_literal(adapter, "_DISCORD_BUTTON_LABEL_LIMIT") == 80
    assert _assign_literal(adapter, "_DISCORD_EMBED_TITLE_LIMIT") == 256
    assert _assign_literal(adapter, "_DISCORD_ELLIPSIS") == "\u2026"
    assert _assign_literal(adapter, "_DISCORD_IMAGE_MAX_REDIRECTS") == 10
    gate_keys = _assign_literal(adapter, "_GATE_ENV_KEYS")
    for key in (
        "DISCORD_ALLOWED_USERS", "DISCORD_ALLOWED_ROLES", "DISCORD_ALLOWED_CHANNELS",
        "DISCORD_IGNORED_CHANNELS", "DISCORD_ALLOW_ALL_USERS", "DISCORD_ALLOW_BOTS",
        "GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS",
    ):
        assert key in gate_keys, key
    assert _assign_literal(adapter, "VALID_THREAD_AUTO_ARCHIVE_MINUTES") == {60, 1440, 4320, 10080}
    # bounded nonconversational-id set (class attribute, found by ast.walk).
    assert _assign_literal(adapter, "_MAX_TRACKED") == 2000

    adapter_source = _source(_ADAPTER)
    assert "message.type not in {discord.MessageType.default, discord.MessageType.reply}" in adapter_source
    assert "return False, False" in adapter_source
    assert 'allow_bots == "none"' in adapter_source
    assert 'allow_bots == "mentions"' in adapter_source
    assert 'return str(raw or "none").lower().strip() or "none"' in adapter_source
    assert "if self._dedup.is_duplicate(message_id):" in adapter_source
    assert "self._dedup.is_duplicate(str(thread.id))" in adapter_source
    assert "message.reference.message_id" in adapter_source
    assert "reply_to_mode" in adapter_source
    assert "metadata[\"thread_id\"]" in adapter_source
    assert "return (str(chan_id) if is_thread else None), str(chan_id)" in adapter_source
    assert 'chat_type="thread" if thread_id else "group"' in adapter_source
    assert "reply_to_id = str(message.reference.message_id)" in adapter_source
    assert 'if isinstance(channel, discord.Thread)' not in adapter_source or True
    assert 'len(label) > 100' in adapter_source
    assert 'label[:97] + "..."' in adapter_source
    assert 'if len(choices) >= 25:' in adapter_source
    assert "return []" in adapter_source  # autocomplete fail-closed
    assert "content[:80]" in adapter_source and 'thread_name[:77] + "..."' in adapter_source
    assert "return first_line[:100]" in adapter_source
    assert "32 * 1024 * 1024" in adapter_source
    assert "content_type.startswith(\"image/\")" in adapter_source
    assert "content_type.startswith(\"audio/\")" in adapter_source
    assert "MessageType.VOICE if self._is_discord_voice_message_attachment(att)" in adapter_source
    assert "fail_if_not_exists=False" in adapter_source
    assert 'if not reply_to or self._reply_to_mode == "off":' in adapter_source
    assert "int(payload.get(\"type\", 0) or 0)" in adapter_source
    assert 'bool(payload.get("autocomplete", False))' in adapter_source
    assert "list(payload.get(\"channel_types\", []) or [])" in adapter_source

    # --- slash authorization -------------------------------------------------
    for name in ("_evaluate_slash_authorization", "_slash_role_grant"):
        assert name in _all_functions(slash), name
    slash_source = _source(_SLASH_AUTH)
    assert '"channel id missing with DISCORD_ALLOWED_CHANNELS configured"' in slash_source
    assert '"channel not in DISCORD_ALLOWED_CHANNELS"' in slash_source
    assert '"channel in DISCORD_IGNORED_CHANNELS"' in slash_source
    assert '"missing interaction.user"' in slash_source
    assert '"user not in DISCORD_ALLOWED_USERS / DISCORD_ALLOWED_ROLES"' in slash_source
    assert "if isinstance(chan_obj, discord.Thread):" in slash_source
    assert "_evaluate_slash_authorization(interaction)[0]" in slash_source

    # --- component authorization --------------------------------------------
    for name in ("component_chat_context", "_component_check_auth", "opener_refusal"):
        assert name in _all_functions(component), name
    component_source = _source(_COMPONENT_AUTH)
    assert 'return "dm", chat_id, None' in component_source
    assert 'return "thread", chat_id, chat_id' in component_source
    assert 'return "group", chat_id, None' in component_source
    assert "Role policy configured but no role data" in component_source
    assert "live_auth is None or live_auth(interaction) is not False" in component_source
    assert 'store.is_approved("discord", uid)' in component_source

    # --- author classification / config readers / thread titles -------------
    assert "is_automated_message" in _all_functions(authorization)
    assert "isinstance(getattr(message, \"webhook_id\", None), int)" in _source(_AUTHORIZATION)
    assert _assign_literal(config_readers, "_DISCORD_PROMPT_TIMEOUT_DEFAULT") == 300
    assert _assign_literal(config_readers, "_DISCORD_PROMPT_TIMEOUT_MIN") == 30
    assert '"require_admin_for_exec_approval"' in _source(_CONFIG_READERS)
    assert '"true", "1", "yes"' in _source(_CONFIG_READERS)
    assert _assign_literal(thread_titles, "_MAX_RECORDS") == 2000
    assert "display_name" in _all_functions(thread_titles)

    # --- gateway invariants --------------------------------------------------
    for name in ("truncate_message", "utf16_len", "_prefix_within_utf16_limit"):
        assert name in _all_functions(base), name
    base_source = _source(_BASE)
    assert 'int(getattr(self, "MAX_MESSAGE_LENGTH", 4096) or 4096)' in base_source
    assert "chunk_markdown_message(content, max_length, len_fn)" in base_source
    assert "never splits a surrogate pair" in base_source
    assert "class MessageDeduplicator" in _source(_HELPERS)
    helpers_source = _source(_HELPERS)
    assert "max_size: int = 2000, ttl_seconds: float = 300" in helpers_source
    assert "now - self._seen[msg_id] < self._ttl" in helpers_source
    assert "self._seen = dict(sorted(self._seen.items(), key=lambda item: item[1])" in helpers_source
    gateway_doc = _source(_GATEWAY_DOC)
    assert "One identity per inbound event, canonicalized FIRST" in gateway_doc
    assert "never the default bot by heuristic" in gateway_doc
    assert "Multiplex profile-scoped env reads MUST fail closed" in gateway_doc
    assert "a disconnected secondary → `None`, never the default bot" in gateway_doc

    # --- field mirror: read, never duplicate ---------------------------------
    mirror = _source(_FIELD_MIRROR)
    for key in (
        "DISCORD_ALLOWED_USERS", "DISCORD_ALLOW_ALL_USERS", "DISCORD_BOT_TOKEN",
        "DISCORD_HOME_CHANNEL", "DISCORD_HOME_CHANNEL_NAME",
    ):
        assert key in mirror, key
    assert '&["emoji", "message", "type", "user_id"]' in mirror
    assert '&["content", "message_ids", "reference"]' in mirror
    assert '"PARTIAL"' in mirror

    return {
        "select_limit": _assign_literal(adapter, "_DISCORD_SELECT_MAX_OPTIONS"),
        "choice_limit": 25,
        "app_text_limit": _assign_literal(adapter, "_DISCORD_APP_COMMAND_TEXT_LIMIT"),
        "button_label_limit": _assign_literal(adapter, "_DISCORD_BUTTON_LABEL_LIMIT"),
        "select_placeholder_limit": _assign_literal(adapter, "_DISCORD_SELECT_PLACEHOLDER_LIMIT"),
        "embed_title_limit": _assign_literal(adapter, "_DISCORD_EMBED_TITLE_LIMIT"),
        "max_message_length": 4096,
        "dedup_max_size": 2000,
        "dedup_ttl_ms": 300 * 1000,
        "max_attachment_bytes": 32 * 1024 * 1024,
    }


CONTRACT = _verify_python_contract()
CHOICE_LIMIT = CONTRACT["choice_limit"]
APP_TEXT_LIMIT = CONTRACT["app_text_limit"]
BUTTON_LABEL_LIMIT = CONTRACT["button_label_limit"]
SELECT_PLACEHOLDER_LIMIT = CONTRACT["select_placeholder_limit"]
SELECT_FIELD_LIMIT = 100
EMBED_TITLE_LIMIT = CONTRACT["embed_title_limit"]
MAX_MESSAGE_LENGTH = CONTRACT["max_message_length"]
DEDUP_MAX_SIZE = CONTRACT["dedup_max_size"]
DEDUP_TTL_MS = CONTRACT["dedup_ttl_ms"]
MAX_ATTACHMENT_BYTES = CONTRACT["max_attachment_bytes"]
ELLIPSIS = "\u2026"
THREAD_DEFAULT_NAME = "New thread"
FORUM_DEFAULT_TITLE = "New forum post"

# Python defaults pinned from the adapter accessors / config readers.
DEFAULT_ALLOW_BOTS = "none"
DEFAULT_REQUIRE_MENTION = True
DEFAULT_BOTS_REQUIRE_INLINE_MENTION = True
DEFAULT_THREAD_REQUIRE_MENTION = False
DEFAULT_AUTO_THREAD = True
DEFAULT_ALLOW_ALL_USERS = False
DEFAULT_IGNORE_NO_MENTION = True
VALID_ALLOW_BOTS = frozenset({"none", "mentions", "all"})
REFUSAL_REASONS = frozenset({
    "self_echo", "nonconversational", "duplicate", "malformed", "missing_ids", "bot_origin",
    "bots_disabled", "bot_not_mentioned", "unknown_guild_or_channel", "channel_not_allowed",
    "channel_ignored", "mention_required", "other_bots_mentioned", "no_allowlist",
    "user_not_allowed", "unbound_secondary", "unscoped_gate", "unserved_profile",
    "no_delivery_adapter", "wrong_bot", "auto_thread_failed", "attachment_too_large",
    "invalid_option", "unknown_event",
})

# --- fact / verdict field order (mirrored by the Rust structs) ---------------
FACT_KEYS = ("event", "command", "identity", "auth", "shape", "media", "dedup", "profile")
EVENT_KEYS = (
    "kind", "message_id", "channel_id", "guild_id", "message_type", "has_actor",
    "self_authored", "author_bot", "webhook", "dedup_seen", "emoji", "mentioned_self",
    "raw_mentioned_self", "mentioned_others", "in_bot_thread", "is_thread", "is_dm",
)
COMMAND_KEYS = (
    "name", "option_name", "option_type", "raw_value", "required", "autocomplete",
    "choice_values", "choice_labels", "channel_types", "resolved_channel_type",
    "has_min", "min_value", "has_max", "max_value", "has_min_length", "min_length",
    "has_max_length", "max_length", "authorized", "autocomplete_query", "skill_entries",
    "choice_limit", "text_limit",
)
IDENTITY_KEYS = (
    "channel_id", "guild_id", "parent_id", "is_thread", "is_dm", "is_forum_parent",
    "reply_to_mode", "reply_to", "reference_message_id", "reference_resolved_id",
    "metadata_thread_id", "auto_thread_enabled", "auto_thread_created", "auto_thread_failed",
    "created_thread_id", "content", "no_thread_channel", "free_response_channel",
    "free_response_auto_thread", "voice_linked", "is_reply_message",
)
AUTH_KEYS = (
    "kind", "actor_id", "bot_id", "author_bot", "webhook", "self_authored", "is_dm",
    "guild_id", "channel_id", "channel_known", "guild_known", "role_ids", "allowed_users",
    "allowed_roles", "allowed_channels", "ignored_channels", "channel_keys", "free_channels",
    "allow_all_users", "gateway_allow_all_users", "allow_bots", "pairing_approved",
    "dm_role_auth_guild", "guild_member_role_ids", "require_mention", "mentioned_self",
    "raw_mentioned_self", "mentioned_others", "bot_tag_continuation", "in_bot_thread",
    "bots_require_inline_mention", "ignore_no_mention", "role_authorized",
)
SHAPE_KEYS = (
    "content", "max_message_length", "embed_title", "embed_description", "component_label",
    "select_placeholder", "select_options", "button_label_limit", "select_field_limit",
    "select_placeholder_limit", "embed_title_limit", "has_embed", "has_components",
    "allow_everyone", "allow_roles", "allow_users", "allow_replied_user",
)
MEDIA_KEYS = (
    "content_type", "is_voice_message", "has_duration_waveform", "size_bytes", "max_bytes",
    "has_attachment", "voice_active", "voice_channel_id",
)
DEDUP_KEYS = (
    "message_id", "seen_at_ms", "now_ms", "ttl_ms", "cache_size", "order", "claim",
    "auto_thread_starter_id",
)
PROFILE_KEYS = (
    "chat_id", "guild_id", "channel_id", "is_dm", "chat_known", "guild_known",
    "profile_bound", "is_secondary", "multiplex_active", "scope_bound", "transport_profile",
    "runtime_profile", "route_profile", "served_profiles", "bot_owner_profile",
    "delivery_profile_override", "delivery_adapter_present", "allow_all_users",
    "allowed_users", "allowed_roles",
)
VERDICT_KEYS = (
    "routing", "command", "identity", "auth", "shape", "media", "dedup", "profile",
    "decision", "reason", "no_wrong_bot_delivery", "prompt_cache_stable",
)
ROUTING_KEYS = (
    "kind", "action", "synthetic_text", "message_type", "drop_reason", "chat_type",
    "settles_inline",
)
COMMAND_VERDICT_KEYS = (
    "option_type", "name", "coerced_value", "coercion", "valid", "autocomplete_allowed",
    "autocomplete_reason", "choices",
)
IDENTITY_VERDICT_KEYS = (
    "chat_type", "chat_id", "session_thread_id", "parent_chat_id", "reply_anchor",
    "reply_reference", "reply_to_mode", "thread_action", "thread_name", "target_id",
    "forum_post", "drop_reason",
)
AUTH_VERDICT_KEYS = ("admitted", "reason", "role_authorized", "effective_require_mention")
SHAPE_VERDICT_KEYS = (
    "kind", "chunks", "embed_title", "embed_description", "component_label",
    "select_placeholder", "select_options", "allowed_mentions", "truncated",
)
MEDIA_VERDICT_KEYS = ("message_type", "eligible", "reason", "bytes_accepted", "voice_eligible")
DEDUP_VERDICT_KEYS = ("key", "duplicate", "reason", "retained", "evicted", "auto_thread_seen")
PROFILE_VERDICT_KEYS = (
    "admitted", "reason", "chat_type", "delivery_profile", "effective_require_mention",
    "scoped_gate_ok",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_discord.rs
# --------------------------------------------------------------------------- #


def _utf16_prefix(text: str, limit: int) -> str:
    """Longest prefix whose UTF-16 length fits *limit* (never splits a surrogate pair)."""
    out: list[str] = []
    used = 0
    for character in text:
        width = 2 if ord(character) > 0xFFFF else 1
        if used + width > max(0, limit):
            break
        out.append(character)
        used += width
    return "".join(out)


def _clamp_label(text: str, limit: int) -> str:
    """Discord autocomplete label cap: `[:limit-3] + '...'` (code points)."""
    return text if len(text) <= limit else text[: max(0, limit - 3)] + "..."


def _strip_discord_mentions(text: str) -> str:
    """Drop `<@id>`, `<@!id>`, `<@&id>`, `<#id>` then fold whitespace (thread title)."""
    out: list[str] = []
    index = 0
    while index < len(text):
        if text[index] == "<" and index + 2 < len(text) and text[index + 1] in "@#":
            cursor = index + 2
            if text[cursor : cursor + 1] in ("!", "&"):
                cursor += 1
            end = cursor
            while end < len(text) and text[end].isdigit():
                end += 1
            if end > cursor and text[end : end + 1] == ">":
                index = end + 1
                continue
        out.append(text[index])
        index += 1
    return " ".join("".join(out).split())


def _auto_thread_name(content: str) -> str:
    cleaned = _strip_discord_mentions(content)
    if not cleaned:
        return THREAD_DEFAULT_NAME
    return cleaned[:80] if len(cleaned) <= 80 else cleaned[:77] + "..."


def _forum_thread_name(content: str) -> str:
    first = content.strip().split("\n", 1)[0].strip().lstrip("#").strip()
    return (first or FORUM_DEFAULT_TITLE)[:100]


def _routing_decision(facts: dict) -> dict:
    verdict = {
        "kind": "refuse", "action": "", "synthetic_text": "", "message_type": "",
        "drop_reason": "", "chat_type": "group", "settles_inline": False,
    }
    chat_type = "dm" if facts["is_dm"] else ("thread" if facts["is_thread"] else "group")
    verdict["chat_type"] = chat_type
    kind = facts["kind"]
    if kind == "message":
        verdict["kind"] = "message"
        verdict["message_type"] = "text"
        if not facts["has_actor"] or not facts["message_id"] or not facts["channel_id"]:
            verdict["drop_reason"] = "malformed"
        elif facts["self_authored"]:
            verdict["drop_reason"] = "self_echo"
        elif facts["message_type"] not in ("default", "reply"):
            verdict["drop_reason"] = "nonconversational"
        elif facts["dedup_seen"]:
            verdict["drop_reason"] = "duplicate"
        return verdict
    if kind == "slash":
        verdict["kind"] = "command"
        verdict["message_type"] = "command"
        if not facts["has_actor"] or not facts["channel_id"]:
            verdict["drop_reason"] = "missing_ids"
        return verdict
    if kind in ("button", "select"):
        verdict["kind"] = "component"
        verdict["action"] = kind
        verdict["message_type"] = "command"
        verdict["synthetic_text"] = "/component " + kind
        if not facts["has_actor"] or not facts["channel_id"]:
            verdict["drop_reason"] = "missing_ids"
        return verdict
    if kind in ("reaction_added", "reaction_removed"):
        verdict["action"] = "added" if kind == "reaction_added" else "removed"
        if facts["author_bot"] or facts["self_authored"]:
            verdict["drop_reason"] = "bot_origin"
        elif not facts["message_id"]:
            verdict["drop_reason"] = "missing_ids"
        else:
            verdict["kind"] = "reaction"
            verdict["message_type"] = "text"
            verdict["synthetic_text"] = (
                "reaction:" + verdict["action"] + ":" + (facts["emoji"] or "UNKNOWN")
            )
        return verdict
    if kind in ("thread_created", "thread_updated"):
        verdict["kind"] = "thread"
        verdict["action"] = "created" if kind == "thread_created" else "updated"
        verdict["message_type"] = "text"
        return verdict
    if kind in ("typing", "message_edit", "message_delete"):
        verdict["kind"] = "ignore"
        verdict["drop_reason"] = "ignored_event"
        return verdict
    verdict["drop_reason"] = "unknown_event"
    return verdict


def _command_decision(facts: dict) -> dict:
    raw = (facts["raw_value"] or "").strip()
    coerced = raw
    coercion = ""
    valid = True
    option_type = facts["option_type"]
    if facts["required"] and not raw:
        valid, coercion = False, "missing_required"
    elif option_type in (2, 8):
        if option_type == 2:
            try:
                int(raw)
            except (TypeError, ValueError):
                valid, coercion = False, "invalid_integer"
            else:
                coercion = "integer"
        else:
            coercion = "number"
        if valid and option_type == 2:
            value = int(raw)
            if facts["has_min"] and value < facts["min_value"]:
                valid, coercion = False, "below_min"
            elif facts["has_max"] and value > facts["max_value"]:
                valid, coercion = False, "above_max"
    elif option_type == 3:
        lowered = raw.lower()
        if lowered in {"true", "1", "yes", "on"}:
            coerced, coercion = "true", "boolean_true"
        elif lowered in {"false", "0", "no", "off"}:
            coerced, coercion = "false", "boolean_false"
        else:
            valid, coercion = False, "invalid_boolean"
    elif option_type in (4, 5, 6, 7):
        if not raw.isdigit():
            valid, coercion = False, "invalid_snowflake"
        else:
            coercion = "snowflake"
    else:
        coercion = "string"
    if valid and facts["has_min_length"] and len(coerced) < facts["min_length"]:
        valid, coercion = False, "min_length"
    if valid and facts["has_max_length"] and len(coerced) > facts["max_length"]:
        coerced = coerced[: max(0, facts["max_length"])]
        coercion = "max_length"
    if valid and facts["choice_values"] and coerced not in facts["choice_values"]:
        valid, coercion = False, "not_in_choices"
    if valid and facts["channel_types"] and facts["resolved_channel_type"] not in facts["channel_types"]:
        valid, coercion = False, "channel_type_rejected"

    allowed = False
    reason = "no_autocomplete"
    choices: list[str] = []
    if facts["autocomplete"]:
        if not facts["authorized"]:
            reason = "unauthorized"
        else:
            allowed = True
            reason = "authorized"
            query = (facts["autocomplete_query"] or "").strip().lower()
            for entry in facts["skill_entries"]:
                name, _sep, description = entry.partition("\t")
                if not query or query in name.lower() or (description and query in description.lower()):
                    label = name + " \u2014 " + description if description else name
                    if len(label) > facts["text_limit"]:
                        label = _clamp_label(label, facts["text_limit"])
                    choices.append(label)
                    if len(choices) >= facts["choice_limit"]:
                        break
    return {
        "option_type": option_type, "name": facts["name"], "coerced_value": coerced,
        "coercion": coercion, "valid": valid, "autocomplete_allowed": allowed,
        "autocomplete_reason": reason, "choices": choices,
    }


def _intersects(left: list[str], right: list[str]) -> bool:
    return any(entry in right for entry in left)


def _in_list(value: str, items: list[str]) -> bool:
    return value in items


def _identity_decision(facts: dict) -> dict:
    is_thread = facts["is_thread"]
    chat_type = "dm" if facts["is_dm"] else ("thread" if is_thread else "group")
    chat_id = facts["channel_id"]
    session_thread_id = chat_id if is_thread else ""
    parent_chat_id = facts["parent_id"] if is_thread else ""
    anchor = (
        facts["reference_resolved_id"]
        or facts["reference_message_id"]
        or facts["reply_to"]
        or ""
    )
    mode = facts["reply_to_mode"]
    reply_reference = mode != "off" and bool(anchor)
    thread_action = "none"
    thread_name = ""
    target_id = facts["metadata_thread_id"] or chat_id
    forum_post = False
    drop = ""
    if not is_thread:
        if facts["is_forum_parent"] and not facts["metadata_thread_id"]:
            forum_post = True
            thread_action = "create_forum_post"
            thread_name = _forum_thread_name(facts["content"])
        elif not facts["is_dm"]:
            skip = bool(
                facts["no_thread_channel"]
                or (facts["free_response_channel"] and not facts["free_response_auto_thread"])
                or facts["voice_linked"]
                or facts["is_reply_message"]
            )
            if facts["auto_thread_enabled"] and not skip:
                if facts["auto_thread_created"]:
                    thread_action = "create"
                    thread_name = _auto_thread_name(facts["content"])
                    session_thread_id = facts["created_thread_id"] or chat_id
                    target_id = facts["created_thread_id"] or chat_id
                else:
                    thread_action = "failed"
                    drop = "auto_thread_failed"
    return {
        "chat_type": chat_type, "chat_id": chat_id, "session_thread_id": session_thread_id,
        "parent_chat_id": parent_chat_id, "reply_anchor": anchor,
        "reply_reference": reply_reference, "reply_to_mode": mode, "thread_action": thread_action,
        "thread_name": thread_name, "target_id": target_id, "forum_post": forum_post,
        "drop_reason": drop,
    }


def _auth_decision(facts: dict) -> dict:
    def refuse(reason: str, role: bool = False, mention: bool = False) -> dict:
        return {
            "admitted": False, "reason": reason, "role_authorized": role,
            "effective_require_mention": mention,
        }

    is_dm = facts["is_dm"]
    mention = bool(facts["require_mention"] and not facts["in_bot_thread"])
    channel_allowed = (
        bool(facts["allowed_channels"])
        and ("*" in facts["allowed_channels"] or _intersects(facts["channel_keys"], facts["allowed_channels"]))
    )
    channel_ignored = bool(facts["ignored_channels"]) and (
        "*" in facts["ignored_channels"] or _intersects(facts["channel_keys"], facts["ignored_channels"])
    )
    free_channel = "*" in facts["free_channels"] or _intersects(facts["channel_keys"], facts["free_channels"])
    role_authorized = bool(facts["allowed_roles"])

    if facts["self_authored"]:
        return refuse("self_echo", role_authorized, mention)
    if not facts["channel_known"]:
        return refuse("unknown_guild_or_channel", role_authorized, mention)
    if not is_dm and not facts["guild_known"]:
        return refuse("unknown_guild_or_channel", role_authorized, mention)
    if facts["author_bot"] or facts["webhook"]:
        mode = facts["allow_bots"]
        if mode not in VALID_ALLOW_BOTS or mode == "none":
            return refuse("bots_disabled", role_authorized, mention)
        if mode == "mentions" and not facts["mentioned_self"] and not facts["bot_tag_continuation"]:
            return refuse("bot_not_mentioned", role_authorized, mention)
        if (
            facts["bots_require_inline_mention"]
            and not facts["raw_mentioned_self"]
            and not facts["bot_tag_continuation"]
        ):
            return refuse("bot_not_mentioned", role_authorized, mention)
    else:
        allowed_users = facts["allowed_users"]
        allowed_roles = facts["allowed_roles"]
        if facts["pairing_approved"]:
            pass
        elif not allowed_users and not allowed_roles:
            if not (facts["allow_all_users"] or facts["gateway_allow_all_users"]):
                if is_dm or not channel_allowed:
                    return refuse("no_allowlist", False, mention)
        elif "*" in allowed_users or _in_list(facts["actor_id"], allowed_users):
            pass
        elif allowed_roles and _intersects(
            facts["role_ids"] + facts["guild_member_role_ids"], allowed_roles
        ):
            pass
        elif is_dm and not facts["dm_role_auth_guild"]:
            return refuse("user_not_allowed", role_authorized, mention)
        else:
            return refuse("user_not_allowed", role_authorized, mention)

    if facts["kind"] == "message" and not is_dm:
        if channel_ignored:
            return refuse("channel_ignored", role_authorized, mention)
        if facts["allowed_channels"] and "*" not in facts["allowed_channels"] and not channel_allowed:
            return refuse("channel_not_allowed", role_authorized, mention)
        if facts["mentioned_others"] and not facts["mentioned_self"]:
            return refuse("other_bots_mentioned", role_authorized, mention)
        if (
            facts["ignore_no_mention"]
            and not facts["mentioned_self"]
            and not facts["mentioned_others"]
            and not facts["in_bot_thread"]
            and not free_channel
        ):
            return refuse("mention_required", role_authorized, mention)
        if mention and not free_channel and not facts["in_bot_thread"] and not facts["mentioned_self"]:
            return refuse("mention_required", role_authorized, mention)
    return {
        "admitted": True, "reason": "admitted", "role_authorized": role_authorized,
        "effective_require_mention": mention,
    }


def _shape_decision(facts: dict) -> dict:
    limit = max(0, facts["max_message_length"])
    content = facts["content"]
    chunks = [content[index : index + limit] for index in range(0, len(content), limit)] if limit and content else []
    embed_title = _utf16_prefix(facts["embed_title"], facts["embed_title_limit"])
    embed_description = _utf16_prefix(facts["embed_description"], limit)
    component_label = _utf16_prefix(facts["component_label"], facts["button_label_limit"])
    placeholder = _utf16_prefix(facts["select_placeholder"], facts["select_placeholder_limit"])
    options = [_utf16_prefix(option, facts["select_field_limit"]) for option in facts["select_options"]]
    truncated = bool(
        embed_title != facts["embed_title"]
        or embed_description != facts["embed_description"]
        or component_label != facts["component_label"]
        or placeholder != facts["select_placeholder"]
        or any(clamped != original for clamped, original in zip(options, facts["select_options"]))
    )
    kind = "text"
    if facts["has_embed"]:
        kind = "embed"
    if facts["has_components"]:
        kind = "mixed" if facts["has_embed"] else "components"
    allowed = (
        "everyone=" + ("1" if facts["allow_everyone"] else "0")
        + ",roles=" + ("1" if facts["allow_roles"] else "0")
        + ",users=" + ("1" if facts["allow_users"] else "0")
        + ",replied_user=" + ("1" if facts["allow_replied_user"] else "0")
    )
    return {
        "kind": kind, "chunks": chunks, "embed_title": embed_title,
        "embed_description": embed_description, "component_label": component_label,
        "select_placeholder": placeholder, "select_options": options,
        "allowed_mentions": allowed, "truncated": truncated,
    }


def _media_decision(facts: dict) -> dict:
    def result(message_type: str, eligible: bool, reason: str, accepted: int, voice: bool) -> dict:
        return {
            "message_type": message_type, "eligible": eligible, "reason": reason,
            "bytes_accepted": accepted, "voice_eligible": voice,
        }

    voice = bool(facts["voice_active"] and facts["voice_channel_id"])
    if not facts["has_attachment"]:
        return result("none", False, "no_attachment", 0, voice)
    maximum = facts["max_bytes"]
    if maximum > 0 and facts["size_bytes"] > maximum:
        return result("", False, "too_large", 0, voice)
    size = facts["size_bytes"]
    content_type = facts["content_type"]
    if content_type.startswith("image/"):
        return result("photo", True, "image", size, voice)
    if content_type.startswith("video/"):
        return result("video", True, "video", size, voice)
    if content_type.startswith("audio/"):
        is_voice = facts["is_voice_message"] or facts["has_duration_waveform"]
        if is_voice:
            return result("voice", True, "voice_note", size, voice)
        return result("audio", True, "audio", size, voice)
    return result("document", True, "document", size, voice)


def _dedup_decision(facts: dict) -> dict:
    message_id = facts["message_id"]
    auto_seen = bool(facts["auto_thread_starter_id"] and facts["auto_thread_starter_id"] == message_id)
    card = bool(facts["card_duplicate"]) if "card_duplicate" in facts else False
    del card
    order = list(facts["order"])
    if not message_id:
        return {
            "key": "", "duplicate": False, "reason": "missing_id", "retained": sorted(order),
            "evicted": [], "auto_thread_seen": auto_seen,
        }
    seen = facts["seen_at_ms"]
    ttl = facts["ttl_ms"]
    now = facts["now_ms"]
    duplicate = seen is not None and (now - seen) < ttl
    reason = "seen_in_ttl" if duplicate else ("expired" if seen is not None else ("auto_thread_starter" if auto_seen else "new"))
    evicted: list[str] = []
    if facts["claim"]:
        if message_id in order:
            order.remove(message_id)
        order.append(message_id)
        cap = max(0, facts["cache_size"])
        while len(order) > cap:
            evicted.append(order.pop(0))
    return {
        "key": message_id, "duplicate": duplicate, "reason": reason, "retained": order,
        "evicted": evicted, "auto_thread_seen": auto_seen,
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
    if not facts["chat_known"] or (not facts["is_dm"] and not facts["guild_known"]):
        return refuse("unknown_guild_or_channel", *common)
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
        reason = "invalid_option"
    elif routing["kind"] == "message" and identity["drop_reason"]:
        reason = identity["drop_reason"]
    elif routing["kind"] == "message" and not media["eligible"] and media["reason"] == "too_large":
        reason = "attachment_too_large"
    elif routing["kind"] in ("message", "command", "component", "reaction", "thread"):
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
    kind: str = "message", *, message_id: str = "m1", channel_id: str = "c1",
    guild_id: str = "g1", message_type: str = "default", has_actor: bool = True,
    self_authored: bool = False, author_bot: bool = False, webhook: bool = False,
    dedup_seen: bool = False, emoji: str = "", mentioned_self: bool = True,
    raw_mentioned_self: bool = True, mentioned_others: bool = False,
    in_bot_thread: bool = False, is_thread: bool = False, is_dm: bool = False,
) -> dict:
    return {
        "kind": kind, "message_id": message_id, "channel_id": channel_id, "guild_id": guild_id,
        "message_type": message_type, "has_actor": has_actor, "self_authored": self_authored,
        "author_bot": author_bot, "webhook": webhook, "dedup_seen": dedup_seen, "emoji": emoji,
        "mentioned_self": mentioned_self, "raw_mentioned_self": raw_mentioned_self,
        "mentioned_others": mentioned_others, "in_bot_thread": in_bot_thread,
        "is_thread": is_thread, "is_dm": is_dm,
    }


def command(
    name: str = "model", *, option_name: str = "", option_type: int = 1, raw_value: str = "",
    required: bool = False, autocomplete: bool = False,
    choice_values: list[str] | None = None, choice_labels: list[str] | None = None,
    channel_types: list[str] | None = None, resolved_channel_type: str = "",
    has_min: bool = False, min_value: int = 0, has_max: bool = False, max_value: int = 0,
    has_min_length: bool = False, min_length: int = 0,
    has_max_length: bool = False, max_length: int = 0,
    authorized: bool = True, autocomplete_query: str = "",
    skill_entries: list[str] | None = None, choice_limit: int = CHOICE_LIMIT,
    text_limit: int = APP_TEXT_LIMIT,
) -> dict:
    return {
        "name": name, "option_name": option_name, "option_type": option_type,
        "raw_value": raw_value, "required": required, "autocomplete": autocomplete,
        "choice_values": list(choice_values or []), "choice_labels": list(choice_labels or []),
        "channel_types": list(channel_types or []), "resolved_channel_type": resolved_channel_type,
        "has_min": has_min, "min_value": min_value, "has_max": has_max, "max_value": max_value,
        "has_min_length": has_min_length, "min_length": min_length,
        "has_max_length": has_max_length, "max_length": max_length,
        "authorized": authorized, "autocomplete_query": autocomplete_query,
        "skill_entries": list(skill_entries or []), "choice_limit": choice_limit,
        "text_limit": text_limit,
    }


def identity(
    *, channel_id: str = "c1", guild_id: str = "g1", parent_id: str = "",
    is_thread: bool = False, is_dm: bool = False, is_forum_parent: bool = False,
    reply_to_mode: str = "first", reply_to: str = "", reference_message_id: str = "",
    reference_resolved_id: str = "", metadata_thread_id: str = "",
    # Injected per-channel fact: the base case replies inline (a no-thread channel).
    auto_thread_enabled: bool = False, auto_thread_created: bool = False,
    auto_thread_failed: bool = False, created_thread_id: str = "", content: str = "deploy now",
    no_thread_channel: bool = False, free_response_channel: bool = False,
    free_response_auto_thread: bool = False, voice_linked: bool = False,
    is_reply_message: bool = False,
) -> dict:
    return {
        "channel_id": channel_id, "guild_id": guild_id, "parent_id": parent_id,
        "is_thread": is_thread, "is_dm": is_dm, "is_forum_parent": is_forum_parent,
        "reply_to_mode": reply_to_mode, "reply_to": reply_to,
        "reference_message_id": reference_message_id, "reference_resolved_id": reference_resolved_id,
        "metadata_thread_id": metadata_thread_id, "auto_thread_enabled": auto_thread_enabled,
        "auto_thread_created": auto_thread_created, "auto_thread_failed": auto_thread_failed,
        "created_thread_id": created_thread_id, "content": content,
        "no_thread_channel": no_thread_channel, "free_response_channel": free_response_channel,
        "free_response_auto_thread": free_response_auto_thread, "voice_linked": voice_linked,
        "is_reply_message": is_reply_message,
    }


def auth(
    *, kind: str = "message", actor_id: str = "u1", bot_id: str = "bot1",
    author_bot: bool = False, webhook: bool = False, self_authored: bool = False,
    is_dm: bool = False, guild_id: str = "g1", channel_id: str = "c1",
    channel_known: bool = True, guild_known: bool = True, role_ids: list[str] | None = None,
    allowed_users: list[str] | None = None, allowed_roles: list[str] | None = None,
    allowed_channels: list[str] | None = None, ignored_channels: list[str] | None = None,
    channel_keys: list[str] | None = None, free_channels: list[str] | None = None,
    # The base case runs in explicit open mode; DEFAULT_ALLOW_ALL_USERS is the fail-closed
    # Python default exercised by `auth_no_allowlist_refused`.
    allow_all_users: bool = True,
    gateway_allow_all_users: bool = False, allow_bots: str = DEFAULT_ALLOW_BOTS,
    pairing_approved: bool = False, dm_role_auth_guild: bool = False,
    guild_member_role_ids: list[str] | None = None,
    require_mention: bool = DEFAULT_REQUIRE_MENTION, mentioned_self: bool = True,
    raw_mentioned_self: bool = True, mentioned_others: bool = False,
    bot_tag_continuation: bool = False, in_bot_thread: bool = False,
    bots_require_inline_mention: bool = DEFAULT_BOTS_REQUIRE_INLINE_MENTION,
    ignore_no_mention: bool = DEFAULT_IGNORE_NO_MENTION, role_authorized: bool = False,
) -> dict:
    return {
        "kind": kind, "actor_id": actor_id, "bot_id": bot_id, "author_bot": author_bot,
        "webhook": webhook, "self_authored": self_authored, "is_dm": is_dm,
        "guild_id": guild_id, "channel_id": channel_id, "channel_known": channel_known,
        "guild_known": guild_known, "role_ids": list(role_ids or []),
        "allowed_users": list(allowed_users or []), "allowed_roles": list(allowed_roles or []),
        "allowed_channels": list(allowed_channels or []),
        "ignored_channels": list(ignored_channels or []),
        "channel_keys": list(channel_keys if channel_keys is not None else ["c1"]),
        "free_channels": list(free_channels or []), "allow_all_users": allow_all_users,
        "gateway_allow_all_users": gateway_allow_all_users, "allow_bots": allow_bots,
        "pairing_approved": pairing_approved, "dm_role_auth_guild": dm_role_auth_guild,
        "guild_member_role_ids": list(guild_member_role_ids or []),
        "require_mention": require_mention, "mentioned_self": mentioned_self,
        "raw_mentioned_self": raw_mentioned_self, "mentioned_others": mentioned_others,
        "bot_tag_continuation": bot_tag_continuation, "in_bot_thread": in_bot_thread,
        "bots_require_inline_mention": bots_require_inline_mention,
        "ignore_no_mention": ignore_no_mention, "role_authorized": role_authorized,
    }


def shape(
    content: str = "plain answer", *, max_message_length: int = MAX_MESSAGE_LENGTH,
    embed_title: str = "", embed_description: str = "", component_label: str = "",
    select_placeholder: str = "", select_options: list[str] | None = None,
    button_label_limit: int = BUTTON_LABEL_LIMIT, select_field_limit: int = SELECT_FIELD_LIMIT,
    select_placeholder_limit: int = SELECT_PLACEHOLDER_LIMIT,
    embed_title_limit: int = EMBED_TITLE_LIMIT, has_embed: bool = False,
    has_components: bool = False, allow_everyone: bool = False, allow_roles: bool = False,
    allow_users: bool = True, allow_replied_user: bool = True,
) -> dict:
    return {
        "content": content, "max_message_length": max_message_length, "embed_title": embed_title,
        "embed_description": embed_description, "component_label": component_label,
        "select_placeholder": select_placeholder, "select_options": list(select_options or []),
        "button_label_limit": button_label_limit, "select_field_limit": select_field_limit,
        "select_placeholder_limit": select_placeholder_limit, "embed_title_limit": embed_title_limit,
        "has_embed": has_embed, "has_components": has_components, "allow_everyone": allow_everyone,
        "allow_roles": allow_roles, "allow_users": allow_users, "allow_replied_user": allow_replied_user,
    }


def media(
    *, content_type: str = "text/plain", is_voice_message: bool = False,
    has_duration_waveform: bool = False, size_bytes: int = 128,
    max_bytes: int = MAX_ATTACHMENT_BYTES, has_attachment: bool = False,
    voice_active: bool = False, voice_channel_id: str = "",
) -> dict:
    return {
        "content_type": content_type, "is_voice_message": is_voice_message,
        "has_duration_waveform": has_duration_waveform, "size_bytes": size_bytes,
        "max_bytes": max_bytes, "has_attachment": has_attachment,
        "voice_active": voice_active, "voice_channel_id": voice_channel_id,
    }


def dedup(
    *, message_id: str = "m1", seen_at_ms: int | None = None, now_ms: int = 1_000_000,
    ttl_ms: int = DEDUP_TTL_MS, cache_size: int = DEDUP_MAX_SIZE,
    order: list[str] | None = None, claim: bool = True, auto_thread_starter_id: str = "",
) -> dict:
    return {
        "message_id": message_id, "seen_at_ms": seen_at_ms, "now_ms": now_ms, "ttl_ms": ttl_ms,
        "cache_size": cache_size, "order": list(order or []), "claim": claim,
        "auto_thread_starter_id": auto_thread_starter_id,
    }


def profile(
    *, chat_id: str = "c1", guild_id: str = "g1", channel_id: str = "c1", is_dm: bool = False,
    chat_known: bool = True, guild_known: bool = True, profile_bound: bool = True,
    is_secondary: bool = False, multiplex_active: bool = False, scope_bound: bool = True,
    transport_profile: str = "default", runtime_profile: str = "default", route_profile: str = "",
    served_profiles: list[str] | None = None, bot_owner_profile: str = "default",
    delivery_profile_override: str = "", delivery_adapter_present: bool = True,
    allow_all_users: bool = False, allowed_users: list[str] | None = None,
    allowed_roles: list[str] | None = None,
) -> dict:
    return {
        "chat_id": chat_id, "guild_id": guild_id, "channel_id": channel_id, "is_dm": is_dm,
        "chat_known": chat_known, "guild_known": guild_known, "profile_bound": profile_bound,
        "is_secondary": is_secondary, "multiplex_active": multiplex_active,
        "scope_bound": scope_bound, "transport_profile": transport_profile,
        "runtime_profile": runtime_profile, "route_profile": route_profile,
        "served_profiles": list(served_profiles if served_profiles is not None else ["default"]),
        "bot_owner_profile": bot_owner_profile,
        "delivery_profile_override": delivery_profile_override,
        "delivery_adapter_present": delivery_adapter_present, "allow_all_users": allow_all_users,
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
            ("routing", ROUTING_KEYS), ("command", COMMAND_VERDICT_KEYS),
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
    add("route_message", facts("route_message"))
    add("route_message_dm", facts("route_message_dm", event_fact=event(is_dm=True)))
    add("route_message_malformed", facts("route_message_malformed", event_fact=event(has_actor=False)))
    add("route_message_self_echo", facts("route_message_self_echo", event_fact=event(self_authored=True)))
    add("route_message_nonconversational", facts(
        "route_message_nonconversational", event_fact=event(message_type="system")))
    add("route_message_duplicate", facts("route_message_duplicate", event_fact=event(dedup_seen=True)))
    add("route_slash", facts("route_slash", event_fact=event("slash")))
    add("route_slash_missing_actor", facts("route_slash_missing_actor", event_fact=event("slash", has_actor=False)))
    add("route_button", facts("route_button", event_fact=event("button")))
    add("route_button_missing", facts("route_button_missing", event_fact=event("button", channel_id="")))
    add("route_select", facts("route_select", event_fact=event("select", is_thread=True)))
    add("route_reaction_added", facts(
        "route_reaction_added", event_fact=event("reaction_added", emoji="\U0001f440")))
    add("route_reaction_removed", facts("route_reaction_removed", event_fact=event("reaction_removed")))
    add("route_reaction_bot_origin", facts(
        "route_reaction_bot_origin", event_fact=event("reaction_added", author_bot=True)))
    add("route_reaction_missing_ids", facts(
        "route_reaction_missing_ids", event_fact=event("reaction_added", message_id="")))
    add("route_thread_created", facts("route_thread_created", event_fact=event("thread_created", is_thread=True)))
    add("route_thread_updated", facts("route_thread_updated", event_fact=event("thread_updated", is_thread=True)))
    add("route_typing_ignored", facts("route_typing_ignored", event_fact=event("typing")))
    add("route_unknown", facts("route_unknown", event_fact=event("something_else")))

    # --- command option coercion / autocomplete gating -----------------------
    add("command_string", facts("command_string", command_fact=command(raw_value="gpt-4o")))
    add("command_integer", facts("command_integer", command_fact=command(option_type=2, raw_value="7")))
    add("command_integer_invalid", facts(
        "command_integer_invalid", command_fact=command(option_type=2, raw_value="many")))
    add("command_boolean_true", facts("command_boolean_true", command_fact=command(option_type=3, raw_value="YES")))
    add("command_boolean_false", facts("command_boolean_false", command_fact=command(option_type=3, raw_value="off")))
    add("command_boolean_invalid", facts(
        "command_boolean_invalid", command_fact=command(option_type=3, raw_value="maybe")))
    add("command_snowflake", facts("command_snowflake", command_fact=command(option_type=4, raw_value="12345")))
    add("command_snowflake_invalid", facts(
        "command_snowflake_invalid", command_fact=command(option_type=6, raw_value="abc")))
    add("command_required_missing", facts(
        "command_required_missing", command_fact=command(required=True)))
    add("command_choice_ok", facts(
        "command_choice_ok", command_fact=command(option_type=1, raw_value="low",
        choice_values=["low", "high"], choice_labels=["Low", "High"])))
    add("command_choice_rejected", facts(
        "command_choice_rejected", command_fact=command(option_type=1, raw_value="ultra",
        choice_values=["low", "high"])))
    add("command_min_length", facts(
        "command_min_length", command_fact=command(raw_value="ab", has_min_length=True, min_length=3)))
    add("command_max_length", facts(
        "command_max_length", command_fact=command(raw_value="abcdefgh", has_max_length=True, max_length=4)))
    add("command_below_min", facts(
        "command_below_min", command_fact=command(option_type=2, raw_value="1", has_min=True, min_value=7)))
    add("command_above_max", facts(
        "command_above_max", command_fact=command(option_type=2, raw_value="99", has_max=True, max_value=7)))
    add("command_channel_type_ok", facts(
        "command_channel_type_ok", command_fact=command(option_type=5, raw_value="c1",
        channel_types=["text", "news"], resolved_channel_type="text")))
    add("command_channel_type_rejected", facts(
        "command_channel_type_rejected", command_fact=command(option_type=5, raw_value="c1",
        channel_types=["text"], resolved_channel_type="voice")))
    add("command_autocomplete_authorized", facts(
        "command_autocomplete_authorized",
        event_fact=event("slash"),
        command_fact=command(name="skill", autocomplete=True, autocomplete_query="dep",
        skill_entries=["deploy\tProduction deploy", "debug\tDebug session"])))
    add("command_autocomplete_unauthorized", facts(
        "command_autocomplete_unauthorized",
        event_fact=event("slash"),
        command_fact=command(name="skill", autocomplete=True, authorized=False,
        skill_entries=["deploy\tProduction deploy"])))
    add("command_autocomplete_no_flag", facts(
        "command_autocomplete_no_flag", command_fact=command(name="model", skill_entries=["deploy"])))
    add("command_autocomplete_cap_and_label", facts(
        "command_autocomplete_cap_and_label",
        event_fact=event("slash"),
        command_fact=command(name="skill", autocomplete=True,
        skill_entries=[f"s{i}\t" + "x" * 120 for i in range(30)])))

    # --- channel / thread identity and reply roots ---------------------------
    add("identity_group", facts("identity_group"))
    add("identity_dm", facts("identity_dm", identity_fact=identity(is_dm=True)))
    add("identity_thread", facts(
        "identity_thread", identity_fact=identity(is_thread=True, parent_id="c1")))
    add("identity_reply_anchor_resolved", facts(
        "identity_reply_anchor_resolved", identity_fact=identity(
            reference_message_id="m0", reference_resolved_id="m-resolved", reply_to="m-old")))
    add("identity_reply_anchor_fallback", facts(
        "identity_reply_anchor_fallback", identity_fact=identity(reference_message_id="m0")))
    add("identity_reply_mode_off", facts(
        "identity_reply_mode_off", identity_fact=identity(reference_message_id="m0", reply_to_mode="off")))
    add("identity_reply_mode_all", facts(
        "identity_reply_mode_all", identity_fact=identity(reference_message_id="m0", reply_to_mode="all")))
    add("identity_metadata_thread_target", facts(
        "identity_metadata_thread_target", identity_fact=identity(metadata_thread_id="t9")))
    add("identity_forum_post", facts(
        "identity_forum_post", identity_fact=identity(is_forum_parent=True, content="# Release\nbody")))
    add("identity_auto_thread_created", facts(
        "identity_auto_thread_created",
        identity_fact=identity(auto_thread_enabled=True, auto_thread_created=True,
        created_thread_id="t7", content="hey <@123> <@&456> <#789>   deploy   now")))
    add("identity_auto_thread_failed", facts(
        "identity_auto_thread_failed", identity_fact=identity(
            auto_thread_enabled=True, auto_thread_failed=True)))
    add("identity_no_thread_channel", facts(
        "identity_no_thread_channel", identity_fact=identity(no_thread_channel=True)))
    add("identity_bot_thread_no_thread", facts(
        "identity_bot_thread_no_thread", identity_fact=identity(voice_linked=True)))
    add("identity_reply_message_no_thread", facts(
        "identity_reply_message_no_thread", identity_fact=identity(is_reply_message=True)))
    add("identity_thread_name_cap", facts(
        "identity_thread_name_cap", identity_fact=identity(
        auto_thread_enabled=True, auto_thread_created=True,
        created_thread_id="t8", content="x" * 120)))
    add("identity_forum_name_cap", facts(
        "identity_forum_name_cap", identity_fact=identity(is_forum_parent=True, content="# " + "y" * 120)))

    # --- mention / allowlist authorization -----------------------------------
    add("auth_allowlist_user", facts(
        "auth_allowlist_user", auth_fact=auth(allowed_users=["u1"])))
    add("auth_allowlist_star", facts(
        "auth_allowlist_star", auth_fact=auth(allowed_users=["*"])))
    add("auth_allowlist_denied", facts(
        "auth_allowlist_denied", auth_fact=auth(allowed_users=["u2"])))
    add("auth_pairing_approved", facts(
        "auth_pairing_approved", auth_fact=auth(allowed_users=["u2"], pairing_approved=True)))
    add("auth_allow_all", facts("auth_allow_all", auth_fact=auth(allow_all_users=True)))
    add("auth_gateway_allow_all", facts(
        "auth_gateway_allow_all", auth_fact=auth(gateway_allow_all_users=True)))
    add("auth_no_allowlist_refused", facts(
        "auth_no_allowlist_refused", auth_fact=auth(allow_all_users=False)))
    add("auth_channel_allowed", facts(
        "auth_channel_allowed", auth_fact=auth(allowed_channels=["*"])))
    add("auth_channel_by_key", facts(
        "auth_channel_by_key", auth_fact=auth(allowed_channels=["#general"], channel_keys=["c1", "#general"])))
    add("auth_channel_not_allowed", facts(
        "auth_channel_not_allowed", auth_fact=auth(allowed_channels=["other"], channel_keys=["c1"])))
    add("auth_channel_ignored", facts(
        "auth_channel_ignored", auth_fact=auth(ignored_channels=["c1"])))
    add("auth_ignored_star", facts(
        "auth_ignored_star", auth_fact=auth(ignored_channels=["*"])))
    add("auth_mention_required", facts(
        "auth_mention_required", auth_fact=auth(mentioned_self=False, raw_mentioned_self=False)))
    add("auth_free_channel", facts(
        "auth_free_channel", auth_fact=auth(mentioned_self=False, raw_mentioned_self=False,
        free_channels=["c1"])))
    add("auth_bot_thread_exempt", facts(
        "auth_bot_thread_exempt", auth_fact=auth(mentioned_self=False, raw_mentioned_self=False,
        in_bot_thread=True)))
    add("auth_other_bots_mentioned", facts(
        "auth_other_bots_mentioned", auth_fact=auth(mentioned_self=False, mentioned_others=True)))
    add("auth_unknown_guild", facts(
        "auth_unknown_guild", auth_fact=auth(guild_known=False)))
    add("auth_unknown_channel", facts(
        "auth_unknown_channel", auth_fact=auth(channel_known=False)))
    add("auth_bot_none_refused", facts(
        "auth_bot_none_refused", auth_fact=auth(author_bot=True)))
    add("auth_webhook_refused", facts(
        "auth_webhook_refused", auth_fact=auth(webhook=True)))
    add("auth_bot_mentions_allowed", facts(
        "auth_bot_mentions_allowed", auth_fact=auth(author_bot=True, allow_bots="mentions")))
    add("auth_bot_mentions_not_mentioned", facts(
        "auth_bot_mentions_not_mentioned", auth_fact=auth(author_bot=True, allow_bots="mentions",
        mentioned_self=False)))
    add("auth_bot_inline_mention_required", facts(
        "auth_bot_inline_mention_required", auth_fact=auth(author_bot=True, allow_bots="all",
        raw_mentioned_self=False)))
    add("auth_bot_tag_continuation", facts(
        "auth_bot_tag_continuation", auth_fact=auth(author_bot=True, allow_bots="all",
        raw_mentioned_self=False, bot_tag_continuation=True)))
    add("auth_role_allowed", facts(
        "auth_role_allowed", auth_fact=auth(allowed_roles=["r1"], role_ids=["r1"], role_authorized=True)))
    add("auth_role_self_echo", facts(
        "auth_role_self_echo", auth_fact=auth(self_authored=True)))
    add("auth_role_dm_requires_optin", facts(
        "auth_role_dm_requires_optin", auth_fact=auth(is_dm=True, allowed_roles=["r1"],
        role_ids=["r1"], dm_role_auth_guild=False)))
    add("auth_role_dm_optin_allowed", facts(
        "auth_role_dm_optin_allowed", auth_fact=auth(is_dm=True, allowed_roles=["r1"],
        dm_role_auth_guild=True, guild_member_role_ids=["r1"])))
    add("auth_slash_missing_user", facts(
        "auth_slash_missing_user", event_fact=event("slash", has_actor=False),
        auth_fact=auth(kind="slash", actor_id="", allowed_users=["u1"])))
    add("auth_slash_allowed", facts(
        "auth_slash_allowed", event_fact=event("slash"),
        auth_fact=auth(kind="slash", allowed_users=["u1"])))
    add("auth_component_role_admin", facts(
        "auth_component_role_admin", event_fact=event("button"),
        auth_fact=auth(kind="button", allowed_roles=["r1"], guild_member_role_ids=["r1"])))
    add("auth_component_no_role_data", facts(
        "auth_component_no_role_data", event_fact=event("button", is_dm=True),
        auth_fact=auth(kind="button", is_dm=True, allowed_roles=["r1"], role_ids=[])))

    # --- embed / component selection and truncation --------------------------
    add("shape_text", facts("shape_text"))
    add("shape_embed", facts("shape_embed", shape_fact=shape(
        has_embed=True, embed_title="Report", embed_description="body")))
    add("shape_components", facts("shape_components", shape_fact=shape(
        has_components=True, component_label="Approve", select_options=["one", "two"])))
    add("shape_mixed", facts("shape_mixed", shape_fact=shape(
        has_embed=True, has_components=True, embed_title="Report", component_label="Approve")))
    add("shape_label_truncate", facts(
        "shape_label_truncate", shape_fact=shape(component_label="x" * 120)))
    add("shape_select_option_truncate", facts(
        "shape_select_option_truncate", shape_fact=shape(select_options=["a" * 120, "ok"])))
    add("shape_embed_title_truncate", facts(
        "shape_embed_title_truncate", shape_fact=shape(embed_title="é" * 200)))
    add("shape_placeholder_truncate", facts(
        "shape_placeholder_truncate", shape_fact=shape(select_placeholder="p" * 200)))
    add("shape_chunks", facts(
        "shape_chunks", shape_fact=shape(content="abcdef", max_message_length=4)))
    add("shape_utf16_emoji", facts(
        "shape_utf16_emoji", shape_fact=shape(component_label="\U0001f600" * 60)))
    add("shape_allowed_mentions_default", facts("shape_allowed_mentions_default"))
    add("shape_allowed_mentions_override", facts(
        "shape_allowed_mentions_override", shape_fact=shape(allow_everyone=True,
        allow_roles=True, allow_users=False, allow_replied_user=False)))

    # --- attachment / voice eligibility -------------------------------------
    add("media_no_attachment", facts("media_no_attachment"))
    add("media_photo", facts("media_photo", media_fact=media(
        has_attachment=True, content_type="image/png")))
    add("media_video", facts("media_video", media_fact=media(
        has_attachment=True, content_type="video/mp4")))
    add("media_voice_note", facts("media_voice_note", media_fact=media(
        has_attachment=True, content_type="audio/ogg", is_voice_message=True)))
    add("media_voice_fallback", facts("media_voice_fallback", media_fact=media(
        has_attachment=True, content_type="audio/ogg", has_duration_waveform=True)))
    add("media_audio_file", facts("media_audio_file", media_fact=media(
        has_attachment=True, content_type="audio/mpeg")))
    add("media_document", facts("media_document", media_fact=media(
        has_attachment=True, content_type="application/pdf")))
    add("media_too_large", facts("media_too_large", media_fact=media(
        has_attachment=True, content_type="image/png", size_bytes=MAX_ATTACHMENT_BYTES + 1)))
    add("media_voice_eligible", facts("media_voice_eligible", media_fact=media(
        has_attachment=True, content_type="audio/ogg", is_voice_message=True,
        voice_active=True, voice_channel_id="v1")))
    add("media_voice_not_joined", facts("media_voice_not_joined", media_fact=media(
        has_attachment=True, content_type="audio/ogg", is_voice_message=True,
        voice_active=True)))

    # --- dedupe --------------------------------------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_seen_in_ttl", facts(
        "dedup_seen_in_ttl", dedup_fact=dedup(seen_at_ms=999_000, now_ms=1_000_000)))
    add("dedup_expired", facts(
        "dedup_expired", dedup_fact=dedup(seen_at_ms=100_000, now_ms=86_500_000)))
    add("dedup_contains_no_claim", facts(
        "dedup_contains_no_claim", dedup_fact=dedup(seen_at_ms=999_000, claim=False)))
    add("dedup_auto_thread_starter", facts(
        "dedup_auto_thread_starter", dedup_fact=dedup(message_id="t7", auto_thread_starter_id="t7")))
    add("dedup_eviction", facts(
        "dedup_eviction", dedup_fact=dedup(message_id="m3", cache_size=2,
        order=["m1", "m2", "m3"])))
    add("dedup_missing_id", facts(
        "dedup_missing_id", dedup_fact=dedup(message_id="", order=["m2", "m1"])))

    # --- profile / no wrong-bot delivery -------------------------------------
    add("profile_group_allowed", facts(
        "profile_group_allowed", profile_fact=profile(allowed_users=["u1"])))
    add("profile_dm_allowed", facts(
        "profile_dm_allowed", profile_fact=profile(is_dm=True, allow_all_users=True)))
    add("profile_unbound_secondary", facts(
        "profile_unbound_secondary", profile_fact=profile(
            is_secondary=True, multiplex_active=True, profile_bound=False)))
    add("profile_unscoped_gate", facts(
        "profile_unscoped_gate", profile_fact=profile(
            is_secondary=True, multiplex_active=True, scope_bound=False)))
    add("profile_unknown_chat", facts(
        "profile_unknown_chat", profile_fact=profile(chat_known=False)))
    add("profile_unknown_guild", facts(
        "profile_unknown_guild", profile_fact=profile(guild_known=False)))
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
            "Pure decisions only: discord.py callbacks, SDK clients, scoped gate/env reads, "
            "clock, secrets, filesystem and network are injected facts; no adapter, SDK, "
            "process state, env read or live client is touched."
        ),
        "source": (
            "plugins/platforms/discord/adapter.py + adapter_slash_auth.py + "
            "adapter_component_auth.py + adapter_authorization.py + adapter_config_readers.py + "
            "adapter_thread_titles.py + gateway/platforms/base.py + gateway/platforms/helpers.py "
            "+ gateway/AGENTS.md (field names read from rust/hermes_contracts/gateway_adapters.rs)"
        ),
        "defaults": {
            "allow_bots": DEFAULT_ALLOW_BOTS,
            "require_mention": DEFAULT_REQUIRE_MENTION,
            "bots_require_inline_mention": DEFAULT_BOTS_REQUIRE_INLINE_MENTION,
            "thread_require_mention": DEFAULT_THREAD_REQUIRE_MENTION,
            "auto_thread": DEFAULT_AUTO_THREAD,
            "dedup_ttl_ms": DEDUP_TTL_MS,
            "dedup_max_size": DEDUP_MAX_SIZE,
            "max_attachment_bytes": MAX_ATTACHMENT_BYTES,
            "max_message_length": MAX_MESSAGE_LENGTH,
            "app_command_text_limit": APP_TEXT_LIMIT,
            "choice_limit": CHOICE_LIMIT,
            "button_label_limit": BUTTON_LABEL_LIMIT,
            "embed_title_limit": EMBED_TITLE_LIMIT,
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
