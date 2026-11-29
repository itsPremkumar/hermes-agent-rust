"""Record the SLACK adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull ``slack_bolt``, config, filesystem
and network dependencies at import time):

  * `plugins/platforms/slack/adapter.py` — Bolt event/command/action dispatch, `_prefilter_inbound`
    dedupe + workspace resolution, `_channel_gate_allows`, `_early_reject_unauthorized`, the bot
    sender gates, `_apply_bot_mention`, `_session_thread_ts` / `_resolve_thread_ts`, reactions,
    file/attachment eligibility and caps, `send()` / `_post_chunks` / `_maybe_blocks`.
  * `plugins/platforms/slack/adapter_slash_payload.py` — native slash text and thread anchor.
  * `plugins/platforms/slack/adapter_slash_lane.py` — per-session slash handoff order.
  * `plugins/platforms/slack/block_kit.py` — Block Kit selection/truncation and `sanitize_blocks`.
  * `plugins/platforms/slack/send_targets.py` — outbound target regex forms.
  * `plugins/platforms/slack/gateway_env.py` — scoped authorization env names.
  * `gateway/platforms/helpers.py` — `MessageDeduplicator` TTL/eviction.
  * `gateway/AGENTS.md` — one canonical identity per event, intake-vs-delivery bot, no wrong-bot
    delivery, fail-closed scoped env reads and no user content in INFO+ logs.
  * `rust/hermes_contracts/src/gateway_adapters.rs` — the field MIRROR, read and asserted here,
    never duplicated into this core.

The native decision core is `rust/hermes_backend/src/gateway_slack.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_slack_parity.rs`; the freshness guard is
`migration/test_gateway_slack_parity.py`. The core deliberately does NOT duplicate the shared
gateway auth chain, tool catalog or streaming transport — those are other topics.

Everything in the fixture is an injected fact; the Python mirror below is the *same* pure
algorithm as the Rust core. No filesystem write except the fixture, no env, no clock, no network,
no Slack SDK, no secrets.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_slack_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "slack" / "adapter.py"
_SLASH_PAYLOAD = _REPO / "plugins" / "platforms" / "slack" / "adapter_slash_payload.py"
_SLASH_LANE = _REPO / "plugins" / "platforms" / "slack" / "adapter_slash_lane.py"
_BLOCK_KIT = _REPO / "plugins" / "platforms" / "slack" / "block_kit.py"
_SEND_TARGETS = _REPO / "plugins" / "platforms" / "slack" / "send_targets.py"
_GATEWAY_ENV = _REPO / "plugins" / "platforms" / "slack" / "gateway_env.py"
_PLUGIN_YAML = _REPO / "plugins" / "platforms" / "slack" / "plugin.yaml"
_HELPERS = _REPO / "gateway" / "platforms" / "helpers.py"
_COMMANDS = _REPO / "hermes_cli" / "commands_platforms.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_MIRROR_RS = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_slack.json"

SCHEMA = "hermes-gateway-slack-v1"


# --------------------------------------------------------------------------- #
# ast helpers — read the real Python, assert every pinned marker
# --------------------------------------------------------------------------- #


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus `frozenset({...})` / unary minus wrappers."""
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
    payload = _module(_SLASH_PAYLOAD)
    lane = _module(_SLASH_LANE)
    blocks = _module(_BLOCK_KIT)
    targets = _module(_SEND_TARGETS)
    helpers = _module(_HELPERS)
    commands = _module(_COMMANDS)

    # --- adapter constants / helpers ---------------------------------------
    for name in (
        "_register_bolt_handlers", "_handle_slack_message", "_handle_slack_message_impl",
        "_prefilter_inbound", "_drop_bot_sender", "_peer_bot_drop", "_apply_bot_mention",
        "_early_reject_unauthorized", "_channel_gate_allows", "_normalize_changed_message",
        "_session_thread_ts", "_resolve_thread_ts", "_media_message_type", "_build_message_event",
        "_collect_inbound_media", "_slack_file_kind", "_cache_slack_document", "_resolve_thread_ts",
        "_event_team_id", "_is_foreign_author", "_workspace_event_id", "_workspace_message_marker",
        "_slack_allow_bots", "_slack_require_mention", "_slack_is_free_channel",
        "_slack_reply_expected", "_slack_message_mentions_self",
        "_slack_message_addressed_to_other_user", "_slack_message_matches_mention_patterns",
        "_handle_slack_reaction", "_synthetic_reaction_event", "_reaction_thread_ts",
        "_slack_reaction_triggers", "_collect_thread_root_images", "_handle_hermes_command",
        "_handle_slash_command", "_slash_channel_gated", "_is_interactive_user_authorized",
        "_interaction_fields", "_begin_interaction", "_handle_approval_action",
        "_handle_slash_confirm_action", "_handle_clarify_action", "_handle_model_picker_action",
        "_refuse_other_requester", "send", "_post_chunks", "_maybe_blocks", "_markdown_block_payload",
        "_append_feedback_block", "format_message", "_resolve_download_token", "_dm_target",
    ):
        assert name in _all_functions(adapter), f"missing adapter helper {name}"

    assert _assign_literal(adapter, "MAX_MESSAGE_LENGTH") == 39000
    assert _assign_literal(adapter, "_MARKDOWN_BLOCK_MAX") == 11500
    assert _assign_literal(adapter, "_THREAD_ROOT_IMAGE_MAX") == 4
    assert _assign_literal(adapter, "_SLACK_TABLE_MAX_CHARS") == 20000
    assert _assign_literal(adapter, "_SLACK_UNFURL_BLOCKS_MAX_CHARS") == 6000
    assert _assign_literal(adapter, "_PROCESSED_MESSAGE_TS_MAX") == 5000
    assert _assign_literal(adapter, "_SLASH_CTX_MAX") == 1000
    assert _assign_literal(adapter, "typed_command_prefix") == "!"
    audio_ext = _assign_literal(adapter, "_SLACK_STT_SUPPORTED_EXTS")
    assert {".mp3", ".m4a", ".wav", ".webm", ".ogg", ".aac", ".flac"} <= set(audio_ext)
    assert _contains(adapter, "rate_limited") and _contains(adapter, "not_allowed_token_type")

    adapter_source = _source(_ADAPTER)
    assert 'return 3600.0  # 1 hour' in adapter_source
    assert 'return f"{team_id}:{event_id}" if team_id else str(event_id)' in adapter_source
    assert "message + app_mention share an event ts" in adapter_source
    assert '("message", self._handle_slack_message), ("app_mention", self._handle_slack_message)' in adapter_source
    assert "if not file_size or file_size > 20 * 1024 * 1024:" in adapter_source
    assert "if _is_text and len(raw_bytes) <= 100 * 1024:" in adapter_source
    assert 'if subtype not in (' in adapter_source
    assert '"file_share", "thread_broadcast", "me_message"' in adapter_source
    assert "if is_dm_event and self._is_foreign_author(author_team, dedup_team_id):" in adapter_source
    assert "if self._early_reject_unauthorized(" in adapter_source
    assert "thread_gated = self._slack_thread_require_mention() and is_thread_reply and not is_mentioned" in adapter_source
    assert "if not free_channel and self._slack_strict_mention() and not is_mentioned:" in adapter_source
    assert "return False if opens_own_session and self._slack_is_free_channel(channel_id) else None" in adapter_source
    assert "return (str(team_id), str(message_id)) if team_id else str(message_id)" in adapter_source
    assert 'self._dedup = MessageDeduplicator(ttl_seconds=_slack_dedup_ttl_seconds())' in adapter_source
    assert "return [{\"type\": \"markdown\", \"text\": content}] if ok else None" in adapter_source
    assert "blocks = self._maybe_blocks(content) if len(chunks) == 1 else None" in adapter_source
    assert 'kwargs["thread_ts"] = thread_ts' in adapter_source
    assert "_slack_message_addressed_to_other_user(routing_text, self_uids)" in adapter_source
    assert "reaction:<added|removed>:<emoji>" in adapter_source
    assert "None → routing disabled; empty set → all emoji; non-empty → allowlist." in adapter_source

    # --- slash payload / lane ----------------------------------------------
    assert "slash_command_text" in _all_functions(payload)
    assert "slash_thread_id" in _all_functions(payload)
    assert 'if slash_name not in {"hermes", ""}:' in _source(_SLASH_PAYLOAD)
    assert 'subcommand_map["compact"] = "/compress"' in _source(_SLASH_PAYLOAD)
    assert "return legacy_text or \"/help\"" in _source(_SLASH_PAYLOAD)
    assert "for ts_key in (\"thread_ts\", \"message_ts\"):" in _source(_SLASH_PAYLOAD)
    assert "class SlashHandoffLanes" in _source(_SLASH_LANE)
    assert "def reserve(self, key: str)" in _source(_SLASH_LANE)

    # --- block kit / send targets / env / helpers / command map ------------
    assert _assign_literal(blocks, "MAX_BLOCKS") == 50
    assert _assign_literal(blocks, "MAX_SECTION_TEXT") == 3000
    assert _assign_literal(blocks, "MAX_HEADER_TEXT") == 150
    assert _assign_literal(blocks, "MAX_TABLE_ROWS") == 100
    assert _assign_literal(blocks, "MAX_TABLE_COLS") == 20
    assert _assign_literal(blocks, "MAX_TABLE_CHARS") == 10000
    blocks_source = _source(_BLOCK_KIT)
    assert "if len(blocks) > MAX_BLOCKS:" in blocks_source
    assert "if len(parsed) > MAX_TABLE_ROWS or ncols > MAX_TABLE_COLS:" in blocks_source
    assert "if total_chars > MAX_TABLE_CHARS:" in blocks_source
    assert "return out[:MAX_BLOCKS]" in blocks_source
    assert "def _parse_send_target(ref):" in _source(_SEND_TARGETS)
    targets_source = _source(_SEND_TARGETS)
    assert r"^\s*([CGD][A-Z0-9]{8,})\s*$" in targets_source
    assert r"^\s*([CGD][A-Z0-9]{8,}):([^\s:]+)\s*$" in targets_source
    env_source = _source(_GATEWAY_ENV)
    assert '"allowed_users_env": "SLACK_ALLOWED_USERS"' in env_source
    assert '"allow_all_env": "SLACK_ALLOW_ALL_USERS"' in env_source
    assert '"allow_bots_env": "SLACK_ALLOW_BOTS"' in env_source
    assert '"allowlist_suppresses_pairing": True' in env_source
    assert 'def __init__(self, max_size: int = 2000, ttl_seconds: float = 300):' in _source(_HELPERS)
    assert "if msg_id in self._seen:" in _source(_HELPERS)
    assert "def slack_subcommand_map() -> dict[str, str]:" in _source(_COMMANDS)
    assert "def slack_native_slashes()" in _source(_COMMANDS)
    plugin_source = _source(_PLUGIN_YAML)
    assert "SLACK_BOT_TOKEN" in plugin_source and "SLACK_APP_TOKEN" in plugin_source

    # --- gateway invariants ------------------------------------------------
    gateway_doc = _source(_GATEWAY_DOC)
    assert "One identity per inbound event, canonicalized FIRST" in gateway_doc
    assert "closed to `None` for a source with no live provenance" in gateway_doc
    assert "never the default bot by heuristic" in gateway_doc
    assert "Multiplex profile-scoped env reads MUST fail closed" in gateway_doc
    assert "Never re-implement the reader in an" in gateway_doc
    assert "No user content in INFO+ logs" in gateway_doc
    assert "Draft frames are prefix-stable" in gateway_doc

    # --- field mirror: read, assert, never duplicate -----------------------
    mirror_source = _source(_MIRROR_RS)
    assert '"slack",' in mirror_source
    assert '"websocket",' in mirror_source
    assert "&[\"event\", \"type\"]," in mirror_source
    assert "&[\"channel\", \"mrkdwn\", \"text\"]," in mirror_source
    assert '"plugins.platforms.slack.adapter:_extract_text_from_slack_blocks"' in mirror_source
    for key in (
        "SLACK_ALLOWED_USERS", "SLACK_ALLOW_ALL_USERS", "SLACK_APP_TOKEN", "SLACK_BOT_TOKEN",
        "SLACK_HOME_CHANNEL", "SLACK_HOME_CHANNEL_NAME", "SLACK_THREAD_REQUIRE_MENTION",
        "reply_expected", "media_text_inlined", "channel_context",
    ):
        assert f'"{key}"' in mirror_source, key

    return {
        "audio_ext": frozenset(audio_ext),
        "conversational_subtypes": frozenset(
            {"", "file_share", "thread_broadcast", "me_message", "bot_message", "document_mention"}
        ),
        "approval_choices": frozenset(
            {"hermes_approve_once", "hermes_approve_session", "hermes_approve_always", "hermes_deny"}
        ),
        "confirm_choices": frozenset(
            {"hermes_confirm_once", "hermes_confirm_always", "hermes_confirm_cancel"}
        ),
        "picker_ids": frozenset(
            {"hermes_model_provider", "hermes_model_model", "hermes_model_back", "hermes_model_cancel"}
        ),
    }


