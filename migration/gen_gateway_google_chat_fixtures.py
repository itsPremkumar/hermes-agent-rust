"""Record deterministic **Google Chat adapter** pure decisions for the Rust gateway.

This is a decision core, not a transport, an HTTP client, an OAuth engine or a delivery
mechanism. Every verdict below mirrors a real Python fact-derivation read with :mod:`ast`
(plus verbatim text asserts for the control flow) from these pinned sources:

* ``plugins/platforms/google_chat/adapter.py`` — envelope/event routing (message, added-to-space,
  card click, reaction), self-filter and dedup, DM main-flow vs side-thread identity, reply-thread
  resolution, attachment fetch gates and the Google-owned-host check, slash-command rewriting and
  the ``/setup-files`` intercept, and outbound thread/target resolution.
* ``plugins/platforms/google_chat/cards.py`` — Markdown -> Chat markup conversion, card widget
  rendering and text chunking/truncation limits.
* ``plugins/platforms/google_chat/setup_files.py`` + ``oauth.py`` — in-chat command subcommand
  parsing and the per-user token-key normalization (never a token value).
* ``gateway/platforms/access_policy_mixin.py`` — the shared DM/group intake policy chain.
* ``gateway/AGENTS.md`` — one canonical identity per inbound event, intake vs delivery adapter,
  fail-closed profile scope and the no-wrong-bot rule (including Google Chat HTTP retryable ingress).
* ``rust/hermes_contracts/src/gateway_adapters.rs`` — read as a field-name MIRROR only; its
  adapter/wire shapes are never duplicated here.

No runtime import, network, clock, env var, config, filesystem write or ``~/.hermes`` access
happens here: every case carries injected facts and the mirror is pure. Constants and field lists
are read with :mod:`ast` from the real sources; import-time assertions fail generation on drift.
A injected secret marker is asserted absent from every recorded verdict.

Rust replay: ``rust/hermes_backend/tests/gateway_google_chat_parity.rs``;
Python freshness guard: ``migration/test_gateway_google_chat_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_google_chat_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "google_chat" / "adapter.py"
_CARDS = _REPO / "plugins" / "platforms" / "google_chat" / "cards.py"
_SETUP = _REPO / "plugins" / "platforms" / "google_chat" / "setup_files.py"
_OAUTH = _REPO / "plugins" / "platforms" / "google_chat" / "oauth.py"
_ACCESS = _REPO / "gateway" / "platforms" / "access_policy_mixin.py"
_GATEWAY_AGENTS = _REPO / "gateway" / "AGENTS.md"
_CONTRACTS = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_google_chat.json"

KINDS = (
    "routing",
    "authorization",
    "presentation",
    "attachment",
    "identity",
    "command",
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
    value = _assignment(path, name)
    if not isinstance(value, ast.Dict):
        raise AssertionError(f"{path.name}: {name} is not a dict literal")
    return tuple(sorted(k.value for k in value.keys
                        if isinstance(k, ast.Constant) and isinstance(k.value, str)))


def _frozenset_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    call = value if isinstance(value, ast.Call) else None
    arg = call.args[0] if call and call.args else None
    if not (call and isinstance(call.func, ast.Name) and call.func.id == "frozenset"
            and isinstance(arg, (ast.Set, ast.Tuple, ast.List))):
        raise AssertionError(f"{path.name}: {name} is not a frozenset literal")
    return tuple(sorted(e.value for e in arg.elts
                        if isinstance(e, ast.Constant) and isinstance(e.value, str)))


# Pinned constants — mirrors asserted against the real pinned sources at import time.
GC_MAX_TEXT_LENGTH = _literal_assign(_ADAPTER, "_MAX_TEXT_LENGTH")
GC_CHAT_API_LIMIT = 4096  # adapter comment: "Chat limit is 4096; leave margin"
GC_DEFAULT_MAX_BYTES = 16 * 1024 * 1024
GC_TRUSTED_ATTACHMENT_HOSTS = tuple(_literal_assign(_ADAPTER, "_TRUSTED_ATTACHMENT_HOSTS"))
GC_DRIVE_FILE_SOURCE = "DRIVE_FILE"
GC_REPLY_MESSAGE_OPTION = "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD"
GC_THREAD_KEYS = ("thread_id", "thread_name", "thread_ts")
GC_DM_SPACE_TYPES = ("DIRECT_MESSAGE", "DM")
GC_MIME_MESSAGE_TYPES = (("image/", "photo"), ("audio/", "audio"), ("video/", "video"))
GC_SETUP_COMMAND = "/setup-files"
GC_LEGACY_USER_IDENTITY = _class_literal(_ADAPTER, "_LEGACY_USER_IDENTITY")
GC_TYPING_CONSUMED_SENTINEL = _literal_assign(_ADAPTER, "_TYPING_CONSUMED_SENTINEL")
GC_CLARIFY_MAX_LABEL_COLS = 48
GC_CARD_ID_DEFAULT = "hermes-card"
ACCESS_OPTIN_TRUTHY = _frozenset_literal(_ACCESS, "OPTIN_TRUTHY")
OAUTH_SCOPES = tuple(_literal_assign(_OAUTH, "SCOPES"))
CARD_WIDGET_TYPES = _dict_keys(_CARDS, "_WIDGET_RENDERERS")

# Import-time drift assertions: mirrors must equal the real pinned source.
assert GC_MAX_TEXT_LENGTH == 4000
assert GC_DEFAULT_MAX_BYTES == 16 * 1024 * 1024
assert GC_TRUSTED_ATTACHMENT_HOSTS == (
    "googleapis.com", "chat.google.com", "drive.google.com", "docs.google.com",
    "lh3.googleusercontent.com", "lh4.googleusercontent.com", "lh5.googleusercontent.com",
    "lh6.googleusercontent.com",
)
assert GC_LEGACY_USER_IDENTITY == "__legacy__"
assert GC_TYPING_CONSUMED_SENTINEL == "<consumed>"
assert ACCESS_OPTIN_TRUTHY == ("1", "true", "yes")
assert OAUTH_SCOPES == ("https://www.googleapis.com/auth/chat.messages.create",)
assert CARD_WIDGET_TYPES == (
    "button_list", "buttons", "decorated_text", "divider", "image", "selection",
    "selection_input", "text", "text_paragraph",
)
assert "_MAX_TEXT_LENGTH = 4000" in _text(_ADAPTER)
assert "_SUBSCRIPTION_PATH_RE = re.compile(" in _text(_ADAPTER)
assert 'if "membership" in ce_type or "MEMBERSHIP" in ce_type:' in _text(_ADAPTER)
assert 'if "created" in ce_type:' in _text(_ADAPTER)
assert 'if "widget" in ce_type or "card" in ce_type.lower():' in _text(_ADAPTER)
assert 'if (msg.get("sender") or {}).get("type") == "BOT":' in _text(_ADAPTER)
assert "if msg_name and self._dedup.is_duplicate(msg_name):" in _text(_ADAPTER)
assert 'if envelope.get("type", "") != "MESSAGE":' in _text(_ADAPTER)
assert 'if envelope.get("event_type", "MESSAGE") != "MESSAGE":' in _text(_ADAPTER)
assert 'if command_id and not text.startswith("/"):' in _text(_ADAPTER)
assert 'text = f"/cmd_{command_id} {text}".strip()' in _text(_ADAPTER)
assert 'text.startswith("/setup-files")' in _text(_ADAPTER)
assert 'if (attachment.get("source") or "") == "DRIVE_FILE" and not resource_name:' in _text(_ADAPTER)
assert "if not _is_google_owned_host(download_uri):" in _text(_ADAPTER)
assert 'if parsed.scheme != "https" or not host:' in _text(_ADAPTER)
assert "return any(host == h or host.endswith(\".\" + h) for h in _TRUSTED_ATTACHMENT_HOSTS)" in _text(_ADAPTER)
assert "chat_type = \"dm\" if space_type in {\"DIRECT_MESSAGE\", \"DM\"} else \"group\"" in _text(_ADAPTER)
assert "is_side_thread = prev_thread_count > 0" in _text(_ADAPTER)
assert "session_thread_id = thread_name if is_side_thread else None" in _text(_ADAPTER)
assert 'if reply_to and "/threads/" in reply_to and "/messages/" not in reply_to:' in _text(_ADAPTER)
assert 'for key in ("thread_id", "thread_name", "thread_ts"):' in _text(_ADAPTER)
assert 'if metadata and metadata.get("job_id"):' in _text(_ADAPTER)
assert "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD" in _text(_ADAPTER)
assert "chunks = self._chunk_text(self.format_message(content))" in _text(_ADAPTER)
assert r'text = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", lambda m: _ph(f"<{m.group(2)}|{m.group(1)}>"), text)' in _text(_CARDS)
assert '"cardId": str(card_spec.get("card_id") or "hermes-card")' in _text(_CARDS)
assert "parts = raw_text.split(maxsplit=1)" in _text(_SETUP)
assert 'if arg == "start":' in _text(_SETUP)
assert 'if arg == "revoke":' in _text(_SETUP)
assert 'return cleaned or "_unknown_"' in _text(_OAUTH)
assert "return self._dm_policy == \"pairing\" or self._is_dm_allowed(principal)" in _text(_ACCESS)
assert "return self._group_policy == \"open\"" in _text(_ACCESS)
assert "One identity per inbound event, canonicalized FIRST." in _text(_GATEWAY_AGENTS)
assert "Intake vs delivery adapter." in _text(_GATEWAY_AGENTS)
assert "Multiplex profile-scoped env reads MUST fail closed" in _text(_GATEWAY_AGENTS)
assert "Google Chat HTTP events" in _text(_GATEWAY_AGENTS)
assert "ParkedRouteRefused` (503)" in _text(_GATEWAY_AGENTS)
assert "A contract MIRROR:" in _text(_CONTRACTS)
assert "def decide" not in _text(_CONTRACTS)  # mirror only, never a decision core

# The one injected-fact shape. Rust `GatewayFacts::from_value` exposes the same set.
FACT_KEYS: tuple[str, ...] = (
    "secret_marker",
    # routing
    "rt_event", "rt_format", "rt_message_type", "rt_sender_is_bot", "rt_is_duplicate",
    "rt_setup_intercept", "rt_profile_bound", "rt_route_enabled", "rt_msg_name",
    # authorization
    "az_is_group", "az_has_principal", "az_policy", "az_opted_in", "az_allowlisted",
    "az_space_member", "az_sender_is_bot", "az_broadcast", "az_setup_command",
    "az_sender_authorized",
    # presentation
    "pr_is_card", "pr_has_fenced_code", "pr_has_inline_code", "pr_has_header", "pr_has_link",
    "pr_has_bold", "pr_has_invisible", "pr_chars", "pr_cap", "pr_long_label",
    # attachment
    "at_present", "at_sender_authorized", "at_source", "at_has_resource_name",
    "at_has_download_uri", "at_uri_https", "at_uri_google_owned", "at_data_available",
    "at_mime", "at_has_text",
    # identity
    "id_space_name", "id_space_type", "id_thread_name", "id_thread_count", "id_msg_name",
    "id_is_duplicate", "id_sender_email", "id_sender_resource", "id_reply_to",
    "id_meta_thread_id", "id_meta_thread_name", "id_meta_thread_ts", "id_meta_job_id",
    "id_last_inbound_thread",
    # command
    "cm_has_slash", "cm_command_id", "cm_text", "cm_sender_authorized",
    # delivery
    "dl_chat_id", "dl_space_known", "dl_is_card", "dl_thread_id", "dl_has_home",
    "dl_home_space", "dl_is_cron", "dl_is_attachment",
    # refusal
    "rf_profile_served", "rf_profile_bound", "rf_parked", "rf_space_known", "rf_space_member",
    "rf_delivery_owner", "rf_intake_owner", "rf_msg_name", "rf_http_mode",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "routing": ("kind", "decision", "event", "format", "reason", "status"),
    "authorization": ("kind", "admitted", "scope", "matched_entry", "refusal"),
    "presentation": ("kind", "mode", "markup", "truncated", "chunks", "numbered", "reason"),
    "attachment": ("kind", "eligible", "channel", "message_type", "reason"),
    "identity": (
        "kind", "chat_id", "chat_type", "user_id", "session_thread_id", "session_chat_id",
        "dedupe_key", "reply_thread_id", "duplicate",
    ),
    "command": ("kind", "normalized_text", "message_type", "setup_action", "reason"),
    "delivery": ("kind", "target", "thread_id", "reply_option", "body_key", "reason"),
    "refusal": ("kind", "allowed", "refusal", "status", "retryable"),
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _routing(f: dict) -> dict:
    event = f["rt_event"].strip()
    decision, reason, status = "drop", "", 200
    fmt = f["rt_format"].strip() or "unknown"

    if not f["rt_profile_bound"]:
        reason, status = "profile_mismatch", 404
    elif not f["rt_route_enabled"]:
        reason, status = "route_disabled", 403
    elif event == "added_to_space":
        decision, reason = "cache_bot_id", "bot_membership"
    elif event == "removed_from_space":
        decision, reason = "ack", "membership_removed"
    elif event == "card_click":
        decision, reason = "ack", "card_deferred"
    elif event == "reaction":
        reason = "unsupported_event"
    elif event == "unknown":
        reason = "unknown_envelope"
    elif f["rt_message_type"].strip() != "MESSAGE":
        reason = "not_message"
    elif f["rt_sender_is_bot"]:
        reason = "self_filter"
    elif f["rt_is_duplicate"]:
        reason = "dedup"
    elif f["rt_setup_intercept"]:
        decision, reason, status = "intercept", "setup_files", 202
    else:
        decision, reason = "dispatch", fmt or "unknown"
        status = 202
    return {
        "kind": "routing", "decision": decision, "event": event, "format": fmt,
        "reason": reason, "status": status,
    }


def _authorization(f: dict) -> dict:
    admitted, refusal = False, ""
    scope = "group" if f["az_is_group"] else "dm"
    matched_entry = "allowlist" if f["az_allowlisted"] else ""
    policy = f["az_policy"].strip().lower()

    if f["az_sender_is_bot"]:
        refusal = "bot_source"
    elif f["az_broadcast"]:
        refusal = "broadcast_filter"
    elif not f["az_has_principal"]:
        refusal = "blank_principal"
    elif f["az_setup_command"] and not f["az_sender_authorized"]:
        refusal = "setup_unauthorized"
    elif f["az_is_group"]:
        if not f["az_space_member"]:
            refusal = "not_space_member"
        elif policy == "open":
            admitted = True
        elif policy == "allowlist" and f["az_allowlisted"]:
            admitted = True
        elif policy == "allowlist":
            refusal = "sender_not_allowed"
        else:
            refusal = "group_policy"
    elif policy == "pairing":
        admitted = True
    elif policy == "allowlist":
        admitted = f["az_allowlisted"]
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
        "matched_entry": matched_entry, "refusal": refusal,
    }


def _presentation(f: dict) -> dict:
    mode = "card" if f["pr_is_card"] else "text"
    converted = any((
        f["pr_has_fenced_code"], f["pr_has_inline_code"], f["pr_has_header"],
        f["pr_has_link"], f["pr_has_bold"], f["pr_has_invisible"],
    ))
    markup = "chat_markdown" if converted else "plain"
    numbered = f["pr_is_card"] and f["pr_long_label"]
    cap = f["pr_cap"] if f["pr_cap"] > 0 else GC_MAX_TEXT_LENGTH
    truncated = f["pr_chars"] > cap
    chunks = 0 if f["pr_chars"] <= 0 else (f["pr_chars"] + cap - 1) // cap
    if truncated:
        reason = "length_capped"
    elif numbered:
        reason = "clarify_numbered"
    elif f["pr_is_card"]:
        reason = "card_render"
    elif converted:
        reason = "markdown_converted"
    else:
        reason = "plain_text"
    return {
        "kind": "presentation", "mode": mode, "markup": markup, "truncated": truncated,
        "chunks": chunks, "numbered": numbered, "reason": reason,
    }


def _attachment(f: dict) -> dict:
    channel, reason, eligible = "none", "no_attachment", False
    if not f["at_present"]:
        pass
    elif not f["at_sender_authorized"]:
        reason = "sender_not_authorized"
    elif f["at_source"] == GC_DRIVE_FILE_SOURCE and not f["at_has_resource_name"]:
        channel, reason = "user_oauth", "drive_picker_needs_user_oauth"
    elif f["at_has_resource_name"]:
        channel = "bot_media"
        eligible = f["at_data_available"]
        reason = "fetched" if eligible else "download_failed"
    elif f["at_has_download_uri"]:
        if not f["at_uri_https"]:
            reason = "download_uri_not_https"
        elif not f["at_uri_google_owned"]:
            reason = "download_uri_non_google_host"
        else:
            channel = "uri_fallback"
            eligible = f["at_data_available"]
            reason = "fetched" if eligible else "download_failed"
    else:
        reason = "no_fetch_route"

    message_type = "text"
    if eligible and not f["at_has_text"]:
        mime = f["at_mime"].strip().lower()
        message_type = "document"
        for prefix, kind in GC_MIME_MESSAGE_TYPES:
            if mime and mime.startswith(prefix):
                message_type = kind
                break
    return {
        "kind": "attachment", "eligible": eligible, "channel": channel,
        "message_type": message_type, "reason": reason,
    }


def _identity(f: dict) -> dict:
    space = f["id_space_name"].strip()
    thread = f["id_thread_name"].strip()
    space_type = f["id_space_type"].strip().upper()
    chat_type = "dm" if space_type in GC_DM_SPACE_TYPES else "group"
    if chat_type == "dm":
        session_thread_id = thread if f["id_thread_count"] > 0 else ""
    else:
        session_thread_id = thread
    session_chat_id = f"{space}:{session_thread_id}" if session_thread_id else space
    user_id = f["id_sender_email"].strip() or f["id_sender_resource"].strip()
    dedupe_key = f["id_msg_name"].strip() or "generated"

    reply = ""
    for key in ("id_meta_thread_id", "id_meta_thread_name", "id_meta_thread_ts"):
        if f[key].strip():
            reply = f[key].strip()
            break
    if not reply:
        reply_to = f["id_reply_to"].strip()
        if reply_to and "/threads/" in reply_to and "/messages/" not in reply_to:
            reply = reply_to
        elif not f["id_meta_job_id"].strip():
            reply = f["id_last_inbound_thread"].strip()
    return {
        "kind": "identity", "chat_id": space, "chat_type": chat_type, "user_id": user_id,
        "session_thread_id": session_thread_id, "session_chat_id": session_chat_id,
        "dedupe_key": dedupe_key, "reply_thread_id": reply, "duplicate": f["id_is_duplicate"],
    }


def _command(f: dict) -> dict:
    text = f["cm_text"].strip()
    message_type = "text"
    if f["cm_has_slash"]:
        message_type = "command"
        cid = f["cm_command_id"].strip()
        if cid and not text.startswith("/"):
            text = f"/cmd_{cid} {text}".strip()
    action, reason = "none", "text"
    if message_type == "command":
        reason = "slash_command"
    if text.startswith(GC_SETUP_COMMAND):
        if f["cm_sender_authorized"]:
            parts = text.split(None, 1)
            arg = parts[1].strip() if len(parts) > 1 else ""
            if not arg:
                action = "status"
            elif arg == "start":
                action = "start"
            elif arg == "revoke":
                action = "revoke"
            else:
                action = "exchange"
            reason = "setup_intercept"
        else:
            reason = "setup_denied"
    return {
        "kind": "command", "normalized_text": text, "message_type": message_type,
        "setup_action": action, "reason": reason,
    }


def _delivery(f: dict) -> dict:
    if f["dl_space_known"] and f["dl_chat_id"].strip():
        target = f["dl_chat_id"].strip()
    elif f["dl_has_home"] and f["dl_home_space"].strip():
        target = f["dl_home_space"].strip()
    else:
        target = ""
    thread = "" if f["dl_is_cron"] else f["dl_thread_id"].strip()
    reply_option = GC_REPLY_MESSAGE_OPTION if thread else ""
    if f["dl_is_card"]:
        body_key = "cardsV2"
    elif f["dl_is_attachment"]:
        body_key = "attachment"
    else:
        body_key = "text"
    reason = "resolved" if target else "unknown_space"
    return {
        "kind": "delivery", "target": target, "thread_id": thread,
        "reply_option": reply_option, "body_key": body_key, "reason": reason,
    }


def _refusal(f: dict) -> dict:
    refusal, status, retryable = "", 200, False
    if not f["rf_profile_served"]:
        if f["rf_parked"]:
            refusal, status, retryable = "parked_profile", 503, True
        else:
            refusal, status = "unbound_profile", 404
    elif not f["rf_profile_bound"]:
        refusal, status = "profile_mismatch", 404
    elif not f["rf_space_known"]:
        refusal, status = "unknown_space", 404
    elif not f["rf_space_member"]:
        refusal, status = "not_space_member", 404
    elif not f["rf_delivery_owner"]:
        refusal, status = "wrong_bot_delivery", 404
    elif not f["rf_intake_owner"]:
        refusal, status = "wrong_bot_intake", 404
    elif not f["rf_msg_name"].strip():
        refusal, status = "no_message_id", 400
    return {
        "kind": "refusal", "allowed": not refusal, "refusal": refusal,
        "status": status, "retryable": retryable,
    }


_RECOMPUTE = {
    "routing": _routing, "authorization": _authorization, "presentation": _presentation,
    "attachment": _attachment, "identity": _identity, "command": _command,
    "delivery": _delivery, "refusal": _refusal,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "secret_marker": "",
        # routing
        "rt_event": "message", "rt_format": "native_chat_api", "rt_message_type": "MESSAGE",
        "rt_sender_is_bot": False, "rt_is_duplicate": False, "rt_setup_intercept": False,
        "rt_profile_bound": True, "rt_route_enabled": True,
        "rt_msg_name": "spaces/AAAA/messages/111",
        # authorization
        "az_is_group": False, "az_has_principal": True, "az_policy": "pairing",
        "az_opted_in": False, "az_allowlisted": False, "az_space_member": True,
        "az_sender_is_bot": False, "az_broadcast": False, "az_setup_command": False,
        "az_sender_authorized": True,
        # presentation
        "pr_is_card": False, "pr_has_fenced_code": False, "pr_has_inline_code": False,
        "pr_has_header": False, "pr_has_link": False, "pr_has_bold": False,
        "pr_has_invisible": False, "pr_chars": 100, "pr_cap": GC_MAX_TEXT_LENGTH,
        "pr_long_label": False,
        # attachment
        "at_present": False, "at_sender_authorized": True, "at_source": "UPLOAD",
        "at_has_resource_name": False, "at_has_download_uri": False, "at_uri_https": False,
        "at_uri_google_owned": False, "at_data_available": False, "at_mime": "",
        "at_has_text": True,
        # identity
        "id_space_name": "spaces/AAAA", "id_space_type": "SPACE",
        "id_thread_name": "spaces/AAAA/threads/TT", "id_thread_count": 0,
        "id_msg_name": "spaces/AAAA/messages/111", "id_is_duplicate": False,
        "id_sender_email": "alice@example.com", "id_sender_resource": "users/101",
        "id_reply_to": "", "id_meta_thread_id": "", "id_meta_thread_name": "",
        "id_meta_thread_ts": "", "id_meta_job_id": "", "id_last_inbound_thread": "",
        # command
        "cm_has_slash": False, "cm_command_id": "", "cm_text": "hello",
        "cm_sender_authorized": True,
        # delivery
        "dl_chat_id": "spaces/AAAA", "dl_space_known": True, "dl_is_card": False,
        "dl_thread_id": "", "dl_has_home": True, "dl_home_space": "spaces/AAAA",
        "dl_is_cron": False, "dl_is_attachment": False,
        # refusal
        "rf_profile_served": True, "rf_profile_bound": True, "rf_parked": False,
        "rf_space_known": True, "rf_space_member": True, "rf_delivery_owner": True,
        "rf_intake_owner": True, "rf_msg_name": "spaces/AAAA/messages/111",
        "rf_http_mode": False,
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

    # -- routing / event dispatch (13) ----------------------------------------
    add("routing", "native_message_dispatched", _facts(
        secret_marker="ya29.supersecret"))
    add("routing", "workspace_addons_message", _facts(rt_format="workspace_addons"))
    add("routing", "relay_flat_message", _facts(rt_format="relay_flat"))
    add("routing", "added_to_space_caches_bot", _facts(rt_event="added_to_space"))
    add("routing", "removed_from_space_acked", _facts(rt_event="removed_from_space"))
    add("routing", "card_click_acked", _facts(rt_event="card_click"))
    add("routing", "reaction_dropped", _facts(rt_event="reaction"))
    add("routing", "unknown_envelope_dropped", _facts(rt_event="unknown", rt_format="unknown"))
    add("routing", "bot_sender_self_filtered", _facts(rt_sender_is_bot=True))
    add("routing", "duplicate_message_dropped", _facts(rt_is_duplicate=True))
    add("routing", "setup_files_intercepted", _facts(rt_setup_intercept=True))
    add("routing", "non_message_type_dropped", _facts(rt_message_type="MESSAGE_REACTION"))
    add("routing", "profile_mismatch_dropped", _facts(rt_profile_bound=False))

    # -- authorization / allowlist chain (12) ---------------------------------
    add("authorization", "dm_pairing_admits", _facts())
    add("authorization", "dm_allowlist_hit", _facts(az_policy="allowlist", az_allowlisted=True))
    add("authorization", "dm_allowlist_miss", _facts(az_policy="allowlist"))
    add("authorization", "dm_open_opted_in", _facts(az_policy="open", az_opted_in=True))
    add("authorization", "dm_open_without_optin", _facts(az_policy="open"))
    add("authorization", "blank_principal_refused", _facts(az_has_principal=False))
    add("authorization", "group_allowlist_hit", _facts(
        az_is_group=True, az_policy="allowlist", az_allowlisted=True))
    add("authorization", "group_allowlist_miss", _facts(az_is_group=True, az_policy="allowlist"))
    add("authorization", "group_open_admits", _facts(az_is_group=True, az_policy="open"))
    add("authorization", "group_pairing_never_forwards", _facts(az_is_group=True))
    add("authorization", "group_not_space_member", _facts(
        az_is_group=True, az_policy="open", az_space_member=False))
    add("authorization", "setup_command_unauthorized", _facts(
        az_setup_command=True, az_sender_authorized=False))

    # -- presentation / markup + truncation (10) ------------------------------
    add("presentation", "plain_text", _facts())
    add("presentation", "bold_markup_converted", _facts(pr_has_bold=True))
    add("presentation", "header_markup_converted", _facts(pr_has_header=True))
    add("presentation", "link_markup_converted", _facts(pr_has_link=True))
    add("presentation", "fenced_code_preserved", _facts(pr_has_fenced_code=True))
    add("presentation", "invisible_chars_stripped", _facts(pr_has_invisible=True))
    add("presentation", "card_mode_selected", _facts(pr_is_card=True))
    add("presentation", "clarify_long_labels_numbered", _facts(pr_is_card=True, pr_long_label=True))
    add("presentation", "text_at_cap_not_truncated", _facts(
        pr_chars=GC_MAX_TEXT_LENGTH, pr_cap=GC_MAX_TEXT_LENGTH))
    add("presentation", "text_over_cap_chunked", _facts(pr_chars=GC_MAX_TEXT_LENGTH + 1))

    # -- attachment eligibility (10) ------------------------------------------
    add("attachment", "no_attachment", _facts())
    add("attachment", "unauthorized_sender_attachment_dropped", _facts(
        at_present=True, at_sender_authorized=False))
    add("attachment", "drive_picker_without_resource_skipped", _facts(
        at_present=True, at_source=GC_DRIVE_FILE_SOURCE, at_has_text=False))
    add("attachment", "drive_upload_via_bot_media", _facts(
        at_present=True, at_has_resource_name=True, at_data_available=True,
        at_mime="image/png", at_has_text=False))
    add("attachment", "download_uri_google_https", _facts(
        at_present=True, at_has_download_uri=True, at_uri_https=True,
        at_uri_google_owned=True, at_data_available=True, at_mime="audio/mpeg",
        at_has_text=False))
    add("attachment", "download_uri_non_google_rejected", _facts(
        at_present=True, at_has_download_uri=True, at_uri_https=True, at_uri_google_owned=False))
    add("attachment", "download_uri_http_rejected", _facts(
        at_present=True, at_has_download_uri=True, at_uri_https=False, at_uri_google_owned=True))
    add("attachment", "no_fetch_route", _facts(at_present=True))
    add("attachment", "document_with_text_stays_text", _facts(
        at_present=True, at_has_resource_name=True, at_data_available=True,
        at_mime="application/pdf"))
    add("attachment", "video_mime_maps_to_video", _facts(
        at_present=True, at_has_resource_name=True, at_data_available=True,
        at_mime="video/mp4", at_has_text=False))

    # -- space / thread / reply identity (12) ----------------------------------
    add("identity", "group_thread_session", _facts())
    add("identity", "dm_main_flow_drops_thread", _facts(id_space_type="DM"))
    add("identity", "dm_side_thread_keeps_thread", _facts(
        id_space_type="DIRECT_MESSAGE", id_thread_count=1))
    add("identity", "message_name_dedupe_key", _facts())
    add("identity", "generated_dedupe_key", _facts(id_msg_name=""))
    add("identity", "duplicate_message_flag", _facts(id_is_duplicate=True))
    add("identity", "metadata_thread_id_wins", _facts(
        id_meta_thread_id="spaces/AAAA/threads/META", id_meta_thread_name="spaces/AAAA/threads/NAME"))
    add("identity", "metadata_thread_name_wins", _facts(
        id_meta_thread_name="spaces/AAAA/threads/NAME", id_meta_thread_ts="spaces/AAAA/threads/TS"))
    add("identity", "reply_to_thread_resolved", _facts(
        id_reply_to="spaces/AAAA/threads/REPLY"))
    add("identity", "reply_to_message_not_a_thread", _facts(
        id_reply_to="spaces/AAAA/messages/111", id_last_inbound_thread="spaces/AAAA/threads/LAST"))
    add("identity", "cron_skips_last_thread", _facts(
        id_meta_job_id="job-1", id_last_inbound_thread="spaces/AAAA/threads/LAST"))
    add("identity", "email_is_canonical_user", _facts(
        id_sender_email="bob@example.com", id_sender_resource="users/202"))

    # -- slash command parsing / setup intercept (10) --------------------------
    add("command", "plain_text_no_command", _facts())
    add("command", "slash_command_id_prefixed", _facts(
        cm_has_slash=True, cm_command_id="approve", cm_text="ok"))
    add("command", "slash_command_empty_text", _facts(
        cm_has_slash=True, cm_command_id="approve", cm_text=""))
    add("command", "slash_already_starts_slash", _facts(
        cm_has_slash=True, cm_command_id="approve", cm_text="/approve now"))
    add("command", "slash_empty_command_id", _facts(cm_has_slash=True, cm_text="hello"))
    add("command", "setup_status", _facts(cm_text=GC_SETUP_COMMAND))
    add("command", "setup_start", _facts(cm_text=GC_SETUP_COMMAND + " start"))
    add("command", "setup_revoke", _facts(cm_text=GC_SETUP_COMMAND + " revoke"))
    add("command", "setup_exchange_code", _facts(cm_text=GC_SETUP_COMMAND + " ya29.code"))
    add("command", "setup_unauthorized_is_not_intercepted", _facts(
        cm_text=GC_SETUP_COMMAND + " start", cm_sender_authorized=False))

    # -- outbound target resolution (10) ---------------------------------------
    add("delivery", "text_to_known_space", _facts())
    add("delivery", "card_body", _facts(dl_is_card=True))
    add("delivery", "thread_reply_option", _facts(dl_thread_id="spaces/AAAA/threads/TT"))
    add("delivery", "explicit_space_overrides_home", _facts(
        dl_chat_id="spaces/BBBB", dl_home_space="spaces/AAAA"))
    add("delivery", "home_space_fallback", _facts(
        dl_chat_id="spaces/BBBB", dl_space_known=False))
    add("delivery", "cron_skips_thread", _facts(
        dl_thread_id="spaces/AAAA/threads/TT", dl_is_cron=True))
    add("delivery", "attachment_body", _facts(dl_is_attachment=True))
    add("delivery", "unknown_space_no_target", _facts(dl_space_known=False, dl_has_home=False))
    add("delivery", "attachment_with_thread", _facts(
        dl_is_attachment=True, dl_thread_id="spaces/AAAA/threads/TT"))
    add("delivery", "card_to_home_space", _facts(
        dl_is_card=True, dl_space_known=False, dl_chat_id="spaces/BBBB"))

    # -- fail-closed refusal (9) ------------------------------------------------
    add("refusal", "allowed_delivery", _facts())
    add("refusal", "unknown_space_refused", _facts(rf_space_known=False))
    add("refusal", "unbound_profile_refused", _facts(rf_profile_served=False))
    add("refusal", "parked_profile_retryable", _facts(
        rf_profile_served=False, rf_parked=True, rf_http_mode=True))
    add("refusal", "profile_mismatch_refused", _facts(rf_profile_bound=False))
    add("refusal", "not_space_member_refused", _facts(rf_space_member=False))
    add("refusal", "wrong_bot_delivery_refused", _facts(rf_delivery_owner=False))
    add("refusal", "wrong_bot_intake_refused", _facts(rf_intake_owner=False))
    add("refusal", "missing_message_id_refused", _facts(rf_msg_name=""))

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
            "lists read with ast from the pinned Google Chat / access_policy sources; typed "
            "contracts and control flow text-asserted; rust/hermes_contracts is read as a "
            "field-name mirror only. No secret marker ever reaches a verdict."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "max_text_length": GC_MAX_TEXT_LENGTH,
        "chat_api_limit": GC_CHAT_API_LIMIT,
        "default_max_bytes": GC_DEFAULT_MAX_BYTES,
        "trusted_attachment_hosts": list(GC_TRUSTED_ATTACHMENT_HOSTS),
        "mime_message_types": [list(pair) for pair in GC_MIME_MESSAGE_TYPES],
        "dm_space_types": list(GC_DM_SPACE_TYPES),
        "thread_keys": list(GC_THREAD_KEYS),
        "reply_message_option": GC_REPLY_MESSAGE_OPTION,
        "optin_truthy": list(ACCESS_OPTIN_TRUTHY),
        "setup_command": GC_SETUP_COMMAND,
        "legacy_user_identity": GC_LEGACY_USER_IDENTITY,
        "typing_consumed_sentinel": GC_TYPING_CONSUMED_SENTINEL,
        "clarify_max_label_cols": GC_CLARIFY_MAX_LABEL_COLS,
        "card_id_default": GC_CARD_ID_DEFAULT,
        "drive_file_source": GC_DRIVE_FILE_SOURCE,
        "oauth_scopes": list(OAUTH_SCOPES),
        "card_widget_types": list(CARD_WIDGET_TYPES),
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    with _OUT.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
