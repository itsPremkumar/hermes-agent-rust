"""Record the FEISHU adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull config, filesystem, lark_oapi
and network dependencies at import time):

  * `plugins/platforms/feishu/adapter.py` — event dispatch, admission (`_admit`), mention
    map/strip/command translation, outbound `text`/`post` shape, reply-root vs native
    `thread_id`, dedupe TTL and media upload routing.
  * `plugins/platforms/feishu/adapter_synthetic_events.py` — reactions / card clicks as
    synthetic turns, synthetic chat-type fail-closed default and the shared admission gate.
  * `plugins/platforms/feishu/feishu_comment.py` + `feishu_comment_rules.py` — drive-comment
    event filtering, per-document rule fallback, pairing policy and the secondary-profile
    fail-closed refusal; `tools/feishu_doc_tool.py` + `feishu_drive_tool.py` — toolset gating.
  * `gateway/platforms/base.py` — the Feishu reply-anchor rule (thread reply vs message id).
  * `gateway/AGENTS.md`, `plugins/AGENTS.md` — one identity per event, scoped secrets,
    intake-vs-delivery bot and the no-wrong-bot-delivery invariant.

The native decision core is `rust/hermes_backend/src/gateway_feishu.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_feishu_parity.rs`; the freshness guard is
`migration/test_gateway_feishu_parity.py`. It deliberately does NOT duplicate
`gateway_skill_curator.rs` / `gateway_tool_catalog.rs` (other topics) or the small Feishu
text-normalizer slice in `gateway_runtime.rs`.

Everything in the fixture is an injected fact; the Python mirror below is the *same* pure
algorithm as the Rust core. No filesystem write except the fixture, no env, no clock, no
network, no lark SDK, no secrets.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_feishu_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "feishu" / "adapter.py"
_SYNTHETIC = _REPO / "plugins" / "platforms" / "feishu" / "adapter_synthetic_events.py"
_COMMENT = _REPO / "plugins" / "platforms" / "feishu" / "feishu_comment.py"
_RULES = _REPO / "plugins" / "platforms" / "feishu" / "feishu_comment_rules.py"
_DOC_TOOL = _REPO / "tools" / "feishu_doc_tool.py"
_DRIVE_TOOL = _REPO / "tools" / "feishu_drive_tool.py"
_LARK = _REPO / "tools" / "feishu_lark.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_PLUGINS_DOC = _REPO / "plugins" / "AGENTS.md"
_OUT = _REPO / "migration" / "fixtures" / "gateway_feishu.json"

SCHEMA = "hermes-gateway-feishu-v1"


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
    synthetic = _module(_SYNTHETIC)
    comment = _module(_COMMENT)
    rules = _module(_RULES)
    doc_tool = _module(_DOC_TOOL)
    drive_tool = _module(_DRIVE_TOOL)
    lark = _module(_LARK)

    # --- adapter constants / helpers ----------------------------------------
    for name in (
        "_admit", "_allow_group_message", "_require_mention_for", "_mentions_self",
        "_message_mentions_bot", "_post_mentions_bot", "_build_mentions_map",
        "_build_mention_hint", "_strip_edge_self_mentions", "_normalize_feishu_text",
        "_normalize", "_process_inbound_message", "_build_outbound_payload",
        "_resolve_outbound_file_routing", "_resolve_media_message_type",
        "_resolve_normalized_message_type", "_is_duplicate", "_on_message_event",
        "_on_reaction_event", "_on_card_action_trigger", "_on_bot_membership_change",
        "_on_message_read_event", "_send_raw_message", "_is_interactive_operator_authorized",
        "_validate_card_action", "_is_card_action_duplicate",
    ):
        assert name in _all_functions(adapter), f"missing adapter helper {name}"

    assert _assign_literal(adapter, "_FEISHU_DEDUP_TTL_SECONDS") == 86400
    assert _assign_literal(adapter, "_FEISHU_CARD_ACTION_DEDUP_TTL_SECONDS") == 900
    assert _assign_literal(adapter, "_DEFAULT_DEDUP_CACHE_SIZE") == 2048
    assert _assign_literal(adapter, "_FEISHU_IMAGE_UPLOAD_TYPE") == "message"
    assert _assign_literal(adapter, "_FEISHU_FILE_UPLOAD_TYPE") == "stream"
    opus = _assign_literal(adapter, "_FEISHU_OPUS_UPLOAD_EXTENSIONS")
    media_ext = _assign_literal(adapter, "_FEISHU_MEDIA_UPLOAD_EXTENSIONS")
    doc_types = _assign_literal(adapter, "_FEISHU_DOC_UPLOAD_TYPES")
    images = _assign_literal(adapter, "_IMAGE_EXTENSIONS")
    assert opus == {".ogg", ".opus"}
    assert media_ext == {".mp4", ".mov", ".avi", ".m4v"}
    assert doc_types == {
        ".pdf": "pdf", ".doc": "doc", ".docx": "doc", ".xls": "xls",
        ".xlsx": "xls", ".ppt": "ppt", ".pptx": "ppt",
    }
    assert images == {".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp"}
    assert _assign_literal(adapter, "_FEISHU_REPLY_FALLBACK_CODES") == {230011, 231003}
    assert _assign_literal(adapter, "_PREFERRED_LOCALES") == ("zh_cn", "en_us")
    assert _assign_literal(adapter, "FALLBACK_POST_TEXT") == "[Rich text message]"
    assert _assign_literal(adapter, "FALLBACK_FORWARD_TEXT") == "[Merged forward message]"
    assert _assign_literal(adapter, "FALLBACK_SHARE_CHAT_TEXT") == "[Shared chat]"
    assert _assign_literal(adapter, "FALLBACK_INTERACTIVE_TEXT") == "[Interactive message]"
    assert _assign_literal(adapter, "FALLBACK_IMAGE_TEXT") == "[Image]"
    assert _assign_literal(adapter, "FALLBACK_ATTACHMENT_TEXT") == "[Attachment]"
    boundary = _assign_literal(adapter, "_MENTION_BOUNDARY_CHARS")
    terminal = _assign_literal(adapter, "_TRAILING_TERMINAL_PUNCT")
    assert " " in boundary and "," in boundary and "，" in boundary
    assert "!" in terminal and "。" in terminal
    approval_map = _assign_literal(adapter, "_APPROVAL_CHOICE_MAP")
    assert approval_map == {
        "approve_once": "once", "approve_session": "session",
        "approve_always": "always", "deny": "deny",
    }
    assert _contains(adapter, "self_echo") and _contains(adapter, "bots_disabled")
    assert _contains(adapter, "bot_not_mentioned") and _contains(adapter, "group_policy_rejected")
    assert _contains(adapter, "dm_policy_rejected")
    adapter_source = _source(_ADAPTER)
    assert "thread_id = getattr(message, \"thread_id\", None) or None" in adapter_source
    assert "getattr(message, \"parent_id\", None) or getattr(message, \"upper_message_id\", None)" in adapter_source
    assert "reply_in_thread=bool(thread_id)" in adapter_source
    assert "if prefer_post or _MARKDOWN_HINT_RE.search(content):" in adapter_source
    assert "return \"post\", _build_markdown_post_payload(content)" in adapter_source
    assert "return \"text\", json.dumps({\"text\": content}, ensure_ascii=False)" in adapter_source
    assert "require_mention = is_group and require_mention" in adapter_source
    assert '"allowlist"' in adapter_source and '"none"' in adapter_source
    assert '"true"' in adapter_source and '"FEISHU_GROUP_POLICY", "allowlist"' in adapter_source

    # --- synthetic events ----------------------------------------------------
    for name in (
        "_handle_reaction_event", "_handle_card_action_event", "_synthetic_chat_type",
        "_dispatch_synthetic_event", "_admit_synthetic",
    ):
        assert name in _all_functions(synthetic), f"missing synthetic helper {name}"
    assert _contains(synthetic, "reaction:") and _contains(synthetic, "/card ")
    assert 'return "p2p" if' in _source(_SYNTHETIC)
    assert 'else "group"' in _source(_SYNTHETIC)
    assert "require_mention=False" in _source(_SYNTHETIC)

    # --- drive comments / document rules / toolsets --------------------------
    for name in (
        "handle_drive_comment_event", "_handle_drive_comment_event", "parse_drive_comment_event",
        "is_user_allowed", "resolve_rule", "is_user_allowed",
    ):
        assert name in _all_functions(comment) or name in _all_functions(rules), name
    assert _assign_literal(rules, "_VALID_POLICIES") == ("allowlist", "pairing")
    assert "enabled_toolsets" in _source(_COMMENT) and _contains(comment, "feishu_doc")
    assert _contains(comment, "feishu_drive")
    assert "enabled_toolsets=[\"feishu_doc\", \"feishu_drive\"]" in _source(_COMMENT)
    comment_source = _source(_COMMENT)
    assert "unscoped comment event from a secondary profile adapter" in comment_source
    assert "Skipping self-authored event" in comment_source
    assert "Skipping event not addressed to self" in comment_source
    assert "notice_type not in _ALLOWED_NOTICE_TYPES" in comment_source
    assert _assign_literal(comment, "_ALLOWED_NOTICE_TYPES") == {"add_comment", "add_reply"}
    assert _assign_literal(comment, "_NO_REPLY_SENTINEL") == "NO_REPLY"
    rule_source = _source(_RULES)
    assert "exact doc → wiki key → wildcard → top-level → defaults" in rule_source
    assert "_pick(\"enabled\")" in rule_source and "_pick(\"policy\")" in rule_source
    assert "state is keyed per resolved path" in rule_source
    doc_schema = _assign_literal(doc_tool, "FEISHU_DOC_READ_SCHEMA")
    assert doc_schema["name"] == "feishu_doc_read"
    assert doc_schema["parameters"]["required"] == ["doc_token"]
    assert "toolset=\"feishu_doc\"" in _source(_DOC_TOOL)
    def _schema_name(tree: ast.Module, schema_name: str) -> str:
        for node in ast.walk(tree):
            if isinstance(node, ast.Assign) and any(
                isinstance(target, ast.Name) and target.id == schema_name for target in node.targets
            ) and isinstance(node.value, ast.Dict):
                for key, value in zip(node.value.keys, node.value.values):
                    if isinstance(key, ast.Constant) and key.value == "name":
                        assert isinstance(value, ast.Constant)
                        return str(value.value)
        raise AssertionError(f"missing schema {schema_name}")

    for schema_name in (
        "FEISHU_DRIVE_LIST_COMMENTS_SCHEMA", "FEISHU_DRIVE_LIST_REPLIES_SCHEMA",
        "FEISHU_DRIVE_REPLY_SCHEMA", "FEISHU_DRIVE_ADD_COMMENT_SCHEMA",
    ):
        assert _schema_name(drive_tool, schema_name).startswith("feishu_drive_"), schema_name
    assert "toolset=\"feishu_drive\"" in _source(_DRIVE_TOOL)
    assert "current_client.get()" in _source(_LARK) and "default=None" in _source(_LARK)

    # --- gateway invariants --------------------------------------------------
    base_source = _source(_BASE)
    assert 'if platform == "feishu" and thread_id and getattr(event, "reply_to_message_id", None):' in base_source
    assert "return getattr(event, \"reply_to_message_id\", None)" in base_source
    gateway_doc = _source(_GATEWAY_DOC)
    assert "One identity per inbound event, canonicalized FIRST" in gateway_doc
    assert "closed to `None` for a source with no live provenance" in gateway_doc
    assert "never the default bot by heuristic" in gateway_doc
    assert "Multiplex profile-scoped env reads MUST fail closed" in gateway_doc
    assert "Never re-implement the reader in an" in gateway_doc
    plugins_doc = _source(_PLUGINS_DOC)
    assert "Platform adapters" in plugins_doc and "irc`, `feishu` are canonical" in plugins_doc

    return {
        "opus": frozenset(opus),
        "media_ext": frozenset(media_ext),
        "doc_types": doc_types,
        "images": frozenset(images),
        "fallback_codes": frozenset(_assign_literal(adapter, "_FEISHU_REPLY_FALLBACK_CODES")),
        "boundary": frozenset(boundary),
        "terminal": frozenset(terminal),
        "locale": _assign_literal(adapter, "_PREFERRED_LOCALES")[0],
        "topics": ("add_comment", "add_reply"),
    }


CONTRACT = _verify_python_contract()
OPUS = CONTRACT["opus"]
MEDIA_EXT = CONTRACT["media_ext"]
DOC_TYPES = CONTRACT["doc_types"]
IMAGES = CONTRACT["images"]
FALLBACK_CODES = CONTRACT["fallback_codes"]
BOUNDARY = CONTRACT["boundary"]
TERMINAL = CONTRACT["terminal"]
LOCALE = CONTRACT["locale"]
COMMENT_TOOLS = ["feishu_doc", "feishu_drive"]

# Python defaults pinned from adapter.py::_load_settings / feishu_comment_rules.py.
DEFAULT_TTL_MS = 86400 * 1000
DEFAULT_CARD_TTL_MS = 15 * 60 * 1000
DEFAULT_DEDUP_CACHE_SIZE = 2048
DEFAULT_GROUP_POLICY = "allowlist"
DEFAULT_POLICY = "pairing"
DEFAULT_ALLOW_BOTS = "none"
DEFAULT_REQUIRE_MENTION = True
INTERACTIVE_KINDS = ("approval", "update_prompt", "clarify", "picker")
VALID_POLICIES = frozenset({"allowlist", "pairing"})
REFUSAL_REASONS = frozenset({
    "unbound_secondary", "unknown_chat", "unserved_profile", "missing_sender", "self_echo",
    "bots_disabled", "bot_not_mentioned", "group_policy_rejected", "dm_policy_rejected",
    "no_delivery_adapter", "wrong_bot",
})

# --- fact / verdict field order (mirrored by the Rust structs) ---------------
FACT_KEYS = ("event", "message", "outbound", "doc_gate", "reply", "media", "dedup", "profile")
EVENT_KEYS = (
    "kind", "operator_type", "has_message", "has_sender", "sender_id_present", "message_id",
    "chat_id", "emoji", "token", "card_token", "card_token_seen", "card_tag", "card_value_json",
    "approval_route", "operator_open_id", "loop_ready", "chat_known", "chat_mode",
    "dedup_seen", "bot_app_id", "reacted_sender_id",
)
MENTION_KEYS = ("key", "open_id", "user_id", "name", "is_all")
BOT_KEYS = ("open_id", "user_id", "name")
MESSAGE_KEYS = ("raw_type", "raw_text", "mentions", "bot", "inbound_type", "media_urls")
OUTBOUND_KEYS = ("content", "prefer_post", "markdown_hint", "card_kind", "card_template", "has_actions")
DOC_GATE_KEYS = (
    "comment_event", "self_author", "addressed_to_self", "notice_allowed",
    "required_fields_present", "scope_bound", "secondary_unbound", "rule_enabled", "policy",
    "allow_from", "pairing_approved", "user_open_id", "file_type", "file_token", "exact_keys",
    "wildcard_present", "wiki_token", "wiki_keys_present", "sdk_available", "client_bound",
    "comment_tools",
)
REPLY_KEYS = (
    "thread_id", "parent_id", "upper_message_id", "root_id", "message_id",
    "metadata_thread_id", "metadata_reply_to", "reply_to_override", "chat_id", "internal",
    "reply_error_code",
)
MEDIA_KEYS = (
    "file_path", "requested_message_type", "is_voice", "connected", "exists",
    "transcode_available",
)
DEDUP_KEYS = (
    "message_id", "seen_at_ms", "now_ms", "ttl_ms", "cache_size", "order", "card_token",
    "card_token_seen",
)
PROFILE_KEYS = (
    "chat_id", "chat_known", "profile_bound", "is_secondary", "multiplex_active",
    "transport_profile", "runtime_profile", "route_profile", "served_profiles",
    "bot_owner_profile", "delivery_profile_override", "delivery_adapter_present",
    "allow_all_dm", "group_policy", "allowed_users", "admins", "blacklist", "sender_ids",
    "bot_ids", "is_bot", "allow_bots", "require_mention", "has_chat_rule",
    "chat_require_mention", "is_group", "mentioned_bot",
)
VERDICT_KEYS = (
    "routing", "mentions", "shape", "doc_gate", "reply", "media", "dedup", "profile",
    "decision", "reason", "no_wrong_bot_delivery", "prompt_cache_stable",
)
ROUTING_KEYS = (
    "kind", "action", "synthetic_text", "message_type", "drop_reason",
    "synthetic_chat_type", "settles_inline",
)
MENTION_VERDICT_KEYS = (
    "text", "command", "is_command", "hint", "mentions_bot", "dropped", "effective_type",
    "self_names",
)
SHAPE_KEYS = ("msg_type", "reason", "locale", "template", "actions")
DOC_GATE_VERDICT_KEYS = ("allowed", "reason", "match_source", "policy", "toolsets", "wiki_recheck")
REPLY_VERDICT_KEYS = (
    "session_thread_id", "reply_to_message_id", "reply_in_thread", "reply_anchor",
    "effective_reply_to", "receive_id", "receive_id_type", "api", "fallback_to_create",
)
MEDIA_VERDICT_KEYS = ("upload_type", "msg_type", "eligible", "reason")
DEDUP_VERDICT_KEYS = ("key", "duplicate", "reason", "evicted", "retained", "card_duplicate")
PROFILE_VERDICT_KEYS = (
    "admitted", "reason", "chat_type", "delivery_profile", "effective_require_mention",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_feishu.rs
# --------------------------------------------------------------------------- #


def _bot_matches(bot: dict, open_id: str, user_id: str, name: str) -> bool:
    # `_FeishuBotIdentity.matches`: open_id > user_id > name, ids authoritative.
    if open_id and bot["open_id"]:
        return open_id == bot["open_id"]
    if user_id and bot["user_id"]:
        return user_id == bot["user_id"]
    return bool(bot["name"]) and name == bot["name"]


def _normalize_text(text: str, refs: list[dict]) -> str:
    """Port of `_normalize_feishu_text`: placeholder substitution + whitespace folding."""
    by_key = {ref["key"]: ref for ref in refs}
    out: list[str] = []
    index = 0
    while index < len(text):
        if text.startswith("@_user_", index):
            end = index + len("@_user_")
            while end < len(text) and text[end].isdigit() and text[end] in "0123456789":
                end += 1
            if end > index + len("@_user_"):
                ref = by_key.get(text[index:end])
                if ref is None:
                    out.append(" ")
                else:
                    out.append(" @" + (ref["name"] or ref["open_id"] or "user"))
                index = end
                continue
        out.append(text[index])
        index += 1
    cleaned = "".join(out).replace("@_all", "@all")
    cleaned = cleaned.replace("\r\n", "\n").replace("\r", "\n")
    lines: list[str] = []
    for line in cleaned.split("\n"):
        collapsed: list[str] = []
        for char in line:
            if char.isspace():
                if collapsed and collapsed[-1] != " ":
                    collapsed.append(" ")
            else:
                collapsed.append(char)
        candidate = "".join(collapsed).strip()
        if candidate:
            lines.append(candidate)
    return "\n".join(lines).strip()


def _strip_edge_self_mentions(text: str, self_names: list[str]) -> str:
    if not text or not self_names:
        return text
    remaining = text.lstrip()
    while True:
        for name in self_names:
            if not remaining.startswith(name):
                continue
            after = remaining[len(name):]
            if after and after[0] not in BOUNDARY:
                continue
            remaining = after.lstrip()
            break
        else:
            break
    while True:
        end = len(remaining)
        while end > 0 and remaining[end - 1] in TERMINAL:
            end -= 1
        body, tail = remaining[:end], remaining[end:]
        for name in self_names:
            if body.endswith(name):
                remaining = body[: -len(name)].rstrip() + tail
                break
        else:
            return remaining


def _mentions_decision(facts: dict) -> dict:
    bot = facts["bot"]
    refs: list[dict] = []
    self_names: list[str] = []
    hint_parts: list[str] = []
    seen_hints: set[tuple] = set()
    mentions_bot = "@_all" in facts["raw_text"]
    for mention in facts["mentions"]:
        is_self = _bot_matches(bot, mention["open_id"], mention["user_id"], mention["name"])
        is_all = mention["is_all"]
        if is_self or is_all:
            mentions_bot = True
        if is_self:
            self_names.append("@" + (mention["name"] or mention["open_id"] or "user"))
        else:
            signature = (is_all, mention["open_id"], mention["name"])
            if signature not in seen_hints:
                seen_hints.add(signature)
                if is_all:
                    hint_parts.append("@all")
                elif mention["open_id"]:
                    hint_parts.append(
                        (mention["name"] or "unknown") + " (open_id=" + mention["open_id"] + ")"
                    )
                else:
                    hint_parts.append(mention["name"] or "unknown")
        refs.append(mention)
    text = _strip_edge_self_mentions(_normalize_text(facts["raw_text"], refs), self_names)
    hint = "[Mentioned: " + ", ".join(hint_parts) + "]" if hint_parts else ""
    is_command = text.startswith("/")
    rest = text[1:].strip() if is_command else ""
    command = rest.split()[0] if rest else ""
    inbound = facts["inbound_type"]
    if inbound in ("", "text"):
        effective = "command" if is_command else "text"
    else:
        effective = inbound
    dropped = inbound in ("", "text") and not text and not facts["media_urls"]
    return {
        "text": text,
        "command": command,
        "is_command": is_command,
        "hint": hint,
        "mentions_bot": mentions_bot,
        "dropped": dropped,
        "effective_type": effective,
        "self_names": sorted(self_names),
    }


def _routing_decision(facts: dict) -> dict:
    kind = facts["kind"]
    base = {
        "kind": "refuse", "action": "", "synthetic_text": "", "message_type": "",
        "drop_reason": "", "synthetic_chat_type": "", "settles_inline": False,
    }
    chat_type = "p2p" if facts["chat_known"] and facts["chat_mode"] == "p2p" else "group"
    if kind == "message":
        base["kind"] = "message"
        if not facts["has_message"] or not facts["has_sender"] or not facts["sender_id_present"]:
            base["drop_reason"] = "malformed"
        elif facts["dedup_seen"]:
            base["drop_reason"] = "duplicate"
        return base
    if kind in ("reaction_added", "reaction_removed"):
        base["action"] = "added" if kind == "reaction_added" else "removed"
        if facts["operator_type"] in ("bot", "app"):
            base["drop_reason"] = "bot_origin"
        elif not facts["message_id"]:
            base["drop_reason"] = "missing_ids"
        elif not facts["loop_ready"]:
            base["drop_reason"] = "loop_not_ready"
        elif facts["bot_app_id"] and facts["reacted_sender_id"] != facts["bot_app_id"]:
            base["drop_reason"] = "not_our_message"
        else:
            base["kind"] = "reaction"
            base["synthetic_text"] = "reaction:" + base["action"] + ":" + (facts["emoji"] or "UNKNOWN")
            base["message_type"] = "text"
            base["synthetic_chat_type"] = chat_type
        return base
    if kind == "card_action":
        if not facts["operator_open_id"] or not facts["chat_id"]:
            base["drop_reason"] = "missing_ids"
        elif facts["card_token"] and facts["card_token_seen"]:
            base["drop_reason"] = "card_duplicate"
        elif not facts["loop_ready"]:
            base["drop_reason"] = "loop_not_ready"
        elif facts["approval_route"]:
            base["kind"] = "card_action"
            base["settles_inline"] = True
        else:
            base["kind"] = "card_action"
            base["synthetic_text"] = "/card " + (facts["card_tag"] or "button")
            if facts["card_value_json"]:
                base["synthetic_text"] += " " + facts["card_value_json"]
            base["message_type"] = "command"
            base["synthetic_chat_type"] = chat_type
        return base
    if kind in ("chat_member_added", "chat_member_removed"):
        base["kind"] = "chat_member"
        return base
    if kind == "drive_comment":
        base["kind"] = "drive_comment"
        return base
    if kind == "meeting_invite":
        base["kind"] = "meeting_invite"
        return base
    if kind in ("message_read", "message_recalled"):
        base["kind"] = "ignore"
        base["drop_reason"] = "ignored_event"
        return base
    base["drop_reason"] = "unknown_event"
    return base


def _shape_decision(facts: dict) -> dict:
    if facts["card_kind"] in INTERACTIVE_KINDS:
        return {
            "msg_type": "interactive", "reason": "card:" + facts["card_kind"],
            "locale": "", "template": facts["card_template"], "actions": facts["has_actions"],
        }
    if facts["prefer_post"]:
        return {"msg_type": "post", "reason": "prefer_post", "locale": LOCALE, "template": "", "actions": False}
    if facts["markdown_hint"]:
        return {"msg_type": "post", "reason": "markdown_hint", "locale": LOCALE, "template": "", "actions": False}
    return {"msg_type": "text", "reason": "plain_text", "locale": "", "template": "", "actions": False}


def _doc_gate_decision(facts: dict) -> dict:
    def refuse(reason: str, *, match_source: str = "top", policy: str = "pairing") -> dict:
        return {
            "allowed": False, "reason": reason, "match_source": match_source,
            "policy": policy, "toolsets": [], "wiki_recheck": False,
        }

    if not facts["comment_event"]:
        return refuse("not_comment_event")
    if facts["secondary_unbound"]:
        return refuse("unbound_secondary")
    if facts["self_author"]:
        return refuse("self_author")
    if not facts["addressed_to_self"]:
        return refuse("not_addressed")
    if not facts["notice_allowed"]:
        return refuse("bad_notice")
    if not facts["required_fields_present"]:
        return refuse("missing_fields")

    exact_keys = set(facts["exact_keys"])
    key = facts["file_type"] + ":" + facts["file_token"]
    wiki_key = "wiki:" + facts["wiki_token"] if facts["wiki_token"] else ""
    match_source, priority = "top", 2
    if key in exact_keys:
        match_source, priority = "exact:" + key, 0
    elif wiki_key and wiki_key in exact_keys:
        match_source, priority = "exact:" + wiki_key, 0
    elif facts["wildcard_present"]:
        match_source, priority = "wildcard", 1
    wiki_recheck = priority >= 1 and facts["wiki_keys_present"] and bool(facts["wiki_token"])
    if wiki_recheck and wiki_key in exact_keys:
        match_source = "exact:" + wiki_key

    policy = facts["policy"] if facts["policy"] in VALID_POLICIES else DEFAULT_POLICY
    if not facts["rule_enabled"]:
        return refuse("comments_disabled", match_source=match_source, policy=policy)
    allowed_user = facts["user_open_id"] in facts["allow_from"] or (
        policy == "pairing" and facts["user_open_id"] in facts["pairing_approved"]
    )
    if not allowed_user:
        return refuse("user_denied", match_source=match_source, policy=policy)
    if not facts["sdk_available"]:
        return refuse("no_sdk", match_source=match_source, policy=policy)
    if not facts["client_bound"] or not facts["scope_bound"]:
        return refuse("no_client", match_source=match_source, policy=policy)
    return {
        "allowed": True, "reason": "allowed", "match_source": match_source, "policy": policy,
        "toolsets": sorted(set(facts["comment_tools"])), "wiki_recheck": wiki_recheck,
    }


def _reply_decision(facts: dict) -> dict:
    thread = facts["thread_id"]
    reply_to = facts["parent_id"] or facts["upper_message_id"] or facts["root_id"] or ""
    anchor = "" if facts["internal"] else (reply_to if thread and reply_to else facts["message_id"])
    effective = facts["reply_to_override"] or (
        facts["metadata_reply_to"] if facts["metadata_thread_id"] else ""
    )
    chat = facts["chat_id"]
    if effective:
        api, receive_id, receive_id_type = "reply", "", ""
    elif facts["metadata_thread_id"]:
        api, receive_id, receive_id_type = "create", facts["metadata_thread_id"], "thread_id"
    elif chat.startswith("feishu_user_id:"):
        api, receive_id, receive_id_type = "create", chat.split(":", 1)[1], "user_id"
    elif chat.startswith("ou_"):
        api, receive_id, receive_id_type = "create", chat, "open_id"
    else:
        api, receive_id, receive_id_type = "create", chat, "chat_id"
    return {
        "session_thread_id": thread,
        "reply_to_message_id": reply_to,
        "reply_in_thread": bool(thread),
        "reply_anchor": anchor,
        "effective_reply_to": effective,
        "receive_id": receive_id,
        "receive_id_type": receive_id_type,
        "api": api,
        "fallback_to_create": facts["reply_error_code"] in FALLBACK_CODES,
    }


def _media_decision(facts: dict) -> dict:
    path = facts["file_path"]
    ext = "." + path.rsplit(".", 1)[1].lower() if "." in path.rsplit("/", 1)[-1] else ""
    requested = facts["requested_message_type"]
    if not facts["connected"]:
        return {"upload_type": "", "msg_type": "", "eligible": False, "reason": "not_connected"}
    if not facts["exists"]:
        return {"upload_type": "", "msg_type": "", "eligible": False, "reason": "missing_file"}
    if ext in IMAGES and requested == "photo":
        return {"upload_type": "message", "msg_type": "image", "eligible": True, "reason": "image"}
    if ext in OPUS and requested == "audio" and facts["is_voice"]:
        return {"upload_type": "opus", "msg_type": "audio", "eligible": True, "reason": "voice_intent"}
    if ext in OPUS and requested == "audio" and not facts["is_voice"]:
        return {"upload_type": "stream", "msg_type": "file", "eligible": True, "reason": "audio_downgrade"}
    if requested == "audio" and not facts["transcode_available"]:
        return {"upload_type": "stream", "msg_type": "file", "eligible": True, "reason": "audio_no_transcode"}
    if ext in MEDIA_EXT:
        return {"upload_type": "mp4", "msg_type": "media", "eligible": True, "reason": "media_extension"}
    if ext in DOC_TYPES:
        return {"upload_type": DOC_TYPES[ext], "msg_type": "file", "eligible": True, "reason": "doc_extension"}
    return {"upload_type": "stream", "msg_type": "file", "eligible": True, "reason": "file_default"}


def _dedup_decision(facts: dict) -> dict:
    message_id = facts["message_id"]
    order = list(facts["order"])
    if not message_id:
        return {
            "key": "", "duplicate": False, "reason": "missing_id", "evicted": [],
            "retained": sorted(order), "card_duplicate": bool(facts["card_token"] and facts["card_token_seen"]),
        }
    seen = facts["seen_at_ms"]
    ttl = facts["ttl_ms"]
    now = facts["now_ms"]
    if seen is not None and (ttl <= 0 or now - seen < ttl):
        duplicate, reason = True, "seen_in_ttl"
    else:
        duplicate, reason = False, "expired" if seen is not None else "new"
    if message_id in order:
        order.remove(message_id)
    order.append(message_id)
    evicted: list[str] = []
    cache_size = max(0, facts["cache_size"])
    while len(order) > cache_size:
        evicted.append(order.pop(0))
    return {
        "key": message_id, "duplicate": duplicate, "reason": reason, "evicted": evicted,
        "retained": order,
        "card_duplicate": bool(facts["card_token"] and facts["card_token_seen"]),
    }


def _profile_decision(facts: dict) -> dict:
    def refuse(reason: str, *, chat_type: str, delivery_profile: str, effective_mention: bool) -> dict:
        return {
            "admitted": False, "reason": reason, "chat_type": chat_type,
            "delivery_profile": delivery_profile, "effective_require_mention": effective_mention,
        }

    chat_type = "p2p" if facts["chat_known"] and not facts["is_group"] else "group"
    require_mention = facts["is_group"] and (
        facts["chat_require_mention"] if facts["has_chat_rule"] else facts["require_mention"]
    )
    transport = facts["transport_profile"]
    delivery = facts["delivery_profile_override"] or transport or (
        facts["bot_owner_profile"] if facts["bot_owner_profile"] in facts["served_profiles"] else ""
    )
    wrong_bot = bool(delivery) and bool(transport) and delivery != transport
    common = dict(chat_type=chat_type, delivery_profile=delivery, effective_mention=require_mention)

    if facts["is_secondary"] and facts["multiplex_active"] and not facts["profile_bound"]:
        return refuse("unbound_secondary", **common)
    if not facts["chat_known"]:
        return refuse("unknown_chat", **common)
    if facts["route_profile"] and facts["route_profile"] not in facts["served_profiles"]:
        return refuse("unserved_profile", **common)
    sender_ids = set(facts["sender_ids"])
    if not sender_ids:
        return refuse("missing_sender", **common)
    if sender_ids & set(facts["bot_ids"]):
        return refuse("self_echo", **common)
    if facts["is_bot"]:
        if facts["allow_bots"] not in ("mentions", "all"):
            return refuse("bots_disabled", **common)
        if facts["allow_bots"] == "mentions" and not require_mention and not facts["mentioned_bot"]:
            return refuse("bot_not_mentioned", **common)
    if facts["is_group"]:
        if not sender_ids & set(facts["admins"]):
            policy = facts["group_policy"]
            if policy in ("disabled", "admin_only"):
                return refuse("group_policy_rejected", **common)
            if policy not in ("open",) and not facts["is_bot"]:
                if policy == "allowlist" and not (sender_ids & set(facts["allowed_users"])):
                    return refuse("group_policy_rejected", **common)
                if policy == "blacklist" and (sender_ids & set(facts["blacklist"])):
                    return refuse("group_policy_rejected", **common)
                if policy not in ("allowlist", "blacklist") and not (sender_ids & set(facts["allowed_users"])):
                    return refuse("group_policy_rejected", **common)
        if require_mention and not facts["mentioned_bot"]:
            return refuse("group_policy_rejected", **common)
    elif not facts["allow_all_dm"] and facts["allowed_users"] and not (sender_ids & set(facts["allowed_users"])):
        return refuse("dm_policy_rejected", **common)
    if not facts["delivery_adapter_present"]:
        return refuse("no_delivery_adapter", **common)
    if wrong_bot:
        return refuse("wrong_bot", **common)
    return {
        "admitted": True, "reason": "admitted", "chat_type": chat_type,
        "delivery_profile": delivery, "effective_require_mention": require_mention,
    }


def mirror(facts: dict) -> dict:
    routing = _routing_decision(facts["event"])
    mentions = _mentions_decision(facts["message"])
    shape = _shape_decision(facts["outbound"])
    doc_gate = _doc_gate_decision(facts["doc_gate"])
    reply = _reply_decision(facts["reply"])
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
    elif routing["kind"] == "message" and mentions["dropped"]:
        reason = "empty_message"
    elif routing["kind"] == "drive_comment" and not doc_gate["allowed"]:
        reason = "doc_gate:" + doc_gate["reason"]
    elif routing["kind"] in (
        "message", "reaction", "card_action", "drive_comment", "meeting_invite", "chat_member",
    ):
        decision = "accept"
        reason = "accepted"
    else:
        reason = "unknown_event"

    return {
        "routing": routing,
        "mentions": mentions,
        "shape": shape,
        "doc_gate": doc_gate,
        "reply": reply,
        "media": media,
        "dedup": dedup,
        "profile": profile,
        "decision": decision,
        "reason": reason,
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


def mention(key: str = "", open_id: str = "", user_id: str = "", name: str = "", is_all: bool = False) -> dict:
    return {"key": key, "open_id": open_id, "user_id": user_id, "name": name, "is_all": is_all}


def bot(open_id: str = "", user_id: str = "", name: str = "") -> dict:
    return {"open_id": open_id, "user_id": user_id, "name": name}


def event(
    kind: str = "message", *, operator_type: str = "", has_message: bool = True,
    has_sender: bool = True, sender_id_present: bool = True, message_id: str = "om1",
    chat_id: str = "oc1", emoji: str = "", token: str = "", card_token: str = "",
    card_token_seen: bool = False,
    card_tag: str = "button", card_value_json: str = "", approval_route: bool = False,
    operator_open_id: str = "", loop_ready: bool = True, chat_known: bool = True,
    chat_mode: str = "group", dedup_seen: bool = False, bot_app_id: str = "",
    reacted_sender_id: str = "",
) -> dict:
    return {
        "kind": kind, "operator_type": operator_type, "has_message": has_message,
        "has_sender": has_sender, "sender_id_present": sender_id_present,
        "message_id": message_id, "chat_id": chat_id, "emoji": emoji, "token": token,
        "card_token": card_token, "card_token_seen": card_token_seen, "card_tag": card_tag,
        "card_value_json": card_value_json, "approval_route": approval_route,
        "operator_open_id": operator_open_id, "loop_ready": loop_ready,
        "chat_known": chat_known, "chat_mode": chat_mode, "dedup_seen": dedup_seen,
        "bot_app_id": bot_app_id, "reacted_sender_id": reacted_sender_id,
    }


def message(
    raw_text: str = "hello", *, raw_type: str = "text", mentions: list[dict] | None = None,
    bot_fact: dict | None = None, inbound_type: str = "text", media_urls: list[str] | None = None,
) -> dict:
    return {
        "raw_type": raw_type, "raw_text": raw_text, "mentions": list(mentions or []),
        "bot": bot_fact if bot_fact is not None else bot(), "inbound_type": inbound_type,
        "media_urls": list(media_urls or []),
    }


def outbound(
    content: str = "plain answer", *, prefer_post: bool = False, markdown_hint: bool = False,
    card_kind: str = "", card_template: str = "", has_actions: bool = False,
) -> dict:
    return {
        "content": content, "prefer_post": prefer_post, "markdown_hint": markdown_hint,
        "card_kind": card_kind, "card_template": card_template, "has_actions": has_actions,
    }


def doc_gate(
    *, comment_event: bool = False, self_author: bool = False, addressed_to_self: bool = True,
    notice_allowed: bool = True, required_fields_present: bool = True, scope_bound: bool = True,
    secondary_unbound: bool = False, rule_enabled: bool = True, policy: str = DEFAULT_POLICY,
    allow_from: list[str] | None = None, pairing_approved: list[str] | None = None,
    user_open_id: str = "ou_user", file_type: str = "docx", file_token: str = "doc1",
    exact_keys: list[str] | None = None, wildcard_present: bool = False, wiki_token: str = "",
    wiki_keys_present: bool = False, sdk_available: bool = True, client_bound: bool = True,
    comment_tools: list[str] | None = None,
) -> dict:
    return {
        "comment_event": comment_event, "self_author": self_author,
        "addressed_to_self": addressed_to_self, "notice_allowed": notice_allowed,
        "required_fields_present": required_fields_present, "scope_bound": scope_bound,
        "secondary_unbound": secondary_unbound, "rule_enabled": rule_enabled, "policy": policy,
        "allow_from": list(allow_from or []), "pairing_approved": list(pairing_approved or []),
        "user_open_id": user_open_id, "file_type": file_type, "file_token": file_token,
        "exact_keys": list(exact_keys or []), "wildcard_present": wildcard_present,
        "wiki_token": wiki_token, "wiki_keys_present": wiki_keys_present,
        "sdk_available": sdk_available, "client_bound": client_bound,
        "comment_tools": list(comment_tools or COMMENT_TOOLS),
    }


def reply(
    *, thread_id: str = "", parent_id: str = "", upper_message_id: str = "", root_id: str = "",
    message_id: str = "om1", metadata_thread_id: str = "", metadata_reply_to: str = "",
    reply_to_override: str = "", chat_id: str = "oc1", internal: bool = False,
    reply_error_code: int = 0,
) -> dict:
    return {
        "thread_id": thread_id, "parent_id": parent_id, "upper_message_id": upper_message_id,
        "root_id": root_id, "message_id": message_id, "metadata_thread_id": metadata_thread_id,
        "metadata_reply_to": metadata_reply_to, "reply_to_override": reply_to_override,
        "chat_id": chat_id, "internal": internal, "reply_error_code": reply_error_code,
    }


def media(
    file_path: str = "report.pdf", *, requested_message_type: str = "document",
    is_voice: bool = False, connected: bool = True, exists: bool = True,
    transcode_available: bool = True,
) -> dict:
    return {
        "file_path": file_path, "requested_message_type": requested_message_type,
        "is_voice": is_voice, "connected": connected, "exists": exists,
        "transcode_available": transcode_available,
    }


def dedup(
    *, message_id: str = "om1", seen_at_ms: int | None = None, now_ms: int = 1_000_000,
    ttl_ms: int = DEFAULT_TTL_MS, cache_size: int = DEFAULT_DEDUP_CACHE_SIZE,
    order: list[str] | None = None, card_token: str = "", card_token_seen: bool = False,
) -> dict:
    return {
        "message_id": message_id, "seen_at_ms": seen_at_ms, "now_ms": now_ms, "ttl_ms": ttl_ms,
        "cache_size": cache_size, "order": list(order or []), "card_token": card_token,
        "card_token_seen": card_token_seen,
    }


def profile(
    *, chat_id: str = "oc1", chat_known: bool = True, profile_bound: bool = True,
    is_secondary: bool = False, multiplex_active: bool = False,
    transport_profile: str = "default", runtime_profile: str = "default", route_profile: str = "",
    served_profiles: list[str] | None = None, bot_owner_profile: str = "default",
    delivery_profile_override: str = "", delivery_adapter_present: bool = True,
    allow_all_dm: bool = False, group_policy: str = DEFAULT_GROUP_POLICY,
    allowed_users: list[str] | None = None, admins: list[str] | None = None,
    blacklist: list[str] | None = None, sender_ids: list[str] | None = None,
    bot_ids: list[str] | None = None, is_bot: bool = False, allow_bots: str = DEFAULT_ALLOW_BOTS,
    require_mention: bool = DEFAULT_REQUIRE_MENTION, has_chat_rule: bool = False,
    chat_require_mention: bool = False, is_group: bool = False, mentioned_bot: bool = True,
) -> dict:
    return {
        "chat_id": chat_id, "chat_known": chat_known, "profile_bound": profile_bound,
        "is_secondary": is_secondary, "multiplex_active": multiplex_active,
        "transport_profile": transport_profile, "runtime_profile": runtime_profile,
        "route_profile": route_profile,
        "served_profiles": list(served_profiles if served_profiles is not None else ["default"]),
        "bot_owner_profile": bot_owner_profile,
        "delivery_profile_override": delivery_profile_override,
        "delivery_adapter_present": delivery_adapter_present, "allow_all_dm": allow_all_dm,
        "group_policy": group_policy, "allowed_users": list(allowed_users or []),
        "admins": list(admins or []), "blacklist": list(blacklist or []),
        "sender_ids": list(sender_ids if sender_ids is not None else ["ou_user"]),
        "bot_ids": list(bot_ids or []), "is_bot": is_bot, "allow_bots": allow_bots,
        "require_mention": require_mention, "has_chat_rule": has_chat_rule,
        "chat_require_mention": chat_require_mention, "is_group": is_group,
        "mentioned_bot": mentioned_bot,
    }


def facts(
    name: str, *, event_fact: dict | None = None, message_fact: dict | None = None,
    outbound_fact: dict | None = None, doc_fact: dict | None = None, reply_fact: dict | None = None,
    media_fact: dict | None = None, dedup_fact: dict | None = None, profile_fact: dict | None = None,
) -> dict:
    result = {
        "event": event_fact if event_fact is not None else event(),
        "message": message_fact if message_fact is not None else message(),
        "outbound": outbound_fact if outbound_fact is not None else outbound(),
        "doc_gate": doc_fact if doc_fact is not None else doc_gate(),
        "reply": reply_fact if reply_fact is not None else reply(),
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
        assert tuple(expected["routing"]) == ROUTING_KEYS, name
        assert tuple(expected["mentions"]) == MENTION_VERDICT_KEYS, name
        assert tuple(expected["shape"]) == SHAPE_KEYS, name
        assert tuple(expected["doc_gate"]) == DOC_GATE_VERDICT_KEYS, name
        assert tuple(expected["reply"]) == REPLY_VERDICT_KEYS, name
        assert tuple(expected["media"]) == MEDIA_VERDICT_KEYS, name
        assert tuple(expected["dedup"]) == DEDUP_VERDICT_KEYS, name
        assert tuple(expected["profile"]) == PROFILE_VERDICT_KEYS, name
        assert tuple(fact["event"]) == EVENT_KEYS, name
        assert tuple(fact["message"]) == MESSAGE_KEYS, name
        assert tuple(fact["outbound"]) == OUTBOUND_KEYS, name
        assert tuple(fact["doc_gate"]) == DOC_GATE_KEYS, name
        assert tuple(fact["reply"]) == REPLY_KEYS, name
        assert tuple(fact["media"]) == MEDIA_KEYS, name
        assert tuple(fact["dedup"]) == DEDUP_KEYS, name
        assert tuple(fact["profile"]) == PROFILE_KEYS, name
        for row in fact["message"]["mentions"]:
            assert tuple(row) == MENTION_KEYS, name
        assert tuple(fact["message"]["bot"]) == BOT_KEYS, name
        recorded.append({"name": name, "input": fact, "expected": expected})

    self_bot = bot(open_id="ou_bot", user_id="u_bot", name="Hermes")
    self_mention = mention(key="@_user_1", open_id="ou_bot", user_id="u_bot", name="Hermes")

    # --- event routing -------------------------------------------------------
    add("route_message", facts("route_message"))
    add("route_message_malformed", facts(
        "route_message_malformed", event_fact=event(has_sender=False)))
    add("route_message_duplicate", facts(
        "route_message_duplicate", event_fact=event(dedup_seen=True)))
    add("route_reaction_added", facts(
        "route_reaction_added",
        event_fact=event("reaction_added", emoji="Typing", bot_app_id="cli_app",
                         reacted_sender_id="cli_app", chat_mode="p2p"),
        profile_fact=profile(is_group=False)))
    add("route_reaction_removed_group_failclosed", facts(
        "route_reaction_removed_group_failclosed",
        event_fact=event("reaction_removed", emoji="CrossMark", bot_app_id="cli_app",
                         reacted_sender_id="cli_app", chat_known=False, chat_mode="p2p"),
        profile_fact=profile(is_group=False)))
    add("route_reaction_bot_origin", facts(
        "route_reaction_bot_origin",
        event_fact=event("reaction_added", operator_type="bot", emoji="Typing")))
    add("route_reaction_not_our_message", facts(
        "route_reaction_not_our_message",
        event_fact=event("reaction_added", bot_app_id="cli_app", reacted_sender_id="cli_other", emoji="Typing")))
    add("route_card_synthetic_command", facts(
        "route_card_synthetic_command",
        event_fact=event("card_action", operator_open_id="ou_user", card_value_json='{"tag":"go"}')))
    add("route_card_settles_approval", facts(
        "route_card_settles_approval",
        event_fact=event("card_action", operator_open_id="ou_user", approval_route=True)))
    add("route_card_duplicate_token", facts(
        "route_card_duplicate_token",
        event_fact=event("card_action", operator_open_id="ou_user", card_token="token1", card_token_seen=True)))
    add("route_chat_member_added", facts(
        "route_chat_member_added", event_fact=event("chat_member_added")))
    add("route_chat_member_removed", facts(
        "route_chat_member_removed", event_fact=event("chat_member_removed")))
    add("route_read_recall_ignored", facts(
        "route_read_recall_ignored", event_fact=event("message_read")))
    add("route_unknown", facts("route_unknown", event_fact=event("something_else")))

    # --- mention stripping / command translation -----------------------------
    add("mentions_plain", facts("mentions_plain"))
    add("mentions_at_all", facts(
        "mentions_at_all",
        message_fact=message("hi @_all", mentions=[mention(key="@_all", is_all=True)])))
    add("mentions_self_leading", facts(
        "mentions_self_leading",
        message_fact=message("@_user_1 deploy now", mentions=[self_mention], bot_fact=self_bot)))
    add("mentions_self_trailing", facts(
        "mentions_self_trailing",
        message_fact=message("deploy now @_user_1.", mentions=[self_mention], bot_fact=self_bot)))
    add("mentions_self_embedded_survives", facts(
        "mentions_self_embedded_survives",
        message_fact=message("do not @_user_1 again", mentions=[self_mention], bot_fact=self_bot)))
    add("mentions_command_after_strip", facts(
        "mentions_command_after_strip",
        message_fact=message("@_user_1 /deploy prod", mentions=[self_mention], bot_fact=self_bot)))
    add("mentions_pure_self_dropped", facts(
        "mentions_pure_self_dropped",
        message_fact=message("@_user_1", mentions=[self_mention], bot_fact=self_bot)))
    add("mentions_hint_order_and_unknown", facts(
        "mentions_hint_order_and_unknown",
        message_fact=message("hey @_user_2 and @_user_3", mentions=[
            mention(key="@_user_2", open_id="ou_alice", name="Alice"),
            mention(key="@_user_3", name="Bob"),
        ])))
    add("mentions_wrong_bot_not_self", facts(
        "mentions_wrong_bot_not_self",
        message_fact=message("@_user_1 ping", mentions=[self_mention], bot_fact=bot(open_id="ou_other"))))

    # --- card / message shape ------------------------------------------------
    add("shape_plain_text", facts("shape_plain_text"))
    add("shape_markdown_post", facts(
        "shape_markdown_post", outbound_fact=outbound("| a | b |\n| --- | --- |", markdown_hint=True)))
    add("shape_prefer_post_wins", facts(
        "shape_prefer_post_wins",
        outbound_fact=outbound("a long chunk", prefer_post=True, markdown_hint=True)))
    add("shape_interactive_approval", facts(
        "shape_interactive_approval",
        outbound_fact=outbound(card_kind="approval", card_template="blue", has_actions=True)))
    add("shape_interactive_picker", facts(
        "shape_interactive_picker",
        outbound_fact=outbound(card_kind="picker", card_template="green", has_actions=True)))

    # --- document / drive tool gating ----------------------------------------
    add("doc_gate_pairing_approved", facts(
        "doc_gate_pairing_approved",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, pairing_approved=["ou_user"])))
    add("doc_gate_allowlist_denied", facts(
        "doc_gate_allowlist_denied",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, policy="allowlist", allow_from=["ou_admin"])))
    add("doc_gate_wildcard_rule", facts(
        "doc_gate_wildcard_rule",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, wildcard_present=True, allow_from=["ou_user"])))
    add("doc_gate_exact_rule", facts(
        "doc_gate_exact_rule",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, exact_keys=["docx:doc1"], allow_from=["ou_user"])))
    add("doc_gate_wiki_recheck", facts(
        "doc_gate_wiki_recheck",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, wildcard_present=True, wiki_token="wiki1",
                          wiki_keys_present=True, exact_keys=["wiki:wiki1"], allow_from=["ou_user"])))
    add("doc_gate_wiki_recheck_pending", facts(
        "doc_gate_wiki_recheck_pending",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, wildcard_present=True, wiki_token="wiki1",
                          wiki_keys_present=True, allow_from=["ou_user"])))
    add("doc_gate_disabled", facts(
        "doc_gate_disabled",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, rule_enabled=False, allow_from=["ou_user"])))
    add("doc_gate_unbound_secondary", facts(
        "doc_gate_unbound_secondary",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, secondary_unbound=True, allow_from=["ou_user"])))
    add("doc_gate_no_client", facts(
        "doc_gate_no_client",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, client_bound=False, allow_from=["ou_user"])))
    add("doc_gate_bad_notice", facts(
        "doc_gate_bad_notice",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, notice_allowed=False)))
    add("doc_gate_self_author", facts(
        "doc_gate_self_author",
        event_fact=event("drive_comment"),
        doc_fact=doc_gate(comment_event=True, self_author=True)))

    # --- reply-root / thread identity ----------------------------------------
    add("reply_topic_thread_anchor", facts(
        "reply_topic_thread_anchor",
        reply_fact=reply(thread_id="om_thread", parent_id="om_parent", root_id="om_root")))
    add("reply_quote_root_not_topic", facts(
        "reply_quote_root_not_topic",
        reply_fact=reply(parent_id="om_parent", root_id="om_root")))
    add("reply_synthetic_no_anchor", facts(
        "reply_synthetic_no_anchor",
        reply_fact=reply(internal=True, message_id="reaction-token")))
    add("reply_metadata_thread_create", facts(
        "reply_metadata_thread_create",
        reply_fact=reply(metadata_thread_id="om_thread")))
    add("reply_user_id_chat", facts(
        "reply_user_id_chat", reply_fact=reply(chat_id="feishu_user_id:u123", message_id="om1")))
    add("reply_open_id_chat", facts(
        "reply_open_id_chat", reply_fact=reply(chat_id="ou_123", message_id="om1")))
    add("reply_error_fallback", facts(
        "reply_error_fallback",
        reply_fact=reply(thread_id="om_thread", reply_error_code=230011)))

    # --- media upload eligibility --------------------------------------------
    add("media_opus_voice", facts(
        "media_opus_voice",
        media_fact=media("voice.ogg", requested_message_type="audio", is_voice=True)))
    add("media_opus_downgrade", facts(
        "media_opus_downgrade",
        media_fact=media("song.ogg", requested_message_type="audio", is_voice=False)))
    add("media_no_transcode", facts(
        "media_no_transcode",
        media_fact=media("song.mp3", requested_message_type="audio", is_voice=True,
                         transcode_available=False)))
    add("media_video", facts(
        "media_video", media_fact=media("clip.mp4", requested_message_type="media")))
    add("media_document", facts(
        "media_document", media_fact=media("report.docx")))
    add("media_unknown_file", facts(
        "media_unknown_file", media_fact=media("archive.zip")))
    add("media_not_connected", facts(
        "media_not_connected", media_fact=media("photo.png", connected=False)))

    # --- dedupe keys ----------------------------------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_seen_in_ttl", facts(
        "dedup_seen_in_ttl",
        dedup_fact=dedup(seen_at_ms=999_000, now_ms=1_000_000)))
    add("dedup_expired", facts(
        "dedup_expired",
        dedup_fact=dedup(seen_at_ms=100_000, now_ms=86_500_000)))
    add("dedup_cache_eviction", facts(
        "dedup_cache_eviction",
        dedup_fact=dedup(message_id="om_new", cache_size=2, order=["om_old", "om_mid"])))
    add("dedup_card_token", facts(
        "dedup_card_token",
        dedup_fact=dedup(card_token="token1", card_token_seen=True)))

    # --- profile / no wrong-bot delivery -------------------------------------
    add("profile_dm_allowed", facts(
        "profile_dm_allowed", profile_fact=profile(is_group=False, allow_all_dm=True)))
    add("profile_dm_pairing_denied", facts(
        "profile_dm_pairing_denied",
        profile_fact=profile(is_group=False, allowed_users=["ou_admin"])))
    add("profile_self_echo", facts(
        "profile_self_echo", profile_fact=profile(bot_ids=["ou_user"])))
    add("profile_bots_disabled", facts(
        "profile_bots_disabled", profile_fact=profile(is_bot=True, is_group=True)))
    add("profile_group_allowlist_denied", facts(
        "profile_group_allowlist_denied",
        profile_fact=profile(is_group=True, allowed_users=["ou_admin"])))
    add("profile_group_open_allowed", facts(
        "profile_group_open_allowed",
        profile_fact=profile(is_group=True, group_policy="open")))
    add("profile_group_mention_required", facts(
        "profile_group_mention_required",
        profile_fact=profile(is_group=True, group_policy="open", mentioned_bot=False)))
    add("profile_chat_rule_override", facts(
        "profile_chat_rule_override",
        profile_fact=profile(is_group=True, group_policy="open", has_chat_rule=True,
                             chat_require_mention=False, mentioned_bot=False)))
    add("profile_unbound_secondary", facts(
        "profile_unbound_secondary",
        profile_fact=profile(is_secondary=True, multiplex_active=True, profile_bound=False)))
    add("profile_unserved_route", facts(
        "profile_unserved_route",
        profile_fact=profile(route_profile="satellite", served_profiles=["default"])))
    add("profile_unknown_chat", facts(
        "profile_unknown_chat", profile_fact=profile(chat_known=False)))
    add("profile_wrong_bot_delivery", facts(
        "profile_wrong_bot_delivery", profile_fact=profile(delivery_profile_override="satellite")))
    add("profile_no_delivery_adapter", facts(
        "profile_no_delivery_adapter",
        profile_fact=profile(delivery_adapter_present=False)))

    assert len({case["name"] for case in recorded}) == len(recorded)
    return recorded


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": (
            "Pure decisions only: SDK calls, lark client binding, regex hints, chat info "
            "lookups, clock, secrets and filesystem are injected facts; no network, env, "
            "process state or live adapter is touched."
        ),
        "source": (
            "plugins/platforms/feishu/adapter.py + adapter_synthetic_events.py + "
            "feishu_comment.py + feishu_comment_rules.py + tools/feishu_doc_tool.py + "
            "tools/feishu_drive_tool.py + gateway/platforms/base.py + gateway/AGENTS.md"
        ),
        "defaults": {
            "dedup_ttl_ms": DEFAULT_TTL_MS,
            "card_dedup_ttl_ms": DEFAULT_CARD_TTL_MS,
            "dedup_cache_size": DEFAULT_DEDUP_CACHE_SIZE,
            "group_policy": DEFAULT_GROUP_POLICY,
            "comment_policy": DEFAULT_POLICY,
            "allow_bots": DEFAULT_ALLOW_BOTS,
            "require_mention": DEFAULT_REQUIRE_MENTION,
            "interactive_kinds": list(INTERACTIVE_KINDS),
            "locale": LOCALE,
            "comment_tools": COMMENT_TOOLS,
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
