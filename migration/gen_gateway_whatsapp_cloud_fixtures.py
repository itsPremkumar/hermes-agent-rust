"""Record deterministic **WhatsApp Cloud API adapter** pure decisions for the Rust gateway.

This is a decision core, not a transport, a Graph API client, a crypto engine or a delivery
mechanism. Every verdict below mirrors a real Python fact-derivation read with :mod:`ast` (plus
verbatim text asserts for the control flow) from the pinned sources:

* ``plugins/platforms/whatsapp_cloud/adapter.py`` — Graph webhook GET handshake and POST
  ``X-Hub-Signature-256`` admission, ``entry[].changes[].field`` routing, phone-number / WABA
  identity binding, wamid dedup, contentless-envelope and group-shaped refusal, interactive-tap
  routing, per-type media caps, media-id validation, document-text injection and the outbound
  ``/messages`` envelope.
* ``gateway/platforms/whatsapp_common.py`` — shared DM/group intake policy, broadcast filter,
  mention gate and the 4096-char chunk budget.
* ``gateway/platforms/access_policy_mixin.py`` — the strict DM authorization chain (pairing is
  intake-only, open needs an opt-in, allowlist matches a normalized principal).
* ``plugins/platforms/whatsapp_cloud/gateway_env.py`` — the platform's authorization env names.
* ``website/docs/user-guide/messaging/whatsapp-cloud.md`` — the 24-hour customer-service window
  and the fact that message-template support is not implemented (Graph error 131047).
* ``gateway/AGENTS.md`` — one identity per inbound event, intake vs delivery adapter, fail-closed
  profile binding and no-wrong-bot delivery.

No import of the runtime, no network, no clock, no env var, no config, no filesystem write and no
``~/.hermes`` access happens here: every case carries injected facts and the mirror is pure. Field
lists and constants are read with :mod:`ast` from those real sources; import-time assertions fail
generation on drift. Secrets and tokens are never emitted: an injected marker is asserted absent
from every recorded verdict.

Rust replay: ``rust/hermes_backend/tests/gateway_whatsapp_cloud_parity.rs``;
Python freshness guard: ``migration/test_gateway_whatsapp_cloud_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_whatsapp_cloud_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CLOUD_ADAPTER = _REPO / "plugins" / "platforms" / "whatsapp_cloud" / "adapter.py"
_CLOUD_ENV = _REPO / "plugins" / "platforms" / "whatsapp_cloud" / "gateway_env.py"
_CLOUD_DOCS = _REPO / "website" / "docs" / "user-guide" / "messaging" / "whatsapp-cloud.md"
_WA_COMMON = _REPO / "gateway" / "platforms" / "whatsapp_common.py"
_ACCESS = _REPO / "gateway" / "platforms" / "access_policy_mixin.py"
_GATEWAY_AGENTS = _REPO / "gateway" / "AGENTS.md"
_OUT = _REPO / "migration" / "fixtures" / "gateway_whatsapp_cloud.json"

KINDS = (
    "webhook",
    "event",
    "identity",
    "authz",
    "tap",
    "media",
    "shape",
    "target",
)


# --------------------------------------------------------------------------- #
# Read pinned shapes / constants (stdlib only, ast reads)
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


def _set_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    if not isinstance(value, ast.Set):
        raise AssertionError(f"{path.name}: {name} is not a set literal")
    return tuple(sorted(e.value for e in value.elts
                        if isinstance(e, ast.Constant) and isinstance(e.value, str)))


def _frozenset_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    call = value if isinstance(value, ast.Call) else None
    arg = call.args[0] if call and call.args else None
    if not (call and isinstance(call.func, ast.Name) and call.func.id == "frozenset"
            and isinstance(arg, (ast.Set, ast.Tuple, ast.List))):
        raise AssertionError(f"{path.name}: {name} is not a frozenset literal")
    return tuple(sorted(e.value for e in arg.elts
                        if isinstance(e, ast.Constant) and isinstance(e.value, str)))


def _assign_text(path: Path, name: str) -> str:
    found = re.search(rf"^{re.escape(name)}\s*=\s*(.+)$", _text(path), re.MULTILINE)
    if found is None:
        raise AssertionError(f"{path.name}: assignment text {name} not found")
    return found.group(1).split("#", 1)[0].strip()


def _int_expr(node: ast.expr) -> int:
    if isinstance(node, ast.Constant) and isinstance(node.value, int):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        return -_int_expr(node.operand)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mult):
        return _int_expr(node.left) * _int_expr(node.right)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        return _int_expr(node.left) + _int_expr(node.right)
    raise AssertionError(f"unsupported integer expression: {ast.dump(node)}")


def _dict_int_assign(path: Path, name: str) -> dict[str, int]:
    value = _assignment(path, name)
    if not isinstance(value, ast.Dict):
        raise AssertionError(f"{path.name}: {name} is not a dict literal")
    return {
        key.value: _int_expr(item)
        for key, item in zip(value.keys, value.values)
        if isinstance(key, ast.Constant) and isinstance(key.value, str)
    }


def _dict_attr_assign(path: Path, name: str) -> dict[str, str]:
    value = _assignment(path, name)
    if not isinstance(value, ast.Dict):
        raise AssertionError(f"{path.name}: {name} is not a dict literal")
    return {
        key.value: item.attr
        for key, item in zip(value.keys, value.values)
        if isinstance(key, ast.Constant) and isinstance(key.value, str)
        and isinstance(item, ast.Attribute)
    }


def _regex_pattern(path: Path, name: str) -> str:
    value = _assignment(path, name)
    call = value if isinstance(value, ast.Call) else None
    arg = call.args[0] if call and call.args else None
    if not (call and isinstance(call.func, ast.Attribute) and call.func.attr == "compile"
            and isinstance(arg, ast.Constant) and isinstance(arg.value, str)):
        raise AssertionError(f"{path.name}: {name} is not a re.compile literal")
    return arg.value


def _source_of(path: Path, name: str) -> str:
    for node in ast.walk(_tree(path)):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) and node.name == name:
            return ast.get_source_segment(_text(path), node) or ""
    raise AssertionError(f"{path.name}: definition {name} not found")


# Pinned constants — mirrors asserted against the real sources at import time.
CLOUD_API_VERSION = _literal_assign(_CLOUD_ADAPTER, "DEFAULT_API_VERSION")
CLOUD_GRAPH_BASE = _literal_assign(_CLOUD_ADAPTER, "GRAPH_API_BASE")
CLOUD_DEFAULT_HOST = _literal_assign(_CLOUD_ADAPTER, "DEFAULT_WEBHOOK_HOST")
CLOUD_DEFAULT_PORT = _literal_assign(_CLOUD_ADAPTER, "DEFAULT_WEBHOOK_PORT")
CLOUD_DEFAULT_PATH = _literal_assign(_CLOUD_ADAPTER, "DEFAULT_WEBHOOK_PATH")
CLOUD_WEBHOOK_MAX_BODY = 3 * 1024 * 1024
CLOUD_WAMID_DEDUP_SIZE = _literal_assign(_CLOUD_ADAPTER, "WAMID_DEDUP_CACHE_SIZE")
CLOUD_INTERACTIVE_STATE_SIZE = _literal_assign(_CLOUD_ADAPTER, "INTERACTIVE_STATE_CACHE_SIZE")
CLOUD_MEDIA_LIMITS = _dict_int_assign(_CLOUD_ADAPTER, "_MEDIA_SIZE_LIMITS")
CLOUD_DEFAULT_MIME = ast.literal_eval(_assignment(_CLOUD_ADAPTER, "_DEFAULT_MIME"))
CLOUD_MIME_EXT_OVERRIDES = ast.literal_eval(_assignment(_CLOUD_ADAPTER, "_WHATSAPP_MIME_EXTENSION_OVERRIDES"))
CLOUD_INBOUND_MEDIA_KINDS = _set_literal(_CLOUD_ADAPTER, "_INBOUND_MEDIA_KINDS")
CLOUD_CONTENTLESS_KINDS = _set_literal(_CLOUD_ADAPTER, "_CONTENTLESS_KINDS")
CLOUD_TEXT_INJECT_EXTS = _set_literal(_CLOUD_ADAPTER, "_TEXT_INJECT_EXTS")
CLOUD_TEXT_INJECT_CAP = 100 * 1024
CLOUD_MESSAGE_TYPE_BY_KIND = _dict_attr_assign(_CLOUD_ADAPTER, "_MESSAGE_TYPE_BY_KIND")
CLOUD_HTTP_PREFIXES = ast.literal_eval(_assignment(_CLOUD_ADAPTER, "_HTTP_PREFIXES"))
CLOUD_INTERACTIVE_PREFIXES = ("cl:", "appr:", "sc:")
CLOUD_MEDIA_ID_RE_TEXT = r"[A-Za-z0-9._-]+"
CLOUD_PHONE_ALLOW_RE = _regex_pattern(_CLOUD_ADAPTER, "_PHONE_ALLOW_ID_RE")
CLOUD_PHONE_DIGITS_RE = _regex_pattern(_CLOUD_ADAPTER, "_PHONE_ALLOW_ID_DIGITS_RE")
CLOUD_BSUID_RE = _regex_pattern(_CLOUD_ADAPTER, "_BSUID_RE")

WA_MAX_MESSAGE_LENGTH = _class_literal(_WA_COMMON, "MAX_MESSAGE_LENGTH")
WA_TRUTHY = _set_literal(_WA_COMMON, "_TRUTHY")
ACCESS_OPTIN_TRUTHY = _frozenset_literal(_ACCESS, "OPTIN_TRUTHY")
CLOUD_AUTHZ = ast.literal_eval(_assignment(_CLOUD_ENV, "AUTHZ"))
CLOUD_REENGAGEMENT_CODE = 131047
CLOUD_MESSAGES_FIELD = "messages"

# Import-time drift assertions: mirrors must equal the real pinned source.
assert CLOUD_API_VERSION == "v20.0"
assert CLOUD_GRAPH_BASE == "https://graph.facebook.com"
assert CLOUD_DEFAULT_HOST is None
assert (CLOUD_DEFAULT_PORT, CLOUD_DEFAULT_PATH) == (8090, "/whatsapp/webhook")
assert _assign_text(_CLOUD_ADAPTER, "WEBHOOK_MAX_BODY_BYTES") == "3 * 1024 * 1024"
assert CLOUD_WEBHOOK_MAX_BODY == 3 * 1024 * 1024
assert (CLOUD_WAMID_DEDUP_SIZE, CLOUD_INTERACTIVE_STATE_SIZE) == (5000, 1000)
assert CLOUD_MEDIA_LIMITS == {
    "image": 5 * 1024 * 1024, "video": 16 * 1024 * 1024, "audio": 16 * 1024 * 1024,
    "document": 100 * 1024 * 1024, "sticker": 100 * 1024,
}
assert CLOUD_DEFAULT_MIME == {
    "image": "image/jpeg", "video": "video/mp4", "audio": "audio/mpeg",
    "document": "application/octet-stream", "sticker": "image/webp",
}
assert CLOUD_MIME_EXT_OVERRIDES == {
    "audio/ogg": ".ogg", "audio/x-opus+ogg": ".ogg", "audio/opus": ".ogg",
    "audio/mp4": ".m4a", "audio/x-m4a": ".m4a", "image/jpeg": ".jpg",
}
assert CLOUD_INBOUND_MEDIA_KINDS == ("audio", "document", "image", "sticker", "video", "voice")
assert CLOUD_CONTENTLESS_KINDS == ("reaction", "system", "unknown", "unsupported")
assert CLOUD_TEXT_INJECT_EXTS == (
    ".css", ".csv", ".html", ".js", ".json", ".log", ".md", ".py", ".ts", ".txt", ".xml", ".yaml", ".yml",
)
assert _assign_text(_CLOUD_ADAPTER, "_MAX_TEXT_INJECT_BYTES") == "100 * 1024"
assert CLOUD_TEXT_INJECT_CAP == 100 * 1024
assert CLOUD_MESSAGE_TYPE_BY_KIND == {
    "text": "TEXT", "image": "PHOTO", "video": "VIDEO", "audio": "VOICE", "voice": "VOICE",
    "document": "DOCUMENT", "sticker": "PHOTO", "button": "TEXT", "interactive": "TEXT",
    "location": "TEXT", "contacts": "TEXT",
}
assert CLOUD_HTTP_PREFIXES == ("http://", "https://")
assert CLOUD_INTERACTIVE_PREFIXES == ("cl:", "appr:", "sc:")
assert CLOUD_MEDIA_ID_RE_TEXT == r"[A-Za-z0-9._-]+"
assert CLOUD_PHONE_ALLOW_RE == r"^\+?[\d\s().-]+$"
assert CLOUD_PHONE_DIGITS_RE == r"^[1-9][0-9]{5,14}$"
assert CLOUD_BSUID_RE == r"^[A-Z]{2}\.[A-Za-z0-9]{1,128}$"
assert WA_MAX_MESSAGE_LENGTH == 4096
assert WA_TRUTHY == ("1", "on", "true", "yes")
assert ACCESS_OPTIN_TRUTHY == ("1", "true", "yes")
assert CLOUD_AUTHZ == {
    "allowed_users_env": "WHATSAPP_CLOUD_ALLOWED_USERS",
    "allow_all_env": "WHATSAPP_CLOUD_ALLOW_ALL_USERS",
    "allowlist_suppresses_pairing": True,
}

# Verbatim control-flow asserts: fail generation on an ingress/guard change.
_CLOUD_TEXT = _text(_CLOUD_ADAPTER)
assert "if payload.get(\"object\") != \"whatsapp_business_account\":" in _CLOUD_TEXT
assert "if not isinstance(change, dict) or change.get(\"field\") != \"messages\":" in _CLOUD_TEXT
assert "if not self._webhook_identity_matches(entry.get(\"id\"), metadata):" in _CLOUD_TEXT
assert "for status in value.get(\"statuses\") or []:" in _CLOUD_TEXT
assert "if not self._app_secret:" in _CLOUD_TEXT
assert "signature_header = request.headers.get(\"X-Hub-Signature-256\", \"\")" in _CLOUD_TEXT
assert 'if not (self._app_secret and header and header.startswith("sha256=") and (expected_hex := header[7:].strip())):' in _CLOUD_TEXT
assert "return secrets_match(expected_hex.lower(), computed.lower())" in _CLOUD_TEXT
assert "if not self._verify_token:" in _CLOUD_TEXT
assert 'if q.get("hub.mode", "") != "subscribe":' in _CLOUD_TEXT
assert 'if not secrets_match(q.get("hub.verify_token", ""), self._verify_token):' in _CLOUD_TEXT
assert 'if not q.get("hub.challenge", ""):' in _CLOUD_TEXT
assert "if not self._dedup_wamid(wamid):" in _CLOUD_TEXT
assert "if msg_type_str in _CONTENTLESS_KINDS:" in _CLOUD_TEXT
assert "if raw_message.get(\"chat\"):" in _CLOUD_TEXT
assert "if not (sender_id and self._is_dm_allowed(sender_id)):" in _CLOUD_TEXT
assert "parts = button_id.split(\":\", 2)" in _CLOUD_TEXT
assert '_INTERACTIVE_HANDLERS = {"cl:": _handle_clarify_tap, "appr:": _handle_approval_tap, "sc:": _handle_slash_confirm_tap}' in _CLOUD_TEXT
assert "if msg_type_str == \"interactive\" and await self._dispatch_interactive_reply(raw_message, contacts_by_waid):" in _CLOUD_TEXT
assert "if bool(media_id) == bool(media_link):" in _CLOUD_TEXT
assert 'if not re.fullmatch(r"[A-Za-z0-9._-]+", media_id):' in _CLOUD_TEXT
assert "if doc.suffix.lower() not in _TEXT_INJECT_EXTS:" in _CLOUD_TEXT
assert "if file_size > _MAX_TEXT_INJECT_BYTES:" in _CLOUD_TEXT
assert "quoted_from == our_number" in _CLOUD_TEXT
assert "incoming_phone_number_id == self._phone_number_id" in _CLOUD_TEXT
assert "return self._dm_policy == \"pairing\" or self._is_dm_allowed(principal)" in _text(_ACCESS)
assert "reply_to_is_own = bool(reply_to_id and quoted_from and our_number) and quoted_from == our_number" in _CLOUD_TEXT
assert "One identity per inbound event, canonicalized FIRST." in _text(_GATEWAY_AGENTS)
assert "Intake vs delivery adapter." in _text(_GATEWAY_AGENTS)
assert "Multiplex profile-scoped env reads MUST fail closed" in _text(_GATEWAY_AGENTS)
_DOCS_TEXT = _text(_CLOUD_DOCS)
assert f"`{CLOUD_REENGAGEMENT_CODE}`" in _DOCS_TEXT
assert "Message-template support" in _DOCS_TEXT and "not yet implemented" in _DOCS_TEXT
assert "24-hour window" in _DOCS_TEXT

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `CloudFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "secret_marker",
    # Graph webhook GET handshake / POST signature and body admission
    "wh_phase", "wh_verify_token_set", "wh_hub_mode", "wh_hub_token_match",
    "wh_challenge_present", "wh_app_secret_set", "wh_sig_scheme_ok", "wh_sig_hex_present",
    "wh_mac_valid", "wh_body_bytes", "wh_body_cap", "wh_json_object",
    # Cloud event routing
    "ev_object_ok", "ev_change_field", "ev_phone_match", "ev_waba_configured", "ev_waba_match",
    "ev_has_messages", "ev_has_statuses", "ev_message_type", "ev_contentless", "ev_group_shaped",
    "ev_interactive_claimed",
    # wamid dedupe / reply context / phone-number identity
    "id_wamid", "id_wamid_seen", "id_phone_id", "id_context_id", "id_context_from",
    "id_our_number", "id_cached_text_found", "id_cached_text",
    # sender principal + allowlist / DM policy chain
    "sd_sender", "sd_principal", "sd_bsuid", "sd_allow_entries", "sd_wildcard", "sd_policy",
    "sd_opted_in", "sd_allowlisted", "sd_is_tap", "sd_tap_dm_allowed", "sd_broadcast",
    # interactive tap / command routing
    "tp_is_interactive", "tp_button_id", "tp_button_parts", "tp_handler_known", "tp_state_live",
    "tp_dm_allowed", "tp_text", "tp_starts_slash", "tp_caption_command", "tp_broadcast",
    # media caps / media-id validation / injection / send shape
    "md_kind", "md_size", "md_cap", "md_media_id", "md_id_valid", "md_link", "md_source_https",
    "md_upload_has_id", "md_caption", "md_filename", "md_suffix", "md_inject_bytes",
    "md_inject_cap",
    # template vs text shape selection
    "sh_within_window", "sh_template_supported", "sh_template_approved", "sh_template_name",
    "sh_language", "sh_has_components",
    # fail-closed outbound target resolution
    "tg_target", "tg_home_channel", "tg_use_home", "tg_phone_id_set", "tg_token_set",
    "tg_profile_served", "tg_profile_bound", "tg_delivery_owner", "tg_chat_known",
    "tg_broadcast", "tg_target_allowed",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "webhook": ("kind", "phase", "accepted", "status", "refusal", "challenge_echo", "dedup_required"),
    "event": ("kind", "decision", "event_type", "reason", "dispatch_ingest"),
    "identity": (
        "kind", "sender_principal", "session_chat_id", "dedupe_key", "dedupable",
        "reply_to_id", "reply_to_is_own", "reply_text_source", "duplicate",
    ),
    "authz": ("kind", "admitted", "scope", "policy", "matched_entry", "refusal"),
    "tap": ("kind", "process", "handler", "reason", "command", "translated_text", "claimed"),
    "media": (
        "kind", "final_kind", "eligible", "rejected", "reason", "ref", "injected",
        "caption_allowed", "filename_allowed",
    ),
    "shape": ("kind", "shape", "reason", "locale", "components", "graph_code", "quote_allowed", "status"),
    "target": ("kind", "target", "scope", "deliverable", "refusal", "status"),
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _webhook(f: dict) -> dict:
    if f["wh_phase"] == "verify_get":
        if not f["wh_verify_token_set"]:
            accepted, status, refusal, echo, dedup = False, 503, "verify_token_unset", False, False
        elif f["wh_hub_mode"] != "subscribe":
            accepted, status, refusal, echo, dedup = False, 400, "bad_mode", False, False
        elif not f["wh_hub_token_match"]:
            accepted, status, refusal, echo, dedup = False, 403, "verify_token_mismatch", False, False
        elif not f["wh_challenge_present"]:
            accepted, status, refusal, echo, dedup = False, 400, "missing_challenge", False, False
        else:
            accepted, status, refusal, echo, dedup = True, 200, "", True, False
    elif f["wh_phase"] == "webhook_post":
        if f["wh_body_bytes"] > f["wh_body_cap"]:
            accepted, status, refusal, echo, dedup = False, 413, "payload_too_large", False, True
        elif not f["wh_app_secret_set"]:
            accepted, status, refusal, echo, dedup = False, 503, "app_secret_unset", False, True
        elif not (f["wh_sig_scheme_ok"] and f["wh_sig_hex_present"]):
            accepted, status, refusal, echo, dedup = False, 401, "bad_signature_header", False, True
        elif not f["wh_mac_valid"]:
            accepted, status, refusal, echo, dedup = False, 401, "invalid_signature", False, True
        elif not f["wh_json_object"]:
            accepted, status, refusal, echo, dedup = False, 400, "invalid_json", False, True
        else:
            accepted, status, refusal, echo, dedup = True, 200, "", False, True
    else:
        accepted, status, refusal, echo, dedup = False, 400, "unknown_phase", False, False
    return {
        "kind": "webhook", "phase": f["wh_phase"], "accepted": accepted, "status": status,
        "refusal": refusal, "challenge_echo": echo, "dedup_required": dedup,
    }


def _event(f: dict) -> dict:
    raw_type = f["ev_message_type"].strip().lower()
    event_type = raw_type or "unknown"
    if not f["ev_object_ok"]:
        decision, reason, dispatch = "ignore", "non_waba_object", False
    elif f["ev_change_field"] != CLOUD_MESSAGES_FIELD:
        decision, reason, dispatch = "ignore", "non_message_change", False
    elif not f["ev_phone_match"]:
        decision, reason, dispatch = "ignore", "wrong_phone_number", False
    elif f["ev_waba_configured"] and not f["ev_waba_match"]:
        decision, reason, dispatch = "ignore", "wrong_waba", False
    elif not f["ev_has_messages"] and f["ev_has_statuses"]:
        decision, reason, dispatch = "status_log", "status_receipt", False
    elif not f["ev_has_messages"]:
        decision, reason, dispatch = "ignore", "empty_change", False
    elif f["ev_contentless"]:
        decision, reason, dispatch = "drop_contentless", "contentless_envelope", False
    elif f["ev_group_shaped"]:
        decision, reason, dispatch = "drop_group", "group_unsupported", False
    elif event_type == "interactive" and f["ev_interactive_claimed"]:
        decision, reason, dispatch = "claim_interactive", "tap_claimed", False
    else:
        decision, reason, dispatch = "dispatch", "message_ingress", True
    return {
        "kind": "event", "decision": decision, "event_type": event_type,
        "reason": reason, "dispatch_ingest": dispatch,
    }


def _identity(f: dict) -> dict:
    wamid = f["id_wamid"].strip()
    chat = f["sd_sender"].strip()
    reply_id = f["id_context_id"].strip()
    from_id = f["id_context_from"].strip()
    our_number = f["id_our_number"].strip()
    reply_to_is_own = bool(reply_id and from_id and our_number) and from_id == our_number
    reply_text_source = "store" if reply_id and f["id_cached_text_found"] else "none"
    dedupable = bool(wamid)
    return {
        "kind": "identity",
        "sender_principal": f["sd_principal"].strip(),
        "session_chat_id": f"whatsapp_cloud:{f['id_phone_id'].strip()}:{chat}",
        "dedupe_key": wamid,
        "dedupable": dedupable,
        "reply_to_id": reply_id,
        "reply_to_is_own": reply_to_is_own,
        "reply_text_source": reply_text_source,
        "duplicate": dedupable and f["id_wamid_seen"],
    }


def _authz(f: dict) -> dict:
    policy = f["sd_policy"].strip().lower()
    allowlisted = f["sd_allowlisted"] or f["sd_wildcard"]
    matched_entry = "allowlist" if policy == "allowlist" and allowlisted else ""
    scope = "tap" if f["sd_is_tap"] else "dm"
    if f["sd_broadcast"]:
        admitted, refusal = False, "broadcast_filter"
    elif not f["sd_sender"].strip():
        admitted, refusal = False, "blank_principal"
    elif f["sd_is_tap"]:
        admitted, refusal = (True, "") if f["sd_tap_dm_allowed"] else (False, "tap_dm_not_allowed")
    elif policy == "disabled":
        admitted, refusal = False, "dm_disabled"
    elif policy == "pairing":
        admitted, refusal = True, ""
    elif policy == "allowlist":
        admitted, refusal = (True, "") if allowlisted else (False, "sender_not_allowed")
    elif policy == "open":
        admitted, refusal = (True, "") if f["sd_opted_in"] else (False, "dm_not_opted_in")
    else:
        admitted, refusal = False, "dm_policy"
    return {
        "kind": "authz", "admitted": admitted, "scope": scope, "policy": policy,
        "matched_entry": matched_entry, "refusal": refusal,
    }


def _tap(f: dict) -> dict:
    text = f["tp_text"].strip()
    button_id = f["tp_button_id"].strip()
    handler = next((prefix for prefix in CLOUD_INTERACTIVE_PREFIXES
                    if f["tp_handler_known"] and button_id.startswith(prefix)), "")
    if f["tp_broadcast"]:
        process, claimed, reason = False, False, "broadcast"
    elif not f["tp_is_interactive"]:
        process, claimed, reason = True, False, "dm_text"
    elif not button_id:
        process, claimed, reason = True, False, "blank_button_id"
    elif not f["tp_dm_allowed"]:
        process, claimed, reason = False, True, "tap_unauthorized"
    elif not handler or f["tp_button_parts"] != 3:
        process, claimed, reason = True, False, "tap_text_fallback"
    elif not f["tp_state_live"]:
        process, claimed, reason = True, False, "tap_stale_fallback"
    else:
        process, claimed, reason = False, True, "tap_claimed"
    translated = text if process else ""
    command = process and (translated.startswith("/") or f["tp_caption_command"])
    return {
        "kind": "tap", "process": process, "handler": handler, "reason": reason,
        "command": command, "translated_text": translated, "claimed": claimed,
    }


def _media(f: dict) -> dict:
    kind = f["md_kind"].strip().lower() or "document"
    cap = f["md_cap"] if f["md_cap"] > 0 else CLOUD_MEDIA_LIMITS["document"]
    if f["md_size"] > cap:
        rejected, reason = True, "file_too_large"
    elif f["md_media_id"].strip() and f["md_link"].strip():
        rejected, reason = True, "exactly_one_ref"
    else:
        rejected, reason = False, ""
    if not rejected and f["md_source_https"] and f["md_link"].strip():
        ref = "link"
    elif not rejected and f["md_upload_has_id"] and f["md_id_valid"] and f["md_media_id"].strip():
        ref = "id"
    else:
        ref = "none"
    eligible = not rejected and ref != "none"
    suffix_ok = f["md_suffix"].strip().lower() in CLOUD_TEXT_INJECT_EXTS
    injected = eligible and kind == "document" and suffix_ok and f["md_inject_bytes"] <= f["md_inject_cap"]
    caption_allowed = kind in ("image", "video", "document") and bool(f["md_caption"].strip())
    filename_allowed = kind == "document" and bool(f["md_filename"].strip())
    return {
        "kind": "media", "final_kind": kind, "eligible": eligible, "rejected": rejected,
        "reason": reason, "ref": ref, "injected": injected,
        "caption_allowed": caption_allowed, "filename_allowed": filename_allowed,
    }


def _shape(f: dict) -> dict:
    if f["sh_within_window"]:
        shape, reason, status, quote = "text", "customer_service_window", 200, True
    elif not f["sh_template_supported"]:
        shape, reason, status, quote = "refused", "template_not_implemented", 0, False
    elif not f["sh_template_name"].strip():
        shape, reason, status, quote = "refused", "template_missing_name", 0, False
    elif not f["sh_template_approved"]:
        shape, reason, status, quote = "refused", "template_not_approved", 0, False
    else:
        shape, reason, status, quote = "template", "reengagement_template", 200, False
    return {
        "kind": "shape", "shape": shape, "reason": reason,
        "locale": f["sh_language"].strip() if shape == "template" else "",
        "components": bool(f["sh_has_components"]) if shape == "template" else False,
        "graph_code": CLOUD_REENGAGEMENT_CODE if shape == "refused" else 0,
        "quote_allowed": quote, "status": status,
    }


def _target(f: dict) -> dict:
    if not (f["tg_phone_id_set"] and f["tg_token_set"]):
        target, scope, refusal, status = "", "", "unconfigured", 503
    elif not f["tg_profile_served"]:
        target, scope, refusal, status = "", "", "unbound_profile", 404
    elif not f["tg_profile_bound"]:
        target, scope, refusal, status = "", "", "profile_mismatch", 404
    elif not f["tg_delivery_owner"]:
        target, scope, refusal, status = "", "", "wrong_bot_delivery", 404
    elif f["tg_broadcast"]:
        target, scope, refusal, status = "", "", "broadcast_target", 403
    elif not f["tg_chat_known"]:
        target, scope, refusal, status = "", "", "unknown_chat", 404
    elif not f["tg_target_allowed"]:
        target, scope, refusal, status = "", "", "target_not_allowed", 403
    else:
        target = f["tg_home_channel"].strip() if f["tg_use_home"] else f["tg_target"].strip()
        scope = "home" if f["tg_use_home"] else "chat"
        refusal = "" if target else "empty_target"
        status = 200 if target else 400
    return {
        "kind": "target", "target": target, "scope": scope,
        "deliverable": not refusal, "refusal": refusal, "status": status,
    }


_RECOMPUTE = {
    "webhook": _webhook, "event": _event, "identity": _identity, "authz": _authz,
    "tap": _tap, "media": _media, "shape": _shape, "target": _target,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _norm_allow(entry: str) -> str:
    bare = entry.split("@", 1)[0].strip()
    if re.fullmatch(CLOUD_PHONE_ALLOW_RE, bare):
        digits = re.sub(r"\D", "", bare)
        if re.fullmatch(CLOUD_PHONE_DIGITS_RE, digits):
            return digits
    return bare if re.fullmatch(CLOUD_BSUID_RE, bare) else entry.strip()


def _strict_dm_allowed(policy: str, allowlisted: bool, opted_in: bool) -> bool:
    if policy == "allowlist":
        return allowlisted
    return policy == "open" and opted_in


def _facts(**overrides: Any) -> dict:
    sender = "14155550123@s.whatsapp.net"
    allow_entries = ["14155550123", "14155550124"]
    principal = _norm_allow(sender)
    base: dict[str, Any] = {
        "secret_marker": "",
        # webhook
        "wh_phase": "webhook_post", "wh_verify_token_set": True, "wh_hub_mode": "subscribe",
        "wh_hub_token_match": True, "wh_challenge_present": True, "wh_app_secret_set": True,
        "wh_sig_scheme_ok": True, "wh_sig_hex_present": True, "wh_mac_valid": True,
        "wh_body_bytes": 2048, "wh_body_cap": CLOUD_WEBHOOK_MAX_BODY, "wh_json_object": True,
        # event
        "ev_object_ok": True, "ev_change_field": "messages", "ev_phone_match": True,
        "ev_waba_configured": False, "ev_waba_match": True, "ev_has_messages": True,
        "ev_has_statuses": False, "ev_message_type": "text", "ev_contentless": False,
        "ev_group_shaped": False, "ev_interactive_claimed": False,
        # identity
        "id_wamid": "wamid.01ABC", "id_wamid_seen": False, "id_phone_id": "1234567890",
        "id_context_id": "", "id_context_from": "", "id_our_number": "14155550100",
        "id_cached_text_found": False, "id_cached_text": "",
        # sender / policy
        "sd_sender": sender, "sd_principal": principal,
        "sd_bsuid": bool(re.fullmatch(CLOUD_BSUID_RE, sender.split("@", 1)[0].strip())),
        "sd_allow_entries": list(allow_entries), "sd_wildcard": False, "sd_policy": "open",
        "sd_opted_in": True, "sd_allowlisted": True, "sd_is_tap": False,
        "sd_tap_dm_allowed": True, "sd_broadcast": False,
        # tap
        "tp_is_interactive": False, "tp_button_id": "", "tp_button_parts": 0,
        "tp_handler_known": False, "tp_state_live": True, "tp_dm_allowed": True,
        "tp_text": "hello", "tp_starts_slash": False, "tp_caption_command": False,
        "tp_broadcast": False,
        # media
        "md_kind": "image", "md_size": 1024, "md_cap": CLOUD_MEDIA_LIMITS["image"],
        "md_media_id": "media-01", "md_id_valid": True, "md_link": "", "md_source_https": False,
        "md_upload_has_id": True, "md_caption": "", "md_filename": "", "md_suffix": "",
        "md_inject_bytes": 0, "md_inject_cap": CLOUD_TEXT_INJECT_CAP,
        # shape
        "sh_within_window": True, "sh_template_supported": False, "sh_template_approved": False,
        "sh_template_name": "", "sh_language": "en", "sh_has_components": False,
        # target
        "tg_target": "14155550123", "tg_home_channel": "14155550100", "tg_use_home": False,
        "tg_phone_id_set": True, "tg_token_set": True, "tg_profile_served": True,
        "tg_profile_bound": True, "tg_delivery_owner": True, "tg_chat_known": True,
        "tg_broadcast": False, "tg_target_allowed": True,
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    changed = set(overrides)
    base.update(overrides)
    if "sd_principal" not in changed:
        base["sd_principal"] = _norm_allow(base["sd_sender"])
    if "sd_bsuid" not in changed:
        bare = base["sd_sender"].split("@", 1)[0].strip()
        base["sd_bsuid"] = bool(re.fullmatch(CLOUD_BSUID_RE, bare))
    if "sd_allowlisted" not in changed:
        principal = base["sd_principal"]
        entries = base["sd_allow_entries"]
        base["sd_allowlisted"] = base["sd_wildcard"] or any(_norm_allow(e) == principal for e in entries)
    if "sd_tap_dm_allowed" not in changed:
        base["sd_tap_dm_allowed"] = _strict_dm_allowed(
            base["sd_policy"], base["sd_allowlisted"] or base["sd_wildcard"], base["sd_opted_in"])
    if "ev_contentless" not in changed:
        base["ev_contentless"] = base["ev_message_type"].strip().lower() in CLOUD_CONTENTLESS_KINDS
    if "tp_button_parts" not in changed:
        base["tp_button_parts"] = len(base["tp_button_id"].split(":", 2))
    if "tp_handler_known" not in changed:
        base["tp_handler_known"] = any(base["tp_button_id"].startswith(p) for p in CLOUD_INTERACTIVE_PREFIXES)
    if "md_cap" not in changed:
        base["md_cap"] = CLOUD_MEDIA_LIMITS.get(base["md_kind"], CLOUD_MEDIA_LIMITS["document"])
    if "md_id_valid" not in changed:
        base["md_id_valid"] = bool(re.fullmatch(CLOUD_MEDIA_ID_RE_TEXT, str(base["md_media_id"]).strip()))
    assert set(base) == set(FACT_KEYS), ("facts", set(base) ^ set(FACT_KEYS))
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

    # ── Graph webhook handshake + signature (12) ────────────────────────────────
    add("webhook", "verify_get_handshake_ok", _facts(
        wh_phase="verify_get", secret_marker="EAAverifysecret"))
    add("webhook", "verify_get_no_token", _facts(wh_phase="verify_get", wh_verify_token_set=False))
    add("webhook", "verify_get_bad_mode", _facts(wh_phase="verify_get", wh_hub_mode="unsubscribe"))
    add("webhook", "verify_get_token_mismatch", _facts(wh_phase="verify_get", wh_hub_token_match=False))
    add("webhook", "verify_get_missing_challenge", _facts(
        wh_phase="verify_get", wh_challenge_present=False))
    add("webhook", "post_hmac_accepted", _facts(secret_marker="EAAsupersecrettoken"))
    add("webhook", "post_oversize_body", _facts(
        wh_body_bytes=CLOUD_WEBHOOK_MAX_BODY + 1))
    add("webhook", "post_no_app_secret", _facts(wh_app_secret_set=False))
    add("webhook", "post_bad_signature_header", _facts(wh_sig_hex_present=False))
    add("webhook", "post_wrong_signature_scheme", _facts(wh_sig_scheme_ok=False))
    add("webhook", "post_invalid_mac", _facts(wh_mac_valid=False))
    add("webhook", "post_invalid_json", _facts(wh_json_object=False))

    # ── Cloud event routing (12) ────────────────────────────────────────────────
    add("event", "waba_text_dispatched", _facts())
    add("event", "non_waba_object_ignored", _facts(ev_object_ok=False))
    add("event", "template_status_update_ignored", _facts(ev_change_field="template_status_update"))
    add("event", "wrong_phone_number_ignored", _facts(ev_phone_match=False))
    add("event", "wrong_waba_ignored", _facts(ev_waba_configured=True, ev_waba_match=False))
    add("event", "status_receipt_logged", _facts(
        ev_has_messages=False, ev_has_statuses=True, ev_message_type="status"))
    add("event", "empty_change_ignored", _facts(ev_has_messages=False))
    add("event", "reaction_contentless_dropped", _facts(ev_message_type="reaction"))
    add("event", "system_contentless_dropped", _facts(ev_message_type="system"))
    add("event", "group_shaped_dropped", _facts(ev_group_shaped=True))
    add("event", "button_tap_claimed", _facts(
        ev_message_type="interactive", ev_interactive_claimed=True))
    add("event", "interactive_unclaimed_dispatched", _facts(
        ev_message_type="interactive", ev_interactive_claimed=False))

    # ── sender identity / dedupe / reply context (11) ───────────────────────────
    add("identity", "phone_digits_principal", _facts())
    add("identity", "bsuid_exact_principal", _facts(
        sd_sender="AE.abc123@lid", sd_principal="AE.abc123", sd_bsuid=True))
    add("identity", "dedupe_on_wamid", _facts())
    add("identity", "blank_wamid_not_dedupable", _facts(id_wamid="  "))
    add("identity", "duplicate_wamid_flagged", _facts(id_wamid_seen=True))
    add("identity", "reply_context_resolved", _facts(
        id_context_id="wamid.old", id_cached_text_found=True, id_cached_text="old reply"))
    add("identity", "reply_to_own_number", _facts(
        id_context_id="wamid.own", id_context_from="14155550100"))
    add("identity", "reply_to_other_number", _facts(
        id_context_id="wamid.other", id_context_from="14155550999"))
    add("identity", "missing_cached_reply_text", _facts(id_context_id="wamid.missing"))
    add("identity", "session_scoped_to_phone_id", _facts(id_phone_id="9876543210"))
    add("identity", "empty_phone_id_scope", _facts(id_phone_id=""))

    # ── sender authorization chain (12) ─────────────────────────────────────────
    add("authz", "dm_open_opted_in", _facts())
    add("authz", "dm_open_without_optin", _facts(sd_opted_in=False))
    add("authz", "dm_allowlist_hit", _facts(sd_policy="allowlist", sd_allowlisted=True))
    add("authz", "dm_allowlist_miss", _facts(sd_policy="allowlist", sd_allowlisted=False))
    add("authz", "dm_wildcard_hit", _facts(
        sd_policy="allowlist", sd_allowlisted=False, sd_wildcard=True))
    add("authz", "dm_disabled", _facts(sd_policy="disabled", sd_opted_in=False))
    add("authz", "dm_pairing_intake_only", _facts(
        sd_policy="pairing", sd_opted_in=False, sd_tap_dm_allowed=False))
    add("authz", "blank_sender_refused", _facts(sd_sender="  ", sd_principal=""))
    add("authz", "broadcast_refused", _facts(sd_broadcast=True))
    add("authz", "tap_strict_gate_ok", _facts(sd_is_tap=True))
    add("authz", "tap_strict_gate_refused", _facts(
        sd_is_tap=True, sd_policy="pairing", sd_tap_dm_allowed=False))
    add("authz", "bsuid_allowlist_exact", _facts(
        sd_sender="AE.abc123@lid", sd_principal="AE.abc123", sd_bsuid=True,
        sd_policy="allowlist", sd_allowlisted=True))

    # ── interactive tap / command routing (11) ──────────────────────────────────
    add("tap", "dm_text_processed", _facts())
    add("tap", "slash_command", _facts(tp_text="/approve ok", tp_starts_slash=True))
    add("tap", "document_caption_command", _facts(
        tp_text="run /status", tp_caption_command=True))
    add("tap", "clarify_tap_claimed", _facts(
        tp_is_interactive=True, tp_button_id="cl:abc:1"))
    add("tap", "approval_tap_claimed", _facts(
        tp_is_interactive=True, tp_button_id="appr:xyz:approve"))
    add("tap", "slash_confirm_tap_claimed", _facts(
        tp_is_interactive=True, tp_button_id="sc:once:def"))
    add("tap", "unknown_prefix_text_fallback", _facts(
        tp_is_interactive=True, tp_button_id="plugin:abc:1", tp_handler_known=False))
    add("tap", "stale_state_text_fallback", _facts(
        tp_is_interactive=True, tp_button_id="cl:abc:1", tp_state_live=False))
    add("tap", "unauthorized_tap_claimed", _facts(
        tp_is_interactive=True, tp_button_id="cl:abc:1", tp_dm_allowed=False))
    add("tap", "broadcast_dropped", _facts(tp_broadcast=True))
    add("tap", "blank_button_text_fallback", _facts(
        tp_is_interactive=True, tp_button_id=""))

    # ── media caps / id validation / injection (13) ─────────────────────────────
    add("media", "image_within_cap", _facts())
    add("media", "image_over_cap_rejected", _facts(
        md_size=CLOUD_MEDIA_LIMITS["image"] + 1))
    add("media", "video_within_cap", _facts(
        md_kind="video", md_size=CLOUD_MEDIA_LIMITS["video"] - 1))
    add("media", "document_at_cap", _facts(
        md_kind="document", md_size=CLOUD_MEDIA_LIMITS["document"]))
    add("media", "sticker_cap", _facts(
        md_kind="sticker", md_size=CLOUD_MEDIA_LIMITS["sticker"] + 1))
    add("media", "local_upload_id_ref", _facts())
    add("media", "https_link_ref", _facts(
        md_link="https://example.com/a.png", md_source_https=True, md_media_id=""))
    add("media", "both_refs_rejected", _facts(
        md_link="https://example.com/a.png", md_source_https=True))
    add("media", "malformed_media_id_refused", _facts(
        md_media_id="../../etc/passwd", md_id_valid=False))
    add("media", "document_text_injected", _facts(
        md_kind="document", md_suffix=".txt", md_inject_bytes=2048))
    add("media", "oversized_document_text_skipped", _facts(
        md_kind="document", md_suffix=".txt", md_inject_bytes=CLOUD_TEXT_INJECT_CAP + 1))
    add("media", "caption_filename_shape", _facts(
        md_kind="document", md_caption="see attached", md_filename="report.pdf"))
    add("media", "voice_caption_not_allowed", _facts(
        md_kind="voice", md_caption="hi"))

    # ── template vs text shape selection (8) ────────────────────────────────────
    add("shape", "within_window_text", _facts())
    add("shape", "outside_window_template_unimplemented", _facts(sh_within_window=False))
    add("shape", "template_supported_approved", _facts(
        sh_within_window=False, sh_template_supported=True, sh_template_approved=True,
        sh_template_name="reengagement", sh_language="en_US", sh_has_components=True))
    add("shape", "template_supported_unapproved", _facts(
        sh_within_window=False, sh_template_supported=True, sh_template_name="pending"))
    add("shape", "template_supported_missing_name", _facts(
        sh_within_window=False, sh_template_supported=True, sh_template_approved=True))
    add("shape", "template_with_components", _facts(
        sh_within_window=False, sh_template_supported=True, sh_template_approved=True,
        sh_template_name="daily", sh_has_components=True))
    add("shape", "within_window_prefers_text", _facts(
        sh_template_supported=True, sh_template_approved=True, sh_template_name="daily"))
    add("shape", "reengagement_no_template_name", _facts(
        sh_within_window=False, sh_template_supported=True, sh_language="en"))

    # ── fail-closed outbound target resolution (10) ─────────────────────────────
    add("target", "chat_target_resolved", _facts())
    add("target", "home_channel_target", _facts(tg_use_home=True))
    add("target", "unconfigured_refused", _facts(tg_token_set=False))
    add("target", "unbound_profile_refused", _facts(tg_profile_served=False))
    add("target", "profile_mismatch_refused", _facts(tg_profile_bound=False))
    add("target", "wrong_bot_delivery_refused", _facts(tg_delivery_owner=False))
    add("target", "broadcast_target_refused", _facts(tg_broadcast=True))
    add("target", "unknown_chat_refused", _facts(tg_chat_known=False))
    add("target", "target_not_allowed_refused", _facts(tg_target_allowed=False))
    add("target", "empty_target_refused", _facts(tg_target="  "))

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
            "lists read with ast from the pinned WhatsApp Cloud / webhook / access-policy sources; "
            "typed contracts and control flow text-asserted. No secret marker ever reaches a verdict."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "api_version": CLOUD_API_VERSION,
        "graph_base": CLOUD_GRAPH_BASE,
        "webhook_max_body_bytes": CLOUD_WEBHOOK_MAX_BODY,
        "wamid_dedup_cache_size": CLOUD_WAMID_DEDUP_SIZE,
        "interactive_state_cache_size": CLOUD_INTERACTIVE_STATE_SIZE,
        "default_webhook_port": CLOUD_DEFAULT_PORT,
        "default_webhook_path": CLOUD_DEFAULT_PATH,
        "media_size_limits": dict(CLOUD_MEDIA_LIMITS),
        "default_mime": dict(CLOUD_DEFAULT_MIME),
        "mime_extension_overrides": dict(CLOUD_MIME_EXT_OVERRIDES),
        "inbound_media_kinds": list(CLOUD_INBOUND_MEDIA_KINDS),
        "contentless_kinds": list(CLOUD_CONTENTLESS_KINDS),
        "text_inject_exts": list(CLOUD_TEXT_INJECT_EXTS),
        "text_inject_cap": CLOUD_TEXT_INJECT_CAP,
        "max_message_length": WA_MAX_MESSAGE_LENGTH,
        "message_type_by_kind": dict(CLOUD_MESSAGE_TYPE_BY_KIND),
        "http_prefixes": list(CLOUD_HTTP_PREFIXES),
        "interactive_prefixes": list(CLOUD_INTERACTIVE_PREFIXES),
        "optin_truthy": list(ACCESS_OPTIN_TRUTHY),
        "phone_allow_regex": CLOUD_PHONE_ALLOW_RE,
        "phone_digits_regex": CLOUD_PHONE_DIGITS_RE,
        "bsuid_regex": CLOUD_BSUID_RE,
        "media_id_regex": CLOUD_MEDIA_ID_RE_TEXT,
        "authz_env": dict(CLOUD_AUTHZ),
        "reengagement_graph_code": CLOUD_REENGAGEMENT_CODE,
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    with _OUT.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