CONTRACT = _verify_python_contract()
AUDIO_EXTS = CONTRACT["audio_ext"]

# Python defaults pinned from adapter.py / helpers.py / block_kit.py.
DEFAULT_DEDUP_TTL_MS = 3600 * 1000
DEFAULT_DEDUP_MAX = 2000
DEFAULT_PROCESSED_TS_MAX = 5000
DEFAULT_MAX_MESSAGE_LENGTH = 39000
DEFAULT_MARKDOWN_BLOCK_MAX = 11500
DEFAULT_MAX_BLOCKS = 50
DEFAULT_SECTION_MAX = 3000
DEFAULT_THREAD_ROOT_IMAGE_MAX = 4
DEFAULT_DOCUMENT_MAX_BYTES = 20 * 1024 * 1024
DEFAULT_TEXT_INJECT_MAX_BYTES = 100 * 1024
DEFAULT_TABLE_MAX_CHARS = 20000
DEFAULT_UNFURL_BLOCKS_MAX_CHARS = 6000
DEFAULT_ALLOW_BOTS = "none"
DEFAULT_REQUIRE_MENTION = True
DEFAULT_REPLY_IN_THREAD = True
DEFAULT_DM_THREADS_AS_SESSIONS = True
ALLOW_BOTS_VALUES = ("none", "mentions", "all")
SLASH_SUBCOMMAND_MAP = {"compact": "/compress", "model": "/model", "status": "/status", "help": "/help"}
APPROVAL_CHOICES = {
    "hermes_approve_once": "once", "hermes_approve_session": "session",
    "hermes_approve_always": "always", "hermes_deny": "deny",
}
CONFIRM_CHOICES = {
    "hermes_confirm_once": "once", "hermes_confirm_always": "always",
    "hermes_confirm_cancel": "cancel",
}
PICKER_IDS = frozenset(CONTRACT["picker_ids"])
REFUSAL_REASONS = frozenset({
    "unbound_secondary", "unknown_channel", "unserved_profile", "missing_sender", "self_echo",
    "bots_disabled", "bot_not_mentioned", "user_denied", "channel_denied", "mention_required",
    "addressed_to_other", "no_delivery_adapter", "wrong_bot", "foreign_dm", "dms_disabled",
})

# --- fact / verdict field order (mirrored by the Rust structs) --------------
FACT_KEYS = (
    "event", "message", "authz", "slash", "interaction", "render", "media", "dedup", "reply",
    "outbound",
)
EVENT_KEYS = (
    "kind", "ts", "thread_ts", "channel_id", "channel_type", "user_id", "bot_user_id",
    "ignored_channel", "team_id", "author_team", "no_install", "dedup_seen", "subtype",
    "force_process", "mentioned_self", "mentioned_other", "addressed_to_other", "is_thread_reply",
    "reaction_enabled", "reaction_allowlist", "reaction_own_only", "reaction_emoji",
    "reaction_item_user", "reaction_item_type", "reaction_thread_ts", "reaction_thread_found",
    "reaction_target_channel", "reaction_target_thread",
)
MESSAGE_KEYS = (
    "flat_text", "block_text", "block_only_mention", "self_mention_stripped", "bang_rewritten",
    "media_primary_kind", "append_block_text", "inlined_document_text", "addressed_to_other",
)
AUTHZ_KEYS = (
    "user_id", "bot_user_id", "bot_ids", "allowed_users", "gateway_allowed_users",
    "allow_all_users", "gateway_allow_all", "allow_bots", "sender_is_bot", "injected_auth",
    "runner_auth", "is_dm", "is_group", "channel_id", "mentioned_self", "addressed_to_other",
    "ignored_channel",
    "allowed_channels", "require_mention_channels", "free_response_channels", "require_mention",
    "strict_mention", "thread_require_mention", "ignore_other_mentions", "is_thread_reply",
    "force_process", "wake_allowed", "route_profile", "served_profiles", "transport_profile",
    "delivery_profile_override", "delivery_adapter_present", "is_secondary", "multiplex_active",
    "profile_bound", "interaction_path",
)
SLASH_KEYS = (
    "command", "raw_text", "channel_id", "team_id", "user_id", "is_dm", "disable_dms",
    "ignored_channel", "allowed_channels", "response_url", "has_message_thread_ts",
    "message_thread_ts", "container_thread_ts", "message_ts", "subcommand_mapped",
    "mapped_command", "controls_running_turn", "unauthorized",
)
INTERACTION_KEYS = (
    "kind", "action_id", "value", "user_id", "requester", "channel_id", "msg_ts", "authorized",
    "state_present", "already_resolved", "valid_value", "choice_count",
)
RENDER_KEYS = (
    "content", "markdown_blocks", "rich_blocks", "markdown_len", "markdown_block_max",
    "feedback_buttons", "block_count", "chunk_count", "block_rejected", "special_mention",
    "table_detected", "max_blocks", "section_max",
)
MEDIA_KEYS = (
    "has_files", "mimetype", "filename", "size", "url_present", "file_access", "stub_resolved",
    "voice_clip", "audio_ext", "thread_root_image_count", "text_like_ext", "decode_ok",
    "is_document",
)
DEDUP_KEYS = (
    "team_id", "event_ts", "changed_event_ts", "seen_at_ms", "now_ms", "ttl_ms", "cache_size",
    "order", "processed_ts", "is_edit",
)
REPLY_KEYS = (
    "ts", "event_thread_ts", "metadata_thread_id", "metadata_thread_ts", "reply_to",
    "reply_in_thread_config", "is_dm", "dm_threads_as_sessions", "no_thread_response", "channel_id",
    "team_id",
)
OUTBOUND_KEYS = (
    "target_ref", "metadata_team_id", "channel_team", "team_clients_count", "slash_context_present",
    "stream_finalizing", "empty_formatted", "connected", "ignored_channel", "reply_to",
    "blocks_available",
)
VERDICT_KEYS = (
    "routing", "text", "authz", "slash", "interaction", "render", "media", "dedup", "reply",
    "outbound", "decision", "reason", "no_wrong_bot_delivery", "prompt_cache_stable",
)
ROUTING_KEYS = (
    "kind", "action", "synthetic_text", "synthetic_chat_type", "drop_reason", "force_process",
)
TEXT_KEYS = (
    "text", "command", "is_command", "message_type", "mentions_bot", "addressed_to_other",
    "dropped", "effective_type",
)
AUTHZ_VERDICT_KEYS = ("admitted", "reason", "chat_type", "delivery_profile", "effective_require_mention")
SLASH_VERDICT_KEYS = (
    "text", "command", "is_command", "message_type", "thread_id", "gated", "ack_ephemeral",
    "lane_reserved", "ephemeral_context", "drop_reason",
)
INTERACTION_VERDICT_KEYS = ("kind", "action", "choice", "authorized", "settles_inline", "expired", "reason")
RENDER_VERDICT_KEYS = ("mode", "reason", "blocks_count", "feedback", "fallback_text", "truncated", "escape_broadcast")
MEDIA_VERDICT_KEYS = (
    "kind", "media_type", "eligible", "reason", "text_inlined", "message_type", "thread_root_images",
    "image_cap_exceeded",
)
DEDUP_VERDICT_KEYS = ("key", "duplicate", "reason", "evicted", "retained")
REPLY_VERDICT_KEYS = (
    "session_thread_id", "reply_ts", "reply_to_message_id", "reply_in_thread", "flat_reply",
    "chat_type",
)
OUTBOUND_VERDICT_KEYS = (
    "route", "target_kind", "resolved_chat_id", "thread_ts", "blocks", "fallback_text", "dm_opened",
    "reason",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_slack.rs
# --------------------------------------------------------------------------- #


def _routing_decision(f: dict) -> dict:
    out = {
        "kind": "refuse", "action": "", "synthetic_text": "", "synthetic_chat_type": "",
        "drop_reason": "", "force_process": bool(f["force_process"]),
    }
    is_dm = f["channel_type"] in ("im", "mpim") or str(f["channel_id"]).startswith("D")
    chat_type = "dm" if is_dm else "group"
    kind = f["kind"]

    if kind in ("message", "app_mention"):
        out["kind"] = "message"
        out["synthetic_chat_type"] = chat_type
        if f["ignored_channel"]:
            out["drop_reason"] = "ignored_channel"
        elif f["no_install"]:
            out["drop_reason"] = "no_workspace"
        elif f["dedup_seen"]:
            out["drop_reason"] = "duplicate"
        elif f["subtype"] not in CONTRACT["conversational_subtypes"]:
            out["drop_reason"] = "non_conversational"
        elif is_dm and f["author_team"] and f["team_id"] and f["author_team"] != f["team_id"]:
            out["drop_reason"] = "foreign_dm"
        elif is_dm and f["channel_type"] == "im" and f["subtype"] == "_disable_dms":
            out["drop_reason"] = "dms_disabled"
        elif f["user_id"] and f["user_id"] == f["bot_user_id"]:
            out["drop_reason"] = "self_echo"
        return out

    if kind == "file_shared":
        out["kind"] = "file_shared"
        out["synthetic_chat_type"] = chat_type
        if f["ignored_channel"]:
            out["drop_reason"] = "ignored_channel"
        elif not f["channel_id"]:
            out["drop_reason"] = "missing_ids"
        return out

    if kind in ("reaction_added", "reaction_removed"):
        out["action"] = "added" if kind == "reaction_added" else "removed"
        out["synthetic_chat_type"] = chat_type
        if f["reaction_item_type"] != "message":
            out["drop_reason"] = "malformed"
        elif f["user_id"] and f["user_id"] == f["bot_user_id"]:
            out["drop_reason"] = "self_reaction"
        elif not f["reaction_enabled"]:
            out["drop_reason"] = "reaction_disabled"
        elif f["reaction_allowlist"] and f["reaction_emoji"].strip(":") not in f["reaction_allowlist"]:
            out["drop_reason"] = "emoji_not_allowed"
        elif f["reaction_own_only"] and f["reaction_item_user"] and f["reaction_item_user"] != f["bot_user_id"]:
            out["drop_reason"] = "not_our_message"
        elif not f["reaction_thread_found"]:
            out["drop_reason"] = "thread_unavailable"
        else:
            out["kind"] = "reaction"
            out["synthetic_text"] = "reaction:" + out["action"] + ":" + (f["reaction_emoji"] or "UNKNOWN")
            out["force_process"] = True
        return out

    if kind == "slash_command":
        out["kind"] = "slash"
        return out
    if kind == "interaction":
        out["kind"] = "interaction"
        return out
    out["kind"] = "ignore"
    out["drop_reason"] = "ignored_event"
    return out


def _text_decision(f: dict) -> dict:
    text = f["flat_text"]
    original = text
    if f["bang_rewritten"] and text.startswith("!"):
        text = "/" + text[1:]
    if f["self_mention_stripped"]:
        text = text.replace("<@bot>", "").strip()
        if text.startswith("!"):
            text = "/" + text[1:]
        original = text
    if f["block_text"] and not text.startswith("/") and f["append_block_text"]:
        text = (text + "\n" + f["block_text"]).strip()
    is_command = text.startswith("/")
    command = text[1:].split()[0] if is_command and text[1:].split() else ""
    mentions_bot = f["block_only_mention"] or f["self_mention_stripped"] or "<@bot>" in original
    addressed = f["addressed_to_other"] or (f["block_only_mention"] and not mentions_bot)
    dropped = not text.strip() and not f["inlined_document_text"] and not f["media_primary_kind"]
    effective = "command" if is_command else "text"
    if not is_command and f["media_primary_kind"]:
        effective = {
            "image": "photo", "video": "video", "audio": "voice", "voice clip": "voice",
            "document": "document",
        }.get(f["media_primary_kind"], "text")
    return {
        "text": text, "command": command, "is_command": is_command, "message_type": effective,
        "mentions_bot": mentions_bot, "addressed_to_other": addressed, "dropped": dropped,
        "effective_type": "command" if is_command else ("text" if effective == "text" else effective),
    }


def _authz_decision(f: dict) -> dict:
    def refuse(reason: str, chat_type: str, delivery: str, mention: bool) -> dict:
        return {
            "admitted": False, "reason": reason, "chat_type": chat_type,
            "delivery_profile": delivery, "effective_require_mention": mention,
        }

    is_dm = f["is_dm"]
    chat_type = "dm" if is_dm else "group"
    mention = f["is_group"] and f["require_mention"]
    delivery = (
        f["delivery_profile_override"] or f["transport_profile"]
        or (f["served_profiles"][0] if f["served_profiles"] else "")
    )
    wrong_bot = bool(delivery) and bool(f["transport_profile"]) and delivery != f["transport_profile"]
    sender_ids = [f["user_id"]] if f["user_id"] else []
    common = (chat_type, delivery, mention)

    if f["is_secondary"] and f["multiplex_active"] and not f["profile_bound"]:
        return refuse("unbound_secondary", *common)
    if f["ignored_channel"]:
        return refuse("unknown_channel", *common)
    if f["route_profile"] and f["route_profile"] not in f["served_profiles"]:
        return refuse("unserved_profile", *common)
    if not sender_ids:
        return refuse("missing_sender", *common)
    if any(uid in f["bot_ids"] for uid in sender_ids):
        return refuse("self_echo", *common)
    if f["sender_is_bot"]:
        if f["allow_bots"] == "none":
            return refuse("bots_disabled", *common)
        if f["allow_bots"] == "mentions" and not f["mentioned_self"]:
            return refuse("bot_not_mentioned", *common)
    if f["injected_auth"] == "deny" or f["runner_auth"] == "deny":
        return refuse("user_denied", *common)
    allow_all = f["allow_all_users"] or f["gateway_allow_all"]
    allowed = set(f["allowed_users"]) | set(f["gateway_allowed_users"])
    if not allow_all and "*" not in allowed and f["user_id"] not in allowed:
        return refuse("user_denied", *common)
    if not f["interaction_path"] and not f["force_process"] and not is_dm:
        if f["allowed_channels"] and f["channel_id"] not in f["allowed_channels"]:
            return refuse("channel_denied", *common)
        free = (
            f["channel_id"] not in f["require_mention_channels"]
            and (f["channel_id"] in f["free_response_channels"] or not f["require_mention"])
        )
        if f["strict_mention"] and not f["mentioned_self"]:
            return refuse("mention_required", *common)
        if f["thread_require_mention"] and f["is_thread_reply"] and not f["mentioned_self"]:
            return refuse("mention_required", *common)
        if f["ignore_other_mentions"] and f["addressed_to_other"] and not f["mentioned_self"]:
            return refuse("addressed_to_other", *common)
        if not free and not f["mentioned_self"] and not f["wake_allowed"]:
            return refuse("mention_required", *common)
    if not f["delivery_adapter_present"]:
        return refuse("no_delivery_adapter", *common)
    if wrong_bot:
        return refuse("wrong_bot", *common)
    return {
        "admitted": True, "reason": "admitted", "chat_type": chat_type,
        "delivery_profile": delivery, "effective_require_mention": mention,
    }


def _slash_decision(f: dict) -> dict:
    name = f["command"].lstrip("/").strip()
    raw = f["raw_text"]
    if name not in {"hermes", ""}:
        text = f"/{name}" if not raw else f"/{name} {raw}"
    else:
        legacy = raw.strip()
        first = legacy.split()[0] if legacy.split() else ""
        if first in SLASH_SUBCOMMAND_MAP and f["subcommand_mapped"]:
            mapped = f["mapped_command"] or SLASH_SUBCOMMAND_MAP[first]
            rest = legacy[len(first):].strip()
            text = f"{mapped} {rest}".strip() if rest else mapped
        else:
            text = legacy or "/help"
    thread_id = ""
    for value in (f["message_thread_ts"], f["container_thread_ts"]):
        if value and not thread_id:
            thread_id = value
    if not thread_id and (f["message_ts"] or f["has_message_thread_ts"]):
        thread_id = f["message_ts"]
    is_command = text.startswith("/")
    command = text[1:].split()[0] if is_command and text[1:].split() else ""
    gated = f["ignored_channel"] or bool(
        f["allowed_channels"] and not f["is_dm"] and f["channel_id"] not in f["allowed_channels"]
    )
    drop = ""
    if f["ignored_channel"]:
        drop = "ignored_channel"
    elif gated:
        drop = "channel_not_allowed"
    elif f["is_dm"] and f["disable_dms"]:
        drop = "dms_disabled"
    elif f["unauthorized"] and not f["is_dm"]:
        drop = "unauthorized"
    ack_ephemeral = not gated
    lane = not f["unauthorized"] and not f["controls_running_turn"]
    ephemeral = bool(f["response_url"] and f["user_id"] and f["channel_id"] and is_command)
    return {
        "text": text, "command": command, "is_command": is_command,
        "message_type": "command" if is_command else "text", "thread_id": thread_id,
        "gated": gated, "ack_ephemeral": ack_ephemeral, "lane_reserved": lane,
        "ephemeral_context": ephemeral, "drop_reason": drop,
    }


def _interaction_decision(f: dict) -> dict:
    kind = "unknown"
    choice = ""
    action = "drop"
    reason = ""
    if f["kind"] in {"approval", "slash_confirm", "clarify", "model_picker", "feedback"}:
        kind = f["kind"]
    elif f["action_id"] in APPROVAL_CHOICES:
        kind, choice = "approval", APPROVAL_CHOICES[f["action_id"]]
    elif f["action_id"] in CONFIRM_CHOICES:
        kind, choice = "slash_confirm", CONFIRM_CHOICES[f["action_id"]]
    elif f["action_id"] in PICKER_IDS:
        kind = "model_picker"
    elif f["action_id"] == "hermes_feedback":
        kind = "feedback"
    elif f["action_id"].startswith("hermes_clarify_"):
        kind = "clarify"

    settles = kind in ("approval", "slash_confirm", "clarify")
    if not f["authorized"]:
        return {"kind": kind, "action": "drop", "choice": "", "authorized": False,
                "settles_inline": settles, "expired": False, "reason": "unauthorized"}
    if kind == "unknown":
        return {"kind": kind, "action": "drop", "choice": "", "authorized": True,
                "settles_inline": False, "expired": False, "reason": "unknown_action"}
    if kind == "feedback":
        return {"kind": kind, "action": "log", "choice": "", "authorized": True,
                "settles_inline": False, "expired": False, "reason": "feedback"}
    if f["requester"] and f["requester"] != f["user_id"]:
        return {"kind": kind, "action": "refuse", "choice": "", "authorized": True,
                "settles_inline": settles, "expired": False, "reason": "other_requester"}
    if not f["valid_value"]:
        return {"kind": kind, "action": "drop", "choice": "", "authorized": True,
                "settles_inline": settles, "expired": False, "reason": "malformed_value"}
    if f["already_resolved"]:
        return {"kind": kind, "action": "drop", "choice": "", "authorized": True,
                "settles_inline": settles, "expired": False, "reason": "already_resolved"}
    if not f["state_present"]:
        return {"kind": kind, "action": "expire", "choice": "", "authorized": True,
                "settles_inline": settles, "expired": True, "reason": "expired"}
    if kind == "approval":
        action, choice = "resolve", choice or "deny"
    elif kind == "slash_confirm":
        action, choice = "resolve", choice or "cancel"
    elif kind == "clarify":
        action = "await_text" if f["action_id"] == "hermes_clarify_other" else "resolve"
        choice = "other" if action == "await_text" else (choice or f"choice {f['choice_count']}")
    elif kind == "model_picker":
        action = "dismiss" if f["action_id"] == "hermes_model_cancel" else "advance"
        choice = "cancel" if action == "dismiss" else "provider"
    return {"kind": kind, "action": action, "choice": choice, "authorized": True,
            "settles_inline": settles, "expired": False, "reason": "accepted"}


def _render_decision(f: dict) -> dict:
    limit = f["markdown_block_max"]
    if f["block_rejected"]:
        return {"mode": "mrkdwn", "reason": "block_rejection", "blocks_count": 0, "feedback": False,
                "fallback_text": True, "truncated": f["chunk_count"] > 1,
                "escape_broadcast": f["special_mention"]}
    if f["chunk_count"] > 1:
        return {"mode": "mrkdwn", "reason": "multi_chunk", "blocks_count": 0, "feedback": False,
                "fallback_text": True, "truncated": True, "escape_broadcast": f["special_mention"]}
    if f["markdown_blocks"] and f["content"].strip() and f["markdown_len"] <= limit:
        count = 1
        feedback = f["feedback_buttons"] and count < f["max_blocks"]
        return {"mode": "markdown_blocks", "reason": "native_markdown", "blocks_count": count,
                "feedback": feedback, "fallback_text": True, "truncated": False,
                "escape_broadcast": False}
    if f["rich_blocks"] and f["block_count"] > 0:
        count = min(f["block_count"], f["max_blocks"])
        feedback = f["feedback_buttons"] and count < f["max_blocks"]
        reason = "table_blocks" if f["table_detected"] else "rich_blocks"
        return {"mode": "blocks", "reason": reason, "blocks_count": count, "feedback": feedback,
                "fallback_text": True, "truncated": f["block_count"] > f["max_blocks"],
                "escape_broadcast": False}
    return {"mode": "mrkdwn", "reason": "plain_mrkdwn", "blocks_count": 0, "feedback": False,
            "fallback_text": True, "truncated": False, "escape_broadcast": f["special_mention"]}


def _media_decision(f: dict) -> dict:
    kind = "document"
    media_type = f["mimetype"]
    if not f["has_files"]:
        return {"kind": "", "media_type": "", "eligible": False, "reason": "no_files",
                "text_inlined": False, "message_type": "text", "thread_root_images": 0,
                "image_cap_exceeded": False}
    if f["file_access"] == "check_file_info" and not f["stub_resolved"]:
        return {"kind": "", "media_type": "", "eligible": False, "reason": "unresolved_stub",
                "text_inlined": False, "message_type": "text", "thread_root_images": 0,
                "image_cap_exceeded": False}
    if not f["url_present"]:
        return {"kind": "", "media_type": "", "eligible": False, "reason": "no_url",
                "text_inlined": False, "message_type": "text", "thread_root_images": 0,
                "image_cap_exceeded": False}
    mime = f["mimetype"]
    if mime.startswith("image/"):
        kind = "image"
    elif mime.startswith("audio/"):
        kind = "audio"
    elif mime.startswith("video/"):
        kind = "voice clip" if f["voice_clip"] else "video"
    if kind == "voice clip":
        ext_to_audio_mime = {
            ".mp4": "audio/mp4", ".m4a": "audio/mp4", ".mp3": "audio/mpeg",
            ".mpeg": "audio/mpeg", ".mpga": "audio/mpeg", ".wav": "audio/wav",
            ".webm": "audio/webm", ".ogg": "audio/ogg", ".aac": "audio/aac",
            ".flac": "audio/flac",
        }
        media_type = ext_to_audio_mime.get(f["audio_ext"], "audio/mp4")
    if f["is_document"] or kind == "document":
        if not f["size"] or f["size"] > DEFAULT_DOCUMENT_MAX_BYTES:
            return {"kind": "document", "media_type": "", "eligible": False, "reason": "oversized_or_unknown",
                    "text_inlined": False, "message_type": "document", "thread_root_images": 0,
                    "image_cap_exceeded": False}
    text_inlined = bool(f["text_like_ext"] and f["decode_ok"] and f["size"] <= DEFAULT_TEXT_INJECT_MAX_BYTES)
    roots = max(0, f["thread_root_image_count"])
    message_type = {
        "image": "photo", "video": "video", "audio": "voice", "voice clip": "voice",
        "document": "document",
    }.get(kind, "text")
    return {
        "kind": kind, "media_type": media_type, "eligible": True, "reason": "eligible",
        "text_inlined": text_inlined, "message_type": message_type,
        "thread_root_images": min(roots, DEFAULT_THREAD_ROOT_IMAGE_MAX),
        "image_cap_exceeded": roots > DEFAULT_THREAD_ROOT_IMAGE_MAX,
    }


def _dedup_decision(f: dict) -> dict:
    ts = f["changed_event_ts"] or f["event_ts"]
    if not ts:
        return {"key": "", "duplicate": False, "reason": "missing_ts", "evicted": [],
                "retained": sorted(f["order"])}
    key = f"{f['team_id']}:{ts}" if f["team_id"] else ts
    seen = f["seen_at_ms"]
    ttl = f["ttl_ms"]
    duplicate = seen is not None and (ttl <= 0 or f["now_ms"] - seen < ttl)
    if duplicate:
        reason = "seen_in_ttl"
    elif f["is_edit"] and f["processed_ts"] and not f["changed_event_ts"]:
        duplicate, reason = True, "already_processed"
    elif seen is not None:
        reason = "expired"
    else:
        reason = "new"
    order = [entry for entry in f["order"] if entry != key]
    order.append(key)
    evicted: list[str] = []
    cap = max(0, f["cache_size"])
    while len(order) > cap:
        evicted.append(order.pop(0))
    return {"key": key, "duplicate": duplicate, "reason": reason, "evicted": evicted,
            "retained": order}


def _reply_decision(f: dict) -> dict:
    ts = f["ts"]
    is_dm = f["is_dm"]
    if is_dm:
        session = f["event_thread_ts"] or f["metadata_thread_ts"]
        if not session and f["dm_threads_as_sessions"]:
            session = ts
    elif f["no_thread_response"]:
        session = f["event_thread_ts"]
    elif f["event_thread_ts"] and f["event_thread_ts"] != ts:
        session = f["event_thread_ts"]
    elif f["reply_in_thread_config"]:
        session = ts
    else:
        session = ""
    if not f["reply_in_thread_config"]:
        existing = f["metadata_thread_id"] or f["metadata_thread_ts"]
        if existing and f["reply_to"] and existing == f["reply_to"]:
            existing = ""
        reply_ts = existing or ""
    elif f["metadata_thread_id"]:
        reply_ts = f["metadata_thread_id"]
    elif f["metadata_thread_ts"]:
        reply_ts = f["metadata_thread_ts"]
    else:
        reply_ts = f["reply_to"]
    return {
        "session_thread_id": session, "reply_ts": reply_ts,
        "reply_to_message_id": session if session != ts else "",
        "reply_in_thread": bool(session), "flat_reply": not f["reply_in_thread_config"],
        "chat_type": "dm" if is_dm else "group",
    }


def _outbound_decision(f: dict) -> dict:
    ref = f["target_ref"].strip()
    kind = "invalid"
    resolved = ref
    if ":" in ref and ref.count(":") == 1:
        head, tail = ref.split(":", 1)
        if len(head) >= 9 and head[0] in "CGD" and head.isalnum() and head.upper() == head and tail:
            kind, resolved, thread = "thread", head, tail
        else:
            kind = "invalid"
            thread = ""
    elif len(ref) >= 9 and ref[0] in "CGD" and ref.isalnum() and ref.upper() == ref:
        kind, resolved, thread = "channel", ref, ""
    elif len(ref) >= 9 and ref.startswith("U") and ref.isalnum() and ref.upper() == ref:
        kind, resolved, thread = "user", ref, ""
    elif ref.startswith("<@U") and ">" in ref:
        kind, resolved, thread = "mention", ref[2:ref.index(">")], ""
    elif ref.startswith("@") and len(ref) > 1:
        kind, resolved, thread = "user_name", ref[1:], ""
    else:
        thread = ""
    dm_opened = kind in ("user", "mention", "user_name")
    if not f["connected"]:
        route, reason = "not_connected", "not_connected"
    elif f["ignored_channel"]:
        route, reason = "refuse", "ignored_channel"
    elif f["slash_context_present"]:
        route, reason = "ephemeral", "slash_context"
    elif f["stream_finalizing"]:
        route, reason = "stream_seal", "native_stream"
    elif f["empty_formatted"]:
        route, reason = "empty_noop", "empty_text"
    else:
        route, reason = "post", "post_message"
    return {
        "route": route, "target_kind": kind, "resolved_chat_id": resolved,
        "thread_ts": (thread if thread else f["reply_to"]) if route == "post" else "",
        "blocks": bool(f["blocks_available"] and route == "post"),
        "fallback_text": True, "dm_opened": dm_opened and route in ("post", "empty_noop"),
        "reason": reason,
    }


def mirror(facts: dict) -> dict:
    routing = _routing_decision(facts["event"])
    text = _text_decision(facts["message"])
    authz = _authz_decision(facts["authz"])
    slash = _slash_decision(facts["slash"])
    interaction = _interaction_decision(facts["interaction"])
    render = _render_decision(facts["render"])
    media = _media_decision(facts["media"])
    dedup = _dedup_decision(facts["dedup"])
    reply = _reply_decision(facts["reply"])
    outbound = _outbound_decision(facts["outbound"])

    decision, reason = "refuse", ""
    if routing["kind"] == "ignore":
        decision, reason = "ignore", "ignored_event"
    elif routing["drop_reason"]:
        reason = routing["drop_reason"]
    elif not authz["admitted"]:
        reason = authz["reason"]
    elif routing["kind"] == "slash" and slash["drop_reason"]:
        reason = slash["drop_reason"]
    elif routing["kind"] == "interaction" and interaction["reason"] not in (
        "accepted", "feedback"
    ):
        reason = interaction["reason"]
    elif routing["kind"] == "message" and text["dropped"]:
        reason = "empty_message"
    elif routing["kind"] in ("message", "app_mention", "file_shared", "reaction", "slash", "interaction"):
        decision, reason = "accept", "accepted"
    else:
        reason = "unknown_event"

    return {
        "routing": routing, "text": text, "authz": authz, "slash": slash,
        "interaction": interaction, "render": render, "media": media, "dedup": dedup,
        "reply": reply, "outbound": outbound, "decision": decision, "reason": reason,
        "no_wrong_bot_delivery": not (
            bool(authz["delivery_profile"])
            and bool(facts["authz"]["transport_profile"])
            and authz["delivery_profile"] != facts["authz"]["transport_profile"]
        ),
        "prompt_cache_stable": True,
    }


# --------------------------------------------------------------------------- #
# Fact builders
# --------------------------------------------------------------------------- #


def event(
    kind: str = "message", *, ts: str = "171.000001", thread_ts: str = "", channel_id: str = "C01234567",
    channel_type: str = "channel", user_id: str = "Ualice", bot_user_id: str = "Ubot",
    ignored_channel: bool = False, team_id: str = "T1", author_team: str = "", no_install: bool = False,
    dedup_seen: bool = False, subtype: str = "", force_process: bool = False,
    mentioned_self: bool = True, mentioned_other: bool = False, addressed_to_other: bool = False,
    is_thread_reply: bool = False, reaction_enabled: bool = False,
    reaction_allowlist: list[str] | None = None, reaction_own_only: bool = True,
    reaction_emoji: str = "", reaction_item_user: str = "Ubot", reaction_item_type: str = "message",
    reaction_thread_ts: str = "171.000001", reaction_thread_found: bool = True,
    reaction_target_channel: str = "", reaction_target_thread: str = "",
) -> dict:
    return {
        "kind": kind, "ts": ts, "thread_ts": thread_ts, "channel_id": channel_id,
        "channel_type": channel_type, "user_id": user_id, "bot_user_id": bot_user_id,
        "ignored_channel": ignored_channel, "team_id": team_id, "author_team": author_team,
        "no_install": no_install, "dedup_seen": dedup_seen, "subtype": subtype,
        "force_process": force_process, "mentioned_self": mentioned_self,
        "mentioned_other": mentioned_other, "addressed_to_other": addressed_to_other,
        "is_thread_reply": is_thread_reply, "reaction_enabled": reaction_enabled,
        "reaction_allowlist": list(reaction_allowlist or []), "reaction_own_only": reaction_own_only,
        "reaction_emoji": reaction_emoji, "reaction_item_user": reaction_item_user,
        "reaction_item_type": reaction_item_type, "reaction_thread_ts": reaction_thread_ts,
        "reaction_thread_found": reaction_thread_found,
        "reaction_target_channel": reaction_target_channel, "reaction_target_thread": reaction_target_thread,
    }


def message(
    flat_text: str = "hello", *, block_text: str = "", block_only_mention: bool = False,
    self_mention_stripped: bool = False, bang_rewritten: bool = False, media_primary_kind: str = "",
    append_block_text: bool = True, inlined_document_text: bool = False,
    addressed_to_other: bool = False,
) -> dict:
    return {
        "flat_text": flat_text, "block_text": block_text, "block_only_mention": block_only_mention,
        "self_mention_stripped": self_mention_stripped, "bang_rewritten": bang_rewritten,
        "media_primary_kind": media_primary_kind, "append_block_text": append_block_text,
        "inlined_document_text": inlined_document_text, "addressed_to_other": addressed_to_other,
    }


def authz(
    *, user_id: str = "Ualice", bot_user_id: str = "Ubot", bot_ids: list[str] | None = None,
    allowed_users: list[str] | None = None, gateway_allowed_users: list[str] | None = None,
    allow_all_users: bool = False, gateway_allow_all: bool = False, allow_bots: str = DEFAULT_ALLOW_BOTS,
    sender_is_bot: bool = False, injected_auth: str = "", runner_auth: str = "", is_dm: bool = False,
    is_group: bool = True, channel_id: str = "C01234567", mentioned_self: bool = True,
    addressed_to_other: bool = False,
    ignored_channel: bool = False, allowed_channels: list[str] | None = None,
    require_mention_channels: list[str] | None = None, free_response_channels: list[str] | None = None,
    require_mention: bool = DEFAULT_REQUIRE_MENTION, strict_mention: bool = False,
    thread_require_mention: bool = False, ignore_other_mentions: bool = False,
    is_thread_reply: bool = False, force_process: bool = False, wake_allowed: bool = False,
    route_profile: str = "", served_profiles: list[str] | None = None, transport_profile: str = "default",
    delivery_profile_override: str = "", delivery_adapter_present: bool = True, is_secondary: bool = False,
    multiplex_active: bool = False, profile_bound: bool = True, interaction_path: bool = False,
) -> dict:
    return {
        "user_id": user_id, "bot_user_id": bot_user_id, "bot_ids": list(bot_ids or []),
        "allowed_users": list(allowed_users if allowed_users is not None else ["Ualice"]),
        "gateway_allowed_users": list(gateway_allowed_users or []),
        "allow_all_users": allow_all_users, "gateway_allow_all": gateway_allow_all,
        "allow_bots": allow_bots, "sender_is_bot": sender_is_bot, "injected_auth": injected_auth,
        "runner_auth": runner_auth, "is_dm": is_dm, "is_group": is_group, "channel_id": channel_id,
        "mentioned_self": mentioned_self, "addressed_to_other": addressed_to_other,
        "ignored_channel": ignored_channel, "allowed_channels": list(allowed_channels or []),
        "require_mention_channels": list(require_mention_channels or []),
        "free_response_channels": list(free_response_channels or []), "require_mention": require_mention,
        "strict_mention": strict_mention, "thread_require_mention": thread_require_mention,
        "ignore_other_mentions": ignore_other_mentions, "is_thread_reply": is_thread_reply,
        "force_process": force_process, "wake_allowed": wake_allowed, "route_profile": route_profile,
        "served_profiles": list(served_profiles if served_profiles is not None else ["default"]),
        "transport_profile": transport_profile, "delivery_profile_override": delivery_profile_override,
        "delivery_adapter_present": delivery_adapter_present, "is_secondary": is_secondary,
        "multiplex_active": multiplex_active, "profile_bound": profile_bound,
        "interaction_path": interaction_path,
    }


def slash(
    command: str = "/status", *, raw_text: str = "", channel_id: str = "C01234567", team_id: str = "T1",
    user_id: str = "Ualice", is_dm: bool = False, disable_dms: bool = False, ignored_channel: bool = False,
    allowed_channels: list[str] | None = None, response_url: str = "", has_message_thread_ts: bool = False,
    message_thread_ts: str = "", container_thread_ts: str = "", message_ts: str = "",
    subcommand_mapped: bool = False, mapped_command: str = "", controls_running_turn: bool = False,
    unauthorized: bool = False,
) -> dict:
    return {
        "command": command, "raw_text": raw_text, "channel_id": channel_id, "team_id": team_id,
        "user_id": user_id, "is_dm": is_dm, "disable_dms": disable_dms,
        "ignored_channel": ignored_channel, "allowed_channels": list(allowed_channels or []),
        "response_url": response_url, "has_message_thread_ts": has_message_thread_ts,
        "message_thread_ts": message_thread_ts, "container_thread_ts": container_thread_ts,
        "message_ts": message_ts, "subcommand_mapped": subcommand_mapped,
        "mapped_command": mapped_command, "controls_running_turn": controls_running_turn,
        "unauthorized": unauthorized,
    }


def interaction(
    *, kind: str = "", action_id: str = "", value: str = "Ualice", user_id: str = "Ualice",
    requester: str = "", channel_id: str = "C01234567", msg_ts: str = "171.000001",
    authorized: bool = True, state_present: bool = True, already_resolved: bool = False,
    valid_value: bool = True, choice_count: int = 3,
) -> dict:
    return {
        "kind": kind, "action_id": action_id, "value": value, "user_id": user_id,
        "requester": requester, "channel_id": channel_id, "msg_ts": msg_ts, "authorized": authorized,
        "state_present": state_present, "already_resolved": already_resolved,
        "valid_value": valid_value, "choice_count": choice_count,
    }


def render(
    content: str = "plain", *, markdown_blocks: bool = False, rich_blocks: bool = False,
    markdown_len: int | None = None, markdown_block_max: int = DEFAULT_MARKDOWN_BLOCK_MAX,
    feedback_buttons: bool = False, block_count: int = 0, chunk_count: int = 1,
    block_rejected: bool = False, special_mention: bool = False, table_detected: bool = False,
    max_blocks: int = DEFAULT_MAX_BLOCKS, section_max: int = DEFAULT_SECTION_MAX,
) -> dict:
    return {
        "content": content, "markdown_blocks": markdown_blocks, "rich_blocks": rich_blocks,
        "markdown_len": len(content) if markdown_len is None else markdown_len,
        "markdown_block_max": markdown_block_max, "feedback_buttons": feedback_buttons,
        "block_count": block_count, "chunk_count": chunk_count, "block_rejected": block_rejected,
        "special_mention": special_mention, "table_detected": table_detected,
        "max_blocks": max_blocks, "section_max": section_max,
    }


def media(
    *, has_files: bool = False, mimetype: str = "", filename: str = "", size: int = 0,
    url_present: bool = False, file_access: str = "", stub_resolved: bool = False,
    voice_clip: bool = False, audio_ext: str = ".m4a", thread_root_image_count: int = 0,
    text_like_ext: bool = False, decode_ok: bool = True, is_document: bool = False,
) -> dict:
    return {
        "has_files": has_files, "mimetype": mimetype, "filename": filename, "size": size,
        "url_present": url_present, "file_access": file_access, "stub_resolved": stub_resolved,
        "voice_clip": voice_clip, "audio_ext": audio_ext,
        "thread_root_image_count": thread_root_image_count, "text_like_ext": text_like_ext,
        "decode_ok": decode_ok, "is_document": is_document,
    }


def dedup(
    *, team_id: str = "T1", event_ts: str = "171.000001", changed_event_ts: str = "",
    seen_at_ms: int | None = None, now_ms: int = 1_000_000, ttl_ms: int = DEFAULT_DEDUP_TTL_MS,
    cache_size: int = DEFAULT_DEDUP_MAX, order: list[str] | None = None, processed_ts: bool = False,
    is_edit: bool = False,
) -> dict:
    return {
        "team_id": team_id, "event_ts": event_ts, "changed_event_ts": changed_event_ts,
        "seen_at_ms": seen_at_ms, "now_ms": now_ms, "ttl_ms": ttl_ms, "cache_size": cache_size,
        "order": list(order or []), "processed_ts": processed_ts, "is_edit": is_edit,
    }


def reply(
    *, ts: str = "171.000001", event_thread_ts: str = "", metadata_thread_id: str = "",
    metadata_thread_ts: str = "", reply_to: str = "", reply_in_thread_config: bool = DEFAULT_REPLY_IN_THREAD,
    is_dm: bool = False, dm_threads_as_sessions: bool = DEFAULT_DM_THREADS_AS_SESSIONS,
    no_thread_response: bool = False, channel_id: str = "C01234567", team_id: str = "T1",
) -> dict:
    return {
        "ts": ts, "event_thread_ts": event_thread_ts, "metadata_thread_id": metadata_thread_id,
        "metadata_thread_ts": metadata_thread_ts, "reply_to": reply_to,
        "reply_in_thread_config": reply_in_thread_config, "is_dm": is_dm,
        "dm_threads_as_sessions": dm_threads_as_sessions, "no_thread_response": no_thread_response,
        "channel_id": channel_id, "team_id": team_id,
    }


def outbound(
    *, target_ref: str = "C01234567", metadata_team_id: str = "", channel_team: str = "",
    team_clients_count: int = 1, slash_context_present: bool = False, stream_finalizing: bool = False,
    empty_formatted: bool = False, connected: bool = True, ignored_channel: bool = False,
    reply_to: str = "", blocks_available: bool = False,
) -> dict:
    return {
        "target_ref": target_ref, "metadata_team_id": metadata_team_id, "channel_team": channel_team,
        "team_clients_count": team_clients_count, "slash_context_present": slash_context_present,
        "stream_finalizing": stream_finalizing, "empty_formatted": empty_formatted,
        "connected": connected, "ignored_channel": ignored_channel, "reply_to": reply_to,
        "blocks_available": blocks_available,
    }


def facts(
    name: str, *, event_fact: dict | None = None, message_fact: dict | None = None,
    authz_fact: dict | None = None, slash_fact: dict | None = None,
    interaction_fact: dict | None = None, render_fact: dict | None = None,
    media_fact: dict | None = None, dedup_fact: dict | None = None,
    reply_fact: dict | None = None, outbound_fact: dict | None = None,
) -> dict:
    result = {
        "event": event_fact if event_fact is not None else event(),
        "message": message_fact if message_fact is not None else message(),
        "authz": authz_fact if authz_fact is not None else authz(),
        "slash": slash_fact if slash_fact is not None else slash(),
        "interaction": interaction_fact if interaction_fact is not None else interaction(),
        "render": render_fact if render_fact is not None else render(),
        "media": media_fact if media_fact is not None else media(),
        "dedup": dedup_fact if dedup_fact is not None else dedup(),
        "reply": reply_fact if reply_fact is not None else reply(),
        "outbound": outbound_fact if outbound_fact is not None else outbound(),
    }
    assert tuple(result) == FACT_KEYS, name
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, fact: dict) -> None:
        expected = mirror(fact)
        assert tuple(expected) == VERDICT_KEYS, name
        for key, keys in _VERDICT_SHAPES.items():
            assert tuple(expected[key]) == keys, (name, key)
        for key, keys in _FACT_SHAPES.items():
            assert tuple(fact[key]) == keys, (name, key)
        recorded.append({"name": name, "input": fact, "expected": expected})

    # --- event / app_mention / interaction routing --------------------------
    add("route_message", facts("route_message"))
    add("route_app_mention", facts("route_app_mention", event_fact=event("app_mention")))
    add("route_message_ignored_channel", facts(
        "route_message_ignored_channel", event_fact=event(ignored_channel=True),
        authz_fact=authz(ignored_channel=True)))
    add("route_message_no_workspace", facts(
        "route_message_no_workspace", event_fact=event(no_install=True)))
    add("route_message_duplicate", facts(
        "route_message_duplicate", event_fact=event(dedup_seen=True)))
    add("route_message_non_conversational", facts(
        "route_message_non_conversational", event_fact=event(subtype="channel_join")))
    add("route_message_foreign_dm", facts(
        "route_message_foreign_dm",
        event_fact=event(channel_id="D01234567", channel_type="im", author_team="Tother", team_id="T1"),
        authz_fact=authz(is_dm=True, is_group=False)))
    add("route_message_dm_disabled", facts(
        "route_message_dm_disabled",
        event_fact=event(channel_id="D01234567", channel_type="im", subtype="_disable_dms"),
        authz_fact=authz(is_dm=True, is_group=False)))
    add("route_message_self_echo", facts(
        "route_message_self_echo", event_fact=event(user_id="Ubot"), authz_fact=authz(user_id="Ubot")))
    add("route_file_shared", facts("route_file_shared", event_fact=event("file_shared")))
    add("route_file_shared_missing_ids", facts(
        "route_file_shared_missing_ids", event_fact=event("file_shared", channel_id="")))
    add("route_slash", facts(
        "route_slash", event_fact=event("slash_command"), authz_fact=authz(is_group=False)))
    add("route_interaction", facts(
        "route_interaction", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_feedback", value="positive")))
    add("route_app_home_ignored", facts("route_app_home_ignored", event_fact=event("app_home_opened")))
    add("route_unknown_event", facts("route_unknown_event", event_fact=event("user_change")))

    # --- reactions ---------------------------------------------------------
    add("reaction_added_own", facts(
        "reaction_added_own", event_fact=event("reaction_added", reaction_enabled=True,
                                                reaction_emoji="eyes"),
        authz_fact=authz(is_group=False)))
    add("reaction_removed_own", facts(
        "reaction_removed_own", event_fact=event("reaction_removed", reaction_enabled=True,
                                                 reaction_emoji="eyes"),
        authz_fact=authz(is_group=False)))
    add("reaction_disabled", facts(
        "reaction_disabled", event_fact=event("reaction_added", reaction_emoji="eyes"),
        authz_fact=authz(is_group=False)))
    add("reaction_self", facts(
        "reaction_self", event_fact=event("reaction_added", user_id="Ubot", reaction_enabled=True,
                                          reaction_emoji="eyes"),
        authz_fact=authz(user_id="Ubot", is_group=False)))
    add("reaction_emoji_not_allowed", facts(
        "reaction_emoji_not_allowed",
        event_fact=event("reaction_added", reaction_enabled=True, reaction_emoji="tada",
                         reaction_allowlist=["eyes"]),
        authz_fact=authz(is_group=False)))
    add("reaction_not_our_message", facts(
        "reaction_not_our_message",
        event_fact=event("reaction_added", reaction_enabled=True, reaction_emoji="eyes",
                         reaction_item_user="Uother"),
        authz_fact=authz(is_group=False)))
    add("reaction_lookup_failed", facts(
        "reaction_lookup_failed",
        event_fact=event("reaction_added", reaction_enabled=True, reaction_emoji="eyes",
                         reaction_thread_found=False),
        authz_fact=authz(is_group=False)))

    # --- command probe / mention stripping ---------------------------------
    add("text_plain", facts("text_plain"))
    add("text_bang_known_command", facts(
        "text_bang_known_command",
        message_fact=message("!compact now", bang_rewritten=True)))
    add("text_command_canonical", facts("text_command_canonical", message_fact=message("/deploy prod")))
    add("text_self_mention_command", facts(
        "text_self_mention_command",
        message_fact=message("<@bot> /deploy prod", self_mention_stripped=True)))
    add("text_block_only_mention", facts(
        "text_block_only_mention",
        message_fact=message("ping", block_only_mention=True),
        authz_fact=authz(mentioned_self=True)))
    add("text_block_text_appended", facts(
        "text_block_text_appended", message_fact=message("see this", block_text="quoted detail")))
    add("text_addressed_to_other", facts(
        "text_addressed_to_other",
        message_fact=message("<@Uother> please", addressed_to_other=True),
        authz_fact=authz(addressed_to_other=True, mentioned_self=False)))
    add("text_empty_dropped", facts("text_empty_dropped", message_fact=message("")))
    add("text_media_document_type", facts(
        "text_media_document_type", message_fact=message("", media_primary_kind="document"),
        authz_fact=authz(wake_allowed=True)))

    # --- authz chain / allowlist -------------------------------------------
    add("authz_dm_allowed", facts(
        "authz_dm_allowed", authz_fact=authz(is_dm=True, is_group=False, allow_all_users=True)))
    add("authz_group_allowlist_allowed", facts(
        "authz_group_allowlist_allowed", authz_fact=authz(allowed_users=["Ualice"])))
    add("authz_group_allowlist_denied", facts(
        "authz_group_allowlist_denied", authz_fact=authz(allowed_users=["Uadmin"])))
    add("authz_gateway_allowlist_allowed", facts(
        "authz_gateway_allowlist_allowed", authz_fact=authz(gateway_allowed_users=["Ualice"])))
    add("authz_gateway_allow_all", facts(
        "authz_gateway_allow_all", authz_fact=authz(gateway_allow_all=True)))
    add("authz_injected_deny", facts(
        "authz_injected_deny", authz_fact=authz(injected_auth="deny")))
    add("authz_runner_deny", facts(
        "authz_runner_deny", authz_fact=authz(runner_auth="deny")))
    add("authz_bot_none", facts(
        "authz_bot_none", authz_fact=authz(sender_is_bot=True)))
    add("authz_bot_mentions_allowed", facts(
        "authz_bot_mentions_allowed", authz_fact=authz(sender_is_bot=True, allow_bots="mentions")))
    add("authz_bot_mentions_unaddressed", facts(
        "authz_bot_mentions_unaddressed",
        authz_fact=authz(sender_is_bot=True, allow_bots="mentions", mentioned_self=False)))
    add("authz_bot_all", facts(
        "authz_bot_all", authz_fact=authz(sender_is_bot=True, allow_bots="all")))
    add("authz_channel_not_allowed", facts(
        "authz_channel_not_allowed", authz_fact=authz(allowed_channels=["C00000000"])))
    add("authz_strict_mention", facts(
        "authz_strict_mention", authz_fact=authz(strict_mention=True, mentioned_self=False)))
    add("authz_thread_require_mention", facts(
        "authz_thread_require_mention",
        authz_fact=authz(thread_require_mention=True, is_thread_reply=True, mentioned_self=False)))
    add("authz_ignore_other_mentions", facts(
        "authz_ignore_other_mentions",
        authz_fact=authz(ignore_other_mentions=True, addressed_to_other=True, mentioned_self=False)))
    add("authz_unmentioned_wake", facts(
        "authz_unmentioned_wake", authz_fact=authz(mentioned_self=False, wake_allowed=True)))
    add("authz_free_channel", facts(
        "authz_free_channel",
        authz_fact=authz(mentioned_self=False, free_response_channels=["C01234567"])))
    add("authz_force_process", facts(
        "authz_force_process", authz_fact=authz(force_process=True, mentioned_self=False)))
    add("authz_unbound_secondary", facts(
        "authz_unbound_secondary",
        authz_fact=authz(is_secondary=True, multiplex_active=True, profile_bound=False)))
    add("authz_unserved_route", facts(
        "authz_unserved_route", authz_fact=authz(route_profile="satellite")))
    add("authz_wrong_bot", facts(
        "authz_wrong_bot", authz_fact=authz(delivery_profile_override="satellite")))
    add("authz_no_delivery_adapter", facts(
        "authz_no_delivery_adapter", authz_fact=authz(delivery_adapter_present=False)))

    # --- slash command text / thread anchor --------------------------------
    add("slash_native", facts(
        "slash_native", event_fact=event("slash_command"),
        authz_fact=authz(is_group=False), slash_fact=slash(command="/deploy", raw_text="prod now")))
    add("slash_legacy_subcommand", facts(
        "slash_legacy_subcommand", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(command="/hermes", raw_text="compact 2 weeks", subcommand_mapped=True,
                         mapped_command="/compress")))
    add("slash_legacy_freeform", facts(
        "slash_legacy_freeform", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(command="/hermes", raw_text="what is up")))
    add("slash_legacy_empty", facts(
        "slash_legacy_empty", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(command="/hermes", raw_text="")))
    add("slash_thread_from_message", facts(
        "slash_thread_from_message", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(message_thread_ts="171.000002", container_thread_ts="171.000003",
                         message_ts="171.000004")))
    add("slash_thread_container_only", facts(
        "slash_thread_container_only", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(container_thread_ts="171.000003", message_ts="171.000004")))
    add("slash_thread_message_ts_fallback", facts(
        "slash_thread_message_ts_fallback", event_fact=event("slash_command"),
        authz_fact=authz(is_group=False), slash_fact=slash(message_ts="171.000004")))
    add("slash_ephemeral_context", facts(
        "slash_ephemeral_context", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(response_url="https://hooks.example.invalid/slash")))
    add("slash_gated_ignored", facts(
        "slash_gated_ignored", event_fact=event("slash_command"),
        authz_fact=authz(is_group=False), slash_fact=slash(ignored_channel=True)))
    add("slash_gated_channel", facts(
        "slash_gated_channel", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(allowed_channels=["C00000000"])))
    add("slash_dm_allowed_outside_allowlist", facts(
        "slash_dm_allowed_outside_allowlist", event_fact=event("slash_command"),
        authz_fact=authz(is_group=False), slash_fact=slash(is_dm=True, channel_id="D01234567",
                                                            allowed_channels=["C00000000"])))
    add("slash_dms_disabled", facts(
        "slash_dms_disabled", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(is_dm=True, channel_id="D01234567", disable_dms=True)))
    add("slash_unauthorized_channel", facts(
        "slash_unauthorized_channel", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(unauthorized=True)))
    add("slash_unauthorized_dm_still_dispatched", facts(
        "slash_unauthorized_dm_still_dispatched", event_fact=event("slash_command"),
        authz_fact=authz(is_group=False), slash_fact=slash(is_dm=True, channel_id="D01234567",
                                                           unauthorized=True)))
    add("slash_controls_running_turn", facts(
        "slash_controls_running_turn", event_fact=event("slash_command"), authz_fact=authz(is_group=False),
        slash_fact=slash(command="/stop", controls_running_turn=True)))

    # --- interactions ------------------------------------------------------
    add("interaction_approval_once", facts(
        "interaction_approval_once", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_approve_once", value="session-key")))
    add("interaction_approval_deny", facts(
        "interaction_approval_deny", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_deny", value="session-key")))
    add("interaction_approval_unauthorized", facts(
        "interaction_approval_unauthorized", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_approve_once", authorized=False)))
    add("interaction_other_requester", facts(
        "interaction_other_requester", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_approve_once", requester="Uowner")))
    add("interaction_approval_double_click", facts(
        "interaction_approval_double_click", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_approve_once", already_resolved=True)))
    add("interaction_approval_expired", facts(
        "interaction_approval_expired", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_approve_once", state_present=False)))
    add("interaction_confirm_cancel", facts(
        "interaction_confirm_cancel", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_confirm_cancel", value="key|id")))
    add("interaction_clarify_choice", facts(
        "interaction_clarify_choice", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_clarify_choice_1", value="cid|1")))
    add("interaction_clarify_other", facts(
        "interaction_clarify_other", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_clarify_other", value="cid|other")))
    add("interaction_picker_cancel", facts(
        "interaction_picker_cancel", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_model_cancel", value="0")))
    add("interaction_picker_provider", facts(
        "interaction_picker_provider", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_model_provider", value="0")))
    add("interaction_feedback", facts(
        "interaction_feedback", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="hermes_feedback", value="positive")))
    add("interaction_unknown_action", facts(
        "interaction_unknown_action", event_fact=event("interaction"),
        authz_fact=authz(interaction_path=True, is_group=False),
        interaction_fact=interaction(action_id="plugin.unknown", state_present=False)))

    # --- render selection / truncation -------------------------------------
    add("render_plain_mrkdwn", facts("render_plain_mrkdwn"))
    add("render_native_markdown", facts(
        "render_native_markdown", render_fact=render(content="| a | b |", markdown_blocks=True)))
    add("render_markdown_blocks_over_cap", facts(
        "render_markdown_blocks_over_cap",
        render_fact=render(content="x" * 12000, markdown_blocks=True, markdown_len=12000)))
    add("render_rich_blocks", facts(
        "render_rich_blocks", render_fact=render(rich_blocks=True, block_count=4, table_detected=True)))
    add("render_rich_blocks_over_cap", facts(
        "render_rich_blocks_over_cap", render_fact=render(rich_blocks=True, block_count=60)))
    add("render_multi_chunk", facts(
        "render_multi_chunk", render_fact=render(content="long", rich_blocks=True, chunk_count=3)))
    add("render_block_rejection", facts(
        "render_block_rejection", render_fact=render(rich_blocks=True, block_count=4, block_rejected=True)))
    add("render_feedback_appended", facts(
        "render_feedback_appended",
        render_fact=render(rich_blocks=True, block_count=4, feedback_buttons=True)))
    add("render_broadcast_escaped", facts(
        "render_broadcast_escaped", render_fact=render("<!here> look", special_mention=True)))

    # --- file / attachment eligibility and caps ----------------------------
    add("media_image", facts(
        "media_image", message_fact=message("", media_primary_kind="image"),
        media_fact=media(has_files=True, mimetype="image/png", filename="shot.png",
                         size=1024, url_present=True)))
    add("media_audio", facts(
        "media_audio", media_fact=media(has_files=True, mimetype="audio/ogg", filename="note.ogg",
                                        size=4096, url_present=True, audio_ext=".ogg")))
    add("media_voice_clip", facts(
        "media_voice_clip", media_fact=media(has_files=True, mimetype="video/mp4",
                                            filename="audio_message.mp4", size=4096,
                                            url_present=True, voice_clip=True)))
    add("media_video", facts(
        "media_video", media_fact=media(has_files=True, mimetype="video/mp4", filename="clip.mp4",
                                        size=4096, url_present=True)))
    add("media_document", facts(
        "media_document", message_fact=message("", media_primary_kind="document"),
        media_fact=media(has_files=True, mimetype="application/pdf", filename="report.pdf",
                         size=8192, url_present=True, is_document=True)))
    add("media_document_text_inlined", facts(
        "media_document_text_inlined",
        media_fact=media(has_files=True, mimetype="text/plain", filename="notes.txt", size=2048,
                         url_present=True, is_document=True, text_like_ext=True, decode_ok=True)))
    add("media_document_oversized", facts(
        "media_document_oversized",
        media_fact=media(has_files=True, mimetype="application/pdf", filename="big.pdf",
                         size=DEFAULT_DOCUMENT_MAX_BYTES + 1, url_present=True, is_document=True)))
    add("media_document_unknown_size", facts(
        "media_document_unknown_size",
        media_fact=media(has_files=True, mimetype="application/pdf", filename="x.pdf",
                         size=0, url_present=True, is_document=True)))
    add("media_unresolved_stub", facts(
        "media_unresolved_stub",
        media_fact=media(has_files=True, mimetype="image/png", file_access="check_file_info")))
    add("media_no_url", facts(
        "media_no_url", media_fact=media(has_files=True, mimetype="image/png", size=64)))
    add("media_thread_root_cap", facts(
        "media_thread_root_cap", media_fact=media(has_files=True, mimetype="image/png",
                                                  size=64, url_present=True,
                                                  thread_root_image_count=7)))

    # --- dedupe keys -------------------------------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_seen_in_ttl", facts(
        "dedup_seen_in_ttl", dedup_fact=dedup(seen_at_ms=999_000, now_ms=1_000_000)))
    add("dedup_expired", facts(
        "dedup_expired", dedup_fact=dedup(seen_at_ms=100_000, now_ms=86_500_000)))
    add("dedup_no_team", facts("dedup_no_team", dedup_fact=dedup(team_id="")))
    add("dedup_changed_event_ts", facts(
        "dedup_changed_event_ts",
        dedup_fact=dedup(changed_event_ts="171.000002", is_edit=True, processed_ts=True)))
    add("dedup_already_processed_edit", facts(
        "dedup_already_processed_edit", dedup_fact=dedup(is_edit=True, processed_ts=True)))
    add("dedup_cache_eviction", facts(
        "dedup_cache_eviction",
        dedup_fact=dedup(event_ts="171.000009", cache_size=2, order=["T1:171.000001", "T1:171.000005"])))
    add("dedup_missing_ts", facts("dedup_missing_ts", dedup_fact=dedup(event_ts="")))

    # --- channel/thread identity and reply ts -------------------------------
    add("reply_top_level_thread_root", facts(
        "reply_top_level_thread_root",
        reply_fact=reply(), outbound_fact=outbound(reply_to="171.000001", blocks_available=True)))
    add("reply_real_thread_reply", facts(
        "reply_real_thread_reply",
        reply_fact=reply(ts="171.000009", event_thread_ts="171.000001"),
        outbound_fact=outbound(reply_to="171.000001")))
    add("reply_flat_channel", facts(
        "reply_flat_channel",
        reply_fact=reply(reply_in_thread_config=False, reply_to="171.000001"),
        outbound_fact=outbound(reply_to="171.000001")))
    add("reply_flat_synthetic_root", facts(
        "reply_flat_synthetic_root",
        reply_fact=reply(reply_in_thread_config=False, metadata_thread_id="171.000001",
                         reply_to="171.000001")))
    add("reply_dm_session_per_thread", facts(
        "reply_dm_session_per_thread",
        reply_fact=reply(is_dm=True, channel_id="D01234567"), authz_fact=authz(is_dm=True, is_group=False)))
    add("reply_dm_shared_session", facts(
        "reply_dm_shared_session",
        reply_fact=reply(is_dm=True, channel_id="D01234567", dm_threads_as_sessions=False),
        authz_fact=authz(is_dm=True, is_group=False)))
    add("reply_reaction_no_thread", facts(
        "reply_reaction_no_thread", reply_fact=reply(no_thread_response=True,
                                                      event_thread_ts="171.000001")))
    add("reply_metadata_thread_wins", facts(
        "reply_metadata_thread_wins", reply_fact=reply(metadata_thread_id="171.000002",
                                                        reply_to="171.000004")))

    # --- outbound target resolution / route --------------------------------
    add("outbound_channel", facts(
        "outbound_channel", outbound_fact=outbound(target_ref="C01234567", blocks_available=True)))
    add("outbound_thread_target", facts(
        "outbound_thread_target",
        outbound_fact=outbound(target_ref="C01234567:171.000001")))
    add("outbound_user_id", facts(
        "outbound_user_id", outbound_fact=outbound(target_ref="UALICE1234")))
    add("outbound_mention", facts(
        "outbound_mention", outbound_fact=outbound(target_ref="<@UALICE1234|alice>")))
    add("outbound_username", facts(
        "outbound_username", outbound_fact=outbound(target_ref="@alice")))
    add("outbound_invalid_target", facts(
        "outbound_invalid_target", outbound_fact=outbound(target_ref="not-a-channel")))
    add("outbound_ignored_channel", facts(
        "outbound_ignored_channel", outbound_fact=outbound(ignored_channel=True)))
    add("outbound_not_connected", facts(
        "outbound_not_connected", outbound_fact=outbound(connected=False)))
    add("outbound_slash_ephemeral", facts(
        "outbound_slash_ephemeral", outbound_fact=outbound(slash_context_present=True)))
    add("outbound_stream_final", facts(
        "outbound_stream_final", outbound_fact=outbound(stream_finalizing=True)))
    add("outbound_empty_noop", facts(
        "outbound_empty_noop", outbound_fact=outbound(empty_formatted=True)))
    add("outbound_metadata_team", facts(
        "outbound_metadata_team", outbound_fact=outbound(metadata_team_id="T9", channel_team="T1")))
    add("outbound_single_install_fallback", facts(
        "outbound_single_install_fallback", outbound_fact=outbound(channel_team="")))

    assert len({case["name"] for case in recorded}) == len(recorded)
    return recorded


_FACT_SHAPES = {
    "event": EVENT_KEYS, "message": MESSAGE_KEYS, "authz": AUTHZ_KEYS, "slash": SLASH_KEYS,
    "interaction": INTERACTION_KEYS, "render": RENDER_KEYS, "media": MEDIA_KEYS,
    "dedup": DEDUP_KEYS, "reply": REPLY_KEYS, "outbound": OUTBOUND_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_KEYS, "text": TEXT_KEYS, "authz": AUTHZ_VERDICT_KEYS,
    "slash": SLASH_VERDICT_KEYS, "interaction": INTERACTION_VERDICT_KEYS,
    "render": RENDER_VERDICT_KEYS, "media": MEDIA_VERDICT_KEYS, "dedup": DEDUP_VERDICT_KEYS,
    "reply": REPLY_VERDICT_KEYS, "outbound": OUTBOUND_VERDICT_KEYS,
}


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": (
            "Pure decisions only: Bolt/WebClient calls, slash lanes, scoped secrets, clock, "
            "profile scope binding, files and network are injected facts; no SDK, env, process "
            "state or live adapter is touched."
        ),
        "source": (
            "plugins/platforms/slack/adapter.py + adapter_slash_payload.py + adapter_slash_lane.py "
            "+ block_kit.py + send_targets.py + gateway_env.py + gateway/platforms/helpers.py "
            "+ gateway/AGENTS.md; field mirror rust/hermes_contracts/src/gateway_adapters.rs"
        ),
        "defaults": {
            "dedup_ttl_ms": DEFAULT_DEDUP_TTL_MS,
            "dedup_max": DEFAULT_DEDUP_MAX,
            "processed_ts_max": DEFAULT_PROCESSED_TS_MAX,
            "max_message_length": DEFAULT_MAX_MESSAGE_LENGTH,
            "markdown_block_max": DEFAULT_MARKDOWN_BLOCK_MAX,
            "max_blocks": DEFAULT_MAX_BLOCKS,
            "section_max": DEFAULT_SECTION_MAX,
            "thread_root_image_max": DEFAULT_THREAD_ROOT_IMAGE_MAX,
            "document_max_bytes": DEFAULT_DOCUMENT_MAX_BYTES,
            "text_inject_max_bytes": DEFAULT_TEXT_INJECT_MAX_BYTES,
            "table_max_chars": DEFAULT_TABLE_MAX_CHARS,
            "unfurl_blocks_max_chars": DEFAULT_UNFURL_BLOCKS_MAX_CHARS,
            "allow_bots": DEFAULT_ALLOW_BOTS,
            "require_mention": DEFAULT_REQUIRE_MENTION,
            "reply_in_thread": DEFAULT_REPLY_IN_THREAD,
            "dm_top_level_threads_as_sessions": DEFAULT_DM_THREADS_AS_SESSIONS,
            "allow_bots_values": list(ALLOW_BOTS_VALUES),
            "approval_choices": sorted(APPROVAL_CHOICES),
            "confirm_choices": sorted(CONFIRM_CHOICES),
            "picker_ids": sorted(PICKER_IDS),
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
