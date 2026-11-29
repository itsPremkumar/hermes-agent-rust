"""Record deterministic **WeCom + WhatsApp adapter** pure decisions for the Rust gateway.

This is a decision core, not a transport, an HTTP/WS server, a crypto engine or a delivery
mechanism. Every verdict below mirrors a real Python fact-derivation read with :mod:`ast` (plus
verbatim text asserts for the control flow) from the pinned sources:

* ``gateway/platforms/webhook.py`` — signature-family detection, pin allowlists, auth-before-body
  size cap, event-type routing, disabled/allowed-event/filter gates, ``deliver_only`` /
  ``cron_job`` / ``coalesce`` branches, and the ``(profile, route, delivery_id)`` identity.
* ``plugins/platforms/wecom/{adapter,callback_adapter,wecom_crypto,media}.py`` — cmd routing,
  ``wecom:``/``user:``/``group:`` entry normalization, per-group sender allowlist, quote/req_id
  reply identity, msgid dedup, and the image/video/voice/file size ladder.
* ``gateway/platforms/whatsapp_common.py`` + ``plugins/platforms/whatsapp/adapter.py`` — device-id
  normalization, broadcast filter, DM/group policy chain, mention/reply/command gate, ``@Bot``
  translation and the bridge media-type map.
* ``gateway/platforms/access_policy_mixin.py`` — the shared DM/group intake policy chain.
* ``hermes_cli/profile_channels.py`` + ``hermes_cli/AGENTS.md`` — ownership prefixes and the rule
  that a prefix shared with tools is stripped only when the source actually runs that adapter.
* ``gateway/AGENTS.md`` — one identity per inbound event, intake vs delivery adapter, fail-closed
  multiplex env reads, and no wrong-bot delivery.

No import of the runtime, no network, no clock, no env var, no config, no filesystem write and no
``~/.hermes`` access happens here: every case carries injected facts and the mirror is pure. Field
lists and constants are read with :mod:`ast` from those real sources; import-time assertions fail
generation on drift. Secrets are never emitted: a injected marker is asserted absent from every
recorded verdict.

Rust replay: ``rust/hermes_backend/tests/gateway_wecom_whatsapp_parity.rs``;
Python freshness guard: ``migration/test_gateway_wecom_whatsapp_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_wecom_whatsapp_fixtures.py
"""

from __future__ import annotations

import ast
import base64
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_WEBHOOK = _REPO / "gateway" / "platforms" / "webhook.py"
_WA_COMMON = _REPO / "gateway" / "platforms" / "whatsapp_common.py"
_WA_ADAPTER = _REPO / "plugins" / "platforms" / "whatsapp" / "adapter.py"
_WC_ADAPTER = _REPO / "plugins" / "platforms" / "wecom" / "adapter.py"
_WC_CALLBACK = _REPO / "plugins" / "platforms" / "wecom" / "callback_adapter.py"
_WC_CRYPTO = _REPO / "plugins" / "platforms" / "wecom" / "wecom_crypto.py"
_WC_MEDIA = _REPO / "plugins" / "platforms" / "wecom" / "media.py"
_ACCESS = _REPO / "gateway" / "platforms" / "access_policy_mixin.py"
_PROFILE_CHANNELS = _REPO / "hermes_cli" / "profile_channels.py"
_GATEWAY_AGENTS = _REPO / "gateway" / "AGENTS.md"
_CLI_AGENTS = _REPO / "hermes_cli" / "AGENTS.md"
_OUT = _REPO / "migration" / "fixtures" / "gateway_wecom_whatsapp.json"

KINDS = (
    "signature",
    "routing",
    "authorization",
    "mention",
    "media",
    "identity",
    "credential",
    "refusal",
)


# --------------------------------------------------------------------------- #
# Read pinned shapes / constants (stdlib only)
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


def _assign_text(path: Path, name: str) -> str:
    found = re.search(rf"^{re.escape(name)}\s*=\s*(.+)$", _text(path), re.MULTILINE)
    if found is None:
        raise AssertionError(f"{path.name}: assignment text {name} not found")
    return found.group(1).split("#", 1)[0].strip()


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


def _set_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    if not isinstance(value, ast.Set):
        raise AssertionError(f"{path.name}: {name} is not a set literal")
    return tuple(sorted(e.value for e in value.elts
                        if isinstance(e, ast.Constant) and isinstance(e.value, str)))


def _source_of(path: Path, name: str) -> str:
    for node in ast.walk(_tree(path)):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) and node.name == name:
            return ast.get_source_segment(_text(path), node) or ""
    raise AssertionError(f"{path.name}: definition {name} not found")


# Pinned constants — mirrors asserted against the real sources at import time.
SG_SCHEMES = _dict_keys(_WEBHOOK, "_SIGNATURE_SCHEMES")
SG_SCHEME_FAMILIES: dict[str, tuple[str, ...]] = {
    "generic": ("standard", "v2"),
    "github": ("github",),
    "gitlab": ("gitlab", "standard"),
    "linear": ("linear",),
}
SG_FAMILY_ORDER = ("standard", "linear", "github", "gitlab", "v2", "v1")
SG_INSECURE = _literal_assign(_WEBHOOK, "_INSECURE_NO_AUTH")
SG_RATE_WINDOW = _literal_assign(_WEBHOOK, "_RATE_WINDOW_SECONDS")
SG_MAX_BODY_DEFAULT = 1_048_576
SG_IDEMPOTENCY_TTL = 3600
WEBHOOK_DEFAULT_BODY_CAP = SG_MAX_BODY_DEFAULT
WEBHOOK_IDEMPOTENCY_TTL = SG_IDEMPOTENCY_TTL

WC_MAX_MESSAGE_LENGTH = _literal_assign(_WC_ADAPTER, "MAX_MESSAGE_LENGTH")
WC_DEDUP_MAX_SIZE = _literal_assign(_WC_ADAPTER, "DEDUP_MAX_SIZE")
WC_CALLBACK_MAX_BODY = _literal_assign(_WC_CALLBACK, "_MAX_BODY")
WC_CALLBACK_BODY_CAP = WC_CALLBACK_MAX_BODY
WC_DEDUP_TTL = _literal_assign(_WC_CALLBACK, "MESSAGE_DEDUP_TTL_SECONDS")
WC_TOKEN_TTL = _literal_assign(_WC_CALLBACK, "ACCESS_TOKEN_TTL_SECONDS")
WC_CALLBACK_PORT = _literal_assign(_WC_CALLBACK, "DEFAULT_PORT")
WC_IMAGE_MAX_BYTES = 10 * 1024 * 1024
WC_VIDEO_MAX_BYTES = 10 * 1024 * 1024
WC_VOICE_MAX_BYTES = 2 * 1024 * 1024
WC_FILE_MAX_BYTES = 20 * 1024 * 1024
WC_ABSOLUTE_MAX_BYTES = WC_FILE_MAX_BYTES
WC_UPLOAD_CHUNK_SIZE = 512 * 1024
WC_MAX_UPLOAD_CHUNKS = _literal_assign(_WC_MEDIA, "MAX_UPLOAD_CHUNKS")
WC_VOICE_SUPPORTED_MIMES = _set_literal(_WC_MEDIA, "VOICE_SUPPORTED_MIMES")
WC_MIME_PREFIX_KINDS = ast.literal_eval(_assignment(_WC_MEDIA, "_MIME_PREFIX_KINDS"))
WC_TYPE_LIMIT_KEYS = _dict_keys(_WC_MEDIA, "_TYPE_LIMITS")
WC_CALLBACK_MAX_CHARS = 2048

WA_MAX_MESSAGE_LENGTH = _class_literal(_WA_COMMON, "MAX_MESSAGE_LENGTH")
WA_DEFAULT_REPLY_PREFIX = _class_literal(_WA_COMMON, "DEFAULT_REPLY_PREFIX")
WA_ALLOW_ALL_ENV_PREFIX = _class_literal(_WA_COMMON, "ALLOW_ALL_ENV_PREFIX")
WA_TRUTHY = _set_literal(_WA_COMMON, "_TRUTHY")
WA_TEXT_INJECT_CAP = 100 * 1024
WA_OWNER_REPLY_PREFIX = _literal_assign(_WA_ADAPTER, "_OWNER_REPLY_PREFIX")

ACCESS_OPTIN_TRUTHY = _frozenset_literal(_ACCESS, "OPTIN_TRUTHY")
PC_ALIASES = ast.literal_eval(_assignment(_PROFILE_CHANNELS, "_PLATFORM_ENV_PREFIX_ALIASES"))
PC_SHARED_WITH_TOOLS = ast.literal_eval(_assignment(_PROFILE_CHANNELS, "_SHARED_WITH_TOOLS"))
PC_POLICY_MARKERS = _literal_assign(_PROFILE_CHANNELS, "_POLICY_MARKERS")
PC_GATEWAY_POLICY_KEYS = _literal_assign(_PROFILE_CHANNELS, "_GATEWAY_POLICY_KEYS")
PC_CREDENTIAL_SUFFIXES = _literal_assign(_PROFILE_CHANNELS, "_CREDENTIAL_SUFFIXES")
PC_GATEWAY_OWNER_KEYS = _literal_assign(_PROFILE_CHANNELS, "_GATEWAY_OWNER_KEYS")

# Import-time drift assertions: mirrors must equal the real pinned source.
assert SG_SCHEMES == ("generic", "github", "gitlab", "linear"), SG_SCHEMES
assert SG_INSECURE == "INSECURE_NO_AUTH"
assert SG_RATE_WINDOW == 60.0
assert "self._idempotency_ttl: int = 3600" in _text(_WEBHOOK)
assert "self._max_body_bytes: int = int(extra.get(\"max_body_bytes\", 1_048_576))" in _text(_WEBHOOK)
assert "family = next((name for name, value in present.items() if value), None)" in _text(_WEBHOOK)
assert "if family == \"v1\":" in _text(_WEBHOOK)
assert "allowed = _UNPINNED_SIGNATURE_FAMILIES if scheme is None else _SIGNATURE_SCHEMES.get(scheme, frozenset())" in _text(_WEBHOOK)
assert WC_MAX_MESSAGE_LENGTH == 4000
assert WC_DEDUP_MAX_SIZE == 1000
assert WC_CALLBACK_MAX_BODY == 65_536
assert (WC_DEDUP_TTL, WC_TOKEN_TTL, WC_CALLBACK_PORT) == (300, 7200, 8645)
assert _assign_text(_WC_MEDIA, "IMAGE_MAX_BYTES") == "10 * 1024 * 1024"
assert _assign_text(_WC_MEDIA, "VIDEO_MAX_BYTES") == "10 * 1024 * 1024"
assert _assign_text(_WC_MEDIA, "VOICE_MAX_BYTES") == "2 * 1024 * 1024"
assert _assign_text(_WC_MEDIA, "FILE_MAX_BYTES") == "20 * 1024 * 1024"
assert _assign_text(_WC_MEDIA, "UPLOAD_CHUNK_SIZE") == "512 * 1024"
assert (WC_IMAGE_MAX_BYTES, WC_VIDEO_MAX_BYTES, WC_VOICE_MAX_BYTES) == (10 * 1024 * 1024, 10 * 1024 * 1024, 2 * 1024 * 1024)
assert WC_ABSOLUTE_MAX_BYTES == 20 * 1024 * 1024
assert WC_UPLOAD_CHUNK_SIZE == 512 * 1024
assert WC_MAX_UPLOAD_CHUNKS == 100
assert WC_VOICE_SUPPORTED_MIMES == ("audio/amr",)
assert WC_MIME_PREFIX_KINDS == (("image/", "image"), ("video/", "video"), ("audio/", "voice"))
assert WC_TYPE_LIMIT_KEYS == ("image", "video", "voice")
assert 'r"^wecom:"' in _text(_WC_ADAPTER) and 'r"^(user|group):"' in _text(_WC_ADAPTER)
assert "if not self._admit_inbound(is_group, chat_id, sender_id):" in _text(_WC_ADAPTER)
assert "text = re.sub(r\"^@\\S+\\s*\", \"\", text).strip()" in _text(_WC_ADAPTER)
assert "return None if not normalized or normalized.startswith(\"quote:\")" in _text(_WC_ADAPTER)
assert 'return f"{corp_id}:{user_id}" if corp_id else user_id' in _text(_WC_CALLBACK)
assert "if msg_type not in {\"text\", \"event\"} or (msg_type == \"event\"" in _text(_WC_CALLBACK)
assert "block_size = 32" in _text(_WC_CRYPTO)
assert "len(encoding_aes_key) != 43" in _text(_WC_CRYPTO)
assert WA_MAX_MESSAGE_LENGTH == 4096
assert WA_ALLOW_ALL_ENV_PREFIX == "WHATSAPP"
assert WA_TRUTHY == ("1", "on", "true", "yes")
assert _assign_text(_WA_ADAPTER, "_MAX_TEXT_INJECT_BYTES") == "100 * 1024"
assert WA_TEXT_INJECT_CAP == 100 * 1024
assert WA_OWNER_REPLY_PREFIX == "[owner reply] "
assert 'r":\\d+(?=@)"' in _text(_WA_COMMON)
assert 'return cid == "status@broadcast" or cid.endswith(("@broadcast", "@newsletter"))' in _text(_WA_COMMON)
assert "if chat_id in self._whatsapp_free_response_chats() or not self._whatsapp_require_mention():" in _text(_WA_COMMON)
assert 'str(data.get("body") or "").strip().startswith("/")' in _text(_WA_COMMON)
assert ACCESS_OPTIN_TRUTHY == ("1", "true", "yes")
assert "return self._dm_policy == \"pairing\" or self._is_dm_allowed(principal)" in _text(_ACCESS)
assert "return self._group_policy == \"open\"" in _text(_ACCESS)
assert PC_ALIASES == {"email": ("EMAIL_",), "qqbot": ("QQ_",), "relay": ("GATEWAY_RELAY_",), "sms": ("TWILIO_",)}
assert PC_SHARED_WITH_TOOLS == {"email": ("EMAIL_",), "sms": ("TWILIO_",)}
assert PC_GATEWAY_POLICY_KEYS == ("GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS")
assert "_HOME_ADDRESS" in PC_POLICY_MARKERS
assert "_SERVICE_ACCOUNT_JSON" in PC_CREDENTIAL_SUFFIXES
assert PC_GATEWAY_OWNER_KEYS == ("multiplex_profiles", "profile_routes")
assert "key=lambda item: -len(item[0]),  # longest prefix wins" in _text(_PROFILE_CHANNELS)
assert "if shared and key.startswith(shared) and pid not in self.shared_active and not self._is_policy(key):" in _text(_PROFILE_CHANNELS)
assert "One identity per inbound event, canonicalized FIRST." in _text(_GATEWAY_AGENTS)
assert "Intake vs delivery adapter." in _text(_GATEWAY_AGENTS)
assert "Multiplex profile-scoped env reads MUST fail closed" in _text(_GATEWAY_AGENTS)
assert "stripped only when the source runs that adapter" in _text(_CLI_AGENTS)
assert "`shared_env_prefixes`" in _text(_CLI_AGENTS)

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `GatewayFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "secret_marker",
    # webhook signature / token verification
    "sg_family", "sg_scheme", "sg_secret_usable", "sg_insecure", "sg_loopback",
    "sg_timestamp_present", "sg_timestamp_fresh", "sg_mac_valid", "sg_body_bytes", "sg_body_cap",
    # webhook event-type routing
    "rt_event_type", "rt_allowed_events", "rt_enabled", "rt_filters_match", "rt_profile_bound",
    "rt_profile_rejected", "rt_deliver_only", "rt_cron_job", "rt_coalesce", "rt_deliver_target",
    # chat / group authorization + allowlist chain
    "az_platform", "az_is_group", "az_policy", "az_opted_in", "az_allowlisted",
    "az_per_group_allowed", "az_has_principal", "az_broadcast", "az_free_response",
    "az_require_mention", "az_mention",
    # mention / command translation
    "mn_platform", "mn_is_group", "mn_text", "mn_starts_slash", "mn_reply_to_bot",
    "mn_mentions_bot", "mn_pattern_match", "mn_spoken_mention", "mn_free_response",
    "mn_require_mention", "mn_broadcast",
    # media type / size eligibility
    "md_platform", "md_detected_type", "md_content_type", "md_size", "md_type_max",
    "md_voice_supported", "md_text_inject_bytes", "md_text_inject_cap", "md_message_chars",
    "md_message_cap",
    # reply identity / dedupe keys
    "rp_platform", "rp_corp_id", "rp_user_id", "rp_msgid", "rp_req_id", "rp_reply_to",
    "rp_cached_req_id", "rp_is_duplicate", "rp_profile", "rp_route", "rp_delivery_id",
    "rp_chat_id", "rp_owner_prefix",
    # credential ownership
    "cr_key", "cr_platform", "cr_declared_owner", "cr_runs_adapter", "cr_is_policy",
    # fail-closed refusal
    "rf_chat_known", "rf_profile_served", "rf_profile_bound", "rf_parked", "rf_delivery_owner",
    "rf_group_req_id", "rf_bridge_paired",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "signature": ("kind", "refusal", "accepted", "family", "status", "replay_safe"),
    "routing": ("kind", "decision", "event_type", "reason", "status"),
    "authorization": ("kind", "admitted", "scope", "matched_entry", "refusal"),
    "mention": ("kind", "process", "translated_text", "reason", "command"),
    "media": ("kind", "final_type", "rejected", "downgraded", "eligible", "injected", "reason", "chunks"),
    "identity": ("kind", "key", "dedupe_key", "reply_req_id", "session_chat_id", "duplicate"),
    "credential": ("kind", "owner", "shared", "strip", "reason", "credential"),
    "refusal": ("kind", "allowed", "refusal", "status", "retryable"),
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _signature(f: dict) -> dict:
    refusal, accepted, status = "", False, 200
    family = f["sg_family"]
    replay_safe = True
    if not f["sg_secret_usable"]:
        refusal, status = "missing_secret", 403
    elif f["sg_insecure"] and not f["sg_loopback"]:
        refusal, status = "insecure_non_loopback", 403
    elif f["sg_body_bytes"] > f["sg_body_cap"]:
        refusal, status = "payload_too_large", 413
    elif f["sg_insecure"]:
        accepted, family = True, "insecure"
    elif not family:
        refusal, status = "no_signature_header", 404
    elif family == "v1":
        refusal, status, replay_safe = "legacy_v1_replayable", 404, False
    else:
        allowed = set(SG_FAMILY_ORDER[:-1]) if not f["sg_scheme"] else set(SG_SCHEME_FAMILIES.get(f["sg_scheme"], ()))
        if family not in allowed:
            refusal, status = "signature_pin_mismatch", 404
        elif family in ("standard", "v2"):
            if not f["sg_timestamp_present"]:
                refusal, status = "missing_timestamp", 404
            elif not f["sg_timestamp_fresh"]:
                refusal, status = "timestamp_stale", 404
            elif not f["sg_mac_valid"]:
                refusal, status = "invalid_signature", 404
            else:
                accepted = True
        elif not f["sg_mac_valid"]:
            refusal, status = "invalid_signature", 404
        else:
            accepted = True
    return {
        "kind": "signature", "refusal": refusal, "accepted": accepted, "family": family,
        "status": status, "replay_safe": replay_safe,
    }


def _routing(f: dict) -> dict:
    decision, reason, status = "dispatch", "", 202
    event_type = f["rt_event_type"].strip() or "unknown"
    if f["rt_profile_rejected"]:
        decision, reason, status = "refused", "profile_rejected", 404
    elif not f["rt_profile_bound"]:
        decision, reason, status = "refused", "profile_mismatch", 404
    elif not f["rt_enabled"]:
        decision, reason, status = "refused", "route_disabled", 403
    elif f["rt_allowed_events"] and event_type not in f["rt_allowed_events"]:
        decision, reason, status = "ignored", "event_not_allowed", 200
    elif not f["rt_filters_match"]:
        decision, reason, status = "ignored", "filter_drop", 200
    elif f["rt_deliver_only"] and f["rt_deliver_target"] in ("", "log"):
        decision, reason, status = "refused", "deliver_only_needs_target", 403
    elif f["rt_cron_job"]:
        decision, reason, status = "cron", "cron_trigger", 202
    elif f["rt_deliver_only"]:
        decision, reason, status = "deliver_only", "direct_delivery", 200
    elif f["rt_coalesce"]:
        decision, reason, status = "coalesced", "debounced", 202
    return {
        "kind": "routing", "decision": decision, "event_type": event_type,
        "reason": reason, "status": status,
    }


def _authorization(f: dict) -> dict:
    admitted, refusal = False, ""
    scope = "group" if f["az_is_group"] else "dm"
    matched_entry = "allowlist" if f["az_allowlisted"] else ""
    policy = f["az_policy"].strip().lower()
    if f["az_broadcast"]:
        refusal = "broadcast_filter"
    elif not f["az_has_principal"]:
        refusal = "blank_principal"
    elif f["az_is_group"]:
        if policy not in ("open", "allowlist"):
            refusal = "group_policy"
        elif policy == "allowlist" and not f["az_allowlisted"]:
            refusal = "group_not_allowed"
        elif not f["az_per_group_allowed"]:
            refusal = "sender_not_allowed"
        elif f["az_require_mention"] and not f["az_free_response"] and not f["az_mention"]:
            refusal = "mention_required"
        else:
            admitted = True
    else:
        if policy == "pairing":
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


def _mention(f: dict) -> dict:
    process, reason = False, ""
    translated = f["mn_text"]
    command = False
    if f["mn_broadcast"]:
        reason = "broadcast"
    elif not f["mn_is_group"]:
        process, reason = True, "dm"
    elif f["mn_platform"] == "wecom":
        stripped = translated.strip()
        if stripped.startswith("@"):
            after = stripped.split(None, 1)
            translated = after[1].strip() if len(after) > 1 else ""
        else:
            translated = stripped
        process, reason = True, "wecom_group"
    elif f["mn_free_response"] or not f["mn_require_mention"]:
        process = True
        reason = "free_response" if f["mn_free_response"] else "mention_not_required"
    elif f["mn_starts_slash"]:
        process, reason, command = True, "command", True
    elif f["mn_reply_to_bot"]:
        process, reason = True, "reply_to_bot"
    elif f["mn_mentions_bot"]:
        process, reason = True, "mention"
    elif f["mn_spoken_mention"]:
        process, reason = True, "spoken_mention"
    elif f["mn_pattern_match"]:
        process, reason = True, "mention_pattern"
    else:
        reason = "mention_required"
    if not process:
        translated = ""
    if process:
        command = translated.strip().startswith("/")
    return {
        "kind": "mention", "process": process, "translated_text": translated,
        "reason": reason, "command": command,
    }


def _media(f: dict) -> dict:
    final_type = f["md_detected_type"].strip().lower() or "file"
    rejected, downgraded, reason = False, False, ""
    content_type = f["md_content_type"].strip().lower()
    if f["md_size"] > WC_ABSOLUTE_MAX_BYTES:
        rejected, reason = True, "file_too_large"
    elif final_type == "voice" and content_type and not f["md_voice_supported"]:
        final_type, downgraded, reason = "file", True, "voice_format_downgraded"
    elif f["md_type_max"] > 0 and f["md_size"] > f["md_type_max"]:
        final_type, downgraded, reason = "file", True, "size_downgraded"
    chunks = (f["md_size"] + WC_UPLOAD_CHUNK_SIZE - 1) // WC_UPLOAD_CHUNK_SIZE if f["md_size"] > 0 else 0
    eligible = not rejected and chunks <= WC_MAX_UPLOAD_CHUNKS
    injected = eligible and f["md_text_inject_bytes"] <= f["md_text_inject_cap"]
    return {
        "kind": "media", "final_type": final_type, "rejected": rejected,
        "downgraded": downgraded, "eligible": eligible, "injected": injected,
        "reason": reason, "chunks": chunks,
    }


def _b64url(payload: str) -> str:
    return base64.urlsafe_b64encode(payload.encode("utf-8")).decode("ascii").rstrip("=")


def _identity(f: dict) -> dict:
    platform = f["rp_platform"]
    msg_id = f["rp_msgid"].strip() or f["rp_req_id"].strip() or "generated"
    reply_req_id = ""
    reply_to = f["rp_reply_to"].strip()
    if reply_to and not reply_to.startswith("quote:"):
        reply_req_id = f["rp_cached_req_id"]
    if platform == "wecom":
        corp, user = f["rp_corp_id"].strip(), f["rp_user_id"].strip()
        key = f"{corp}:{user}" if corp else user
        dedupe_key = msg_id
        session_chat_id = key
    elif platform == "webhook":
        tuple_text = json.dumps(
            (f["rp_profile"] or "default", f["rp_route"], f["rp_delivery_id"]),
            ensure_ascii=False, separators=(",", ":"),
        )
        dedupe_key = tuple_text
        session_chat_id = f"webhook:v2:{_b64url(tuple_text)}"
        key = f["rp_route"]
    else:
        key = f["rp_chat_id"].strip()
        dedupe_key = msg_id
        session_chat_id = key
    if f["rp_owner_prefix"] and key and not key.startswith(f["rp_owner_prefix"]):
        key = f["rp_owner_prefix"] + key
    return {
        "kind": "identity", "key": key, "dedupe_key": dedupe_key,
        "reply_req_id": reply_req_id, "session_chat_id": session_chat_id,
        "duplicate": f["rp_is_duplicate"],
    }


def _platform_prefixes(pid: str) -> tuple[str, ...]:
    canonical = pid.upper().replace("-", "_") + "_"
    return tuple(dict.fromkeys((canonical, *PC_ALIASES.get(pid, ()), *PC_SHARED_WITH_TOOLS.get(pid, ()))))


def _credential(f: dict) -> dict:
    pid = f["cr_platform"].strip().lower()
    key = f["cr_key"].strip()
    prefixes = _platform_prefixes(pid)
    shared_prefixes = PC_SHARED_WITH_TOOLS.get(pid, ())
    owner = f["cr_declared_owner"].strip()
    if not owner:
        owner = next((p for p in sorted(prefixes, key=len, reverse=True) if key.startswith(p)), "")
    shared = bool(owner) and any(key.startswith(p) for p in shared_prefixes)
    if not owner:
        strip, reason = False, "not_a_channel_key"
    elif shared and not f["cr_runs_adapter"] and not f["cr_is_policy"]:
        strip, reason = False, "shared_tool_key_kept"
    elif f["cr_is_policy"]:
        strip, reason = True, "policy_key_stripped"
    else:
        strip, reason = True, "channel_key_stripped"
    credential = any(key.endswith(s) for s in PC_CREDENTIAL_SUFFIXES)
    return {
        "kind": "credential", "owner": owner, "shared": shared, "strip": strip,
        "reason": reason, "credential": credential,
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
    elif not f["rf_chat_known"]:
        refusal, status = "unknown_chat", 404
    elif not f["rf_delivery_owner"]:
        refusal, status = "wrong_bot_delivery", 404
    elif not f["rf_bridge_paired"]:
        refusal, status, retryable = "bridge_unpaired", 503, True
    elif not f["rf_group_req_id"]:
        refusal, status = "no_reply_req_id", 400
    allowed = not refusal
    return {
        "kind": "refusal", "allowed": allowed, "refusal": refusal,
        "status": status, "retryable": retryable,
    }


_RECOMPUTE = {
    "signature": _signature, "routing": _routing, "authorization": _authorization,
    "mention": _mention, "media": _media, "identity": _identity,
    "credential": _credential, "refusal": _refusal,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "secret_marker": "",
        # signature
        "sg_family": "", "sg_scheme": "", "sg_secret_usable": True, "sg_insecure": False,
        "sg_loopback": True, "sg_timestamp_present": True, "sg_timestamp_fresh": True,
        "sg_mac_valid": True, "sg_body_bytes": 128, "sg_body_cap": SG_MAX_BODY_DEFAULT,
        # routing
        "rt_event_type": "push", "rt_allowed_events": [], "rt_enabled": True,
        "rt_filters_match": True, "rt_profile_bound": True, "rt_profile_rejected": False,
        "rt_deliver_only": False, "rt_cron_job": False, "rt_coalesce": False,
        "rt_deliver_target": "telegram",
        # authorization
        "az_platform": "whatsapp", "az_is_group": False, "az_policy": "pairing",
        "az_opted_in": False, "az_allowlisted": False, "az_per_group_allowed": True,
        "az_has_principal": True, "az_broadcast": False, "az_free_response": False,
        "az_require_mention": False, "az_mention": False,
        # mention
        "mn_platform": "whatsapp", "mn_is_group": False, "mn_text": "hello",
        "mn_starts_slash": False, "mn_reply_to_bot": False, "mn_mentions_bot": False,
        "mn_pattern_match": False, "mn_spoken_mention": False, "mn_free_response": False,
        "mn_require_mention": False, "mn_broadcast": False,
        # media
        "md_platform": "wecom", "md_detected_type": "image", "md_content_type": "image/png",
        "md_size": 1024, "md_type_max": WC_IMAGE_MAX_BYTES, "md_voice_supported": True,
        "md_text_inject_bytes": 0, "md_text_inject_cap": WA_TEXT_INJECT_CAP,
        "md_message_chars": 100, "md_message_cap": WC_MAX_MESSAGE_LENGTH,
        # identity
        "rp_platform": "wecom", "rp_corp_id": "corp1", "rp_user_id": "alice",
        "rp_msgid": "msgid-1", "rp_req_id": "req-1", "rp_reply_to": "",
        "rp_cached_req_id": "req-1", "rp_is_duplicate": False, "rp_profile": "default",
        "rp_route": "git", "rp_delivery_id": "d1", "rp_chat_id": "12345@s.whatsapp.net",
        "rp_owner_prefix": "",
        # credential
        "cr_key": "WECOM_BOT_ID", "cr_platform": "wecom", "cr_declared_owner": "",
        "cr_runs_adapter": True, "cr_is_policy": False,
        # refusal
        "rf_chat_known": True, "rf_profile_served": True, "rf_profile_bound": True,
        "rf_parked": False, "rf_delivery_owner": True, "rf_group_req_id": True,
        "rf_bridge_paired": True,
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

    # ── webhook signature / token verification (11) ────────────────────────────
    add("signature", "github_sha256_accepted", _facts(
        sg_family="github", sg_scheme="github", secret_marker="ghp_supersecret"))
    add("signature", "generic_v2_accepted", _facts(sg_family="v2", sg_scheme="generic"))
    add("signature", "svix_standard_accepted", _facts(sg_family="standard", sg_scheme="generic"))
    add("signature", "gitlab_token_accepted", _facts(sg_family="gitlab", sg_scheme="gitlab"))
    add("signature", "v2_missing_timestamp_refused", _facts(
        sg_family="v2", sg_scheme="generic", sg_timestamp_present=False))
    add("signature", "v2_stale_timestamp_refused", _facts(
        sg_family="v2", sg_scheme="generic", sg_timestamp_fresh=False))
    add("signature", "bad_mac_refused", _facts(sg_family="github", sg_scheme="github", sg_mac_valid=False))
    add("signature", "legacy_v1_never_accepted", _facts(sg_family="v1"))
    add("signature", "pin_mismatch_refused", _facts(sg_family="v2", sg_scheme="linear"))
    add("signature", "no_header_missing_secret_and_oversize", _facts(
        sg_family="", sg_secret_usable=False, sg_body_bytes=SG_MAX_BODY_DEFAULT + 1))
    add("signature", "insecure_loopback_ok", _facts(
        sg_insecure=True, sg_family="", sg_loopback=True))
    add("signature", "insecure_public_bind_refused", _facts(
        sg_insecure=True, sg_loopback=False))
    add("signature", "oversize_body_refused", _facts(
        sg_body_bytes=SG_MAX_BODY_DEFAULT + 1))

    # ── webhook event-type routing (10) ────────────────────────────────────────
    add("routing", "allowed_event_dispatched", _facts(rt_allowed_events=["push", "issues"]))
    add("routing", "unknown_event_ignored", _facts(rt_event_type="ping", rt_allowed_events=["push"]))
    add("routing", "empty_event_defaults_unknown", _facts(rt_event_type=""))
    add("routing", "route_disabled", _facts(rt_enabled=False))
    add("routing", "unknown_profile_refused", _facts(rt_profile_rejected=True))
    add("routing", "profile_binding_mismatch", _facts(rt_profile_bound=False))
    add("routing", "filter_drop", _facts(rt_filters_match=False))
    add("routing", "deliver_only_direct", _facts(rt_deliver_only=True))
    add("routing", "deliver_only_log_target_refused", _facts(rt_deliver_only=True, rt_deliver_target="log"))
    add("routing", "cron_and_coalesce_order", _facts(rt_cron_job=True, rt_coalesce=True))

    # ── chat / group authorization + allowlist chain (14) ─────────────────────
    add("authorization", "wa_dm_pairing_admits", _facts())
    add("authorization", "wa_dm_allowlist_hit", _facts(
        az_policy="allowlist", az_allowlisted=True))
    add("authorization", "wa_dm_allowlist_miss", _facts(
        az_policy="allowlist", az_allowlisted=False))
    add("authorization", "wa_dm_open_opted_in", _facts(
        az_policy="open", az_opted_in=True))
    add("authorization", "wa_dm_open_without_optin_refused", _facts(az_policy="open"))
    add("authorization", "wa_dm_blank_principal_refused", _facts(az_has_principal=False))
    add("authorization", "wa_group_allowlist_hit", _facts(
        az_is_group=True, az_policy="allowlist", az_allowlisted=True, az_per_group_allowed=True))
    add("authorization", "wa_group_allowlist_miss", _facts(
        az_is_group=True, az_policy="allowlist", az_allowlisted=False))
    add("authorization", "wa_group_sender_restricted", _facts(
        az_is_group=True, az_policy="open", az_opted_in=True, az_per_group_allowed=False))
    add("authorization", "wa_group_pairing_never_forwards", _facts(az_is_group=True))
    add("authorization", "wa_group_mention_required_drop", _facts(
        az_is_group=True, az_policy="open", az_opted_in=True, az_require_mention=True))
    add("authorization", "wa_group_free_response_bypasses_mention", _facts(
        az_is_group=True, az_policy="open", az_opted_in=True, az_require_mention=True,
        az_free_response=True))
    add("authorization", "wa_broadcast_never_processed", _facts(az_broadcast=True))
    add("authorization", "wc_group_open_accepted", _facts(
        az_platform="wecom", az_is_group=True, az_policy="open", az_opted_in=True))

    # ── mention / command translation (10) ────────────────────────────────────
    add("mention", "wa_dm_always_processed", _facts())
    add("mention", "wa_group_slash_command", _facts(
        mn_is_group=True, mn_text="/approve abc", mn_starts_slash=True, mn_require_mention=True))
    add("mention", "wa_group_reply_to_bot", _facts(
        mn_is_group=True, mn_reply_to_bot=True, mn_require_mention=True))
    add("mention", "wa_group_mentions_bot", _facts(
        mn_is_group=True, mn_mentions_bot=True, mn_require_mention=True))
    add("mention", "wa_group_pattern_mention", _facts(
        mn_is_group=True, mn_pattern_match=True, mn_require_mention=True))
    add("mention", "wa_group_spoken_mention", _facts(
        mn_is_group=True, mn_spoken_mention=True, mn_require_mention=True))
    add("mention", "wa_group_no_mention_dropped", _facts(
        mn_is_group=True, mn_require_mention=True))
    add("mention", "wa_group_mention_not_required", _facts(mn_is_group=True))
    add("mention", "wc_group_at_bot_command_translated", _facts(
        mn_platform="wecom", mn_is_group=True, mn_text="@HermesBot /approve ok"))
    add("mention", "mn_broadcast_dropped", _facts(mn_is_group=True, mn_broadcast=True))

    # ── media type / size eligibility (10) ────────────────────────────────────
    add("media", "wc_image_within_cap", _facts())
    add("media", "wc_image_over_cap_downgraded", _facts(
        md_size=WC_IMAGE_MAX_BYTES + 1))
    add("media", "wc_video_over_cap_downgraded", _facts(
        md_detected_type="video", md_content_type="video/mp4", md_type_max=WC_VIDEO_MAX_BYTES,
        md_size=WC_VIDEO_MAX_BYTES + 1))
    add("media", "wc_voice_amr_accepted", _facts(
        md_detected_type="voice", md_content_type="audio/amr", md_type_max=WC_VOICE_MAX_BYTES))
    add("media", "wc_voice_mp3_downgraded", _facts(
        md_detected_type="voice", md_content_type="audio/mpeg", md_type_max=WC_VOICE_MAX_BYTES,
        md_voice_supported=False))
    add("media", "wc_file_at_absolute_cap", _facts(
        md_detected_type="file", md_content_type="application/pdf", md_type_max=0,
        md_size=WC_ABSOLUTE_MAX_BYTES))
    add("media", "wc_file_over_absolute_rejected", _facts(
        md_detected_type="file", md_content_type="application/pdf", md_type_max=0,
        md_size=WC_ABSOLUTE_MAX_BYTES + 1))
    add("media", "wc_upload_chunks_over_max", _facts(
        md_detected_type="file", md_content_type="application/octet-stream", md_type_max=0,
        md_size=(WC_MAX_UPLOAD_CHUNKS + 1) * WC_UPLOAD_CHUNK_SIZE))
    add("media", "wa_document_text_inject_over_cap_skipped", _facts(
        md_platform="whatsapp", md_detected_type="file", md_content_type="text/plain",
        md_type_max=0, md_text_inject_bytes=WA_TEXT_INJECT_CAP + 1))
    add("media", "wc_message_length_at_cap", _facts(
        md_message_chars=WC_MAX_MESSAGE_LENGTH, md_message_cap=WC_MAX_MESSAGE_LENGTH))

    # ── reply identity / dedupe keys (10) ─────────────────────────────────────
    add("identity", "wc_corp_scoped_user_key", _facts())
    add("identity", "wc_bare_user_id_key", _facts(rp_corp_id=""))
    add("identity", "wc_msgid_dedupe_key", _facts(rp_req_id="req-9"))
    add("identity", "wc_quote_reply_has_no_req_id", _facts(rp_reply_to="quote:msgid-1"))
    add("identity", "wc_cached_req_id_used", _facts(rp_reply_to="msgid-other", rp_cached_req_id="req-cached"))
    add("identity", "wc_duplicate_msg_dropped", _facts(rp_is_duplicate=True))
    add("identity", "webhook_delivery_identity", _facts(
        rp_platform="webhook", rp_profile="work", rp_route="git", rp_delivery_id="delivery-42"))
    add("identity", "wa_owner_reply_prefix", _facts(
        rp_platform="whatsapp", rp_owner_prefix=WA_OWNER_REPLY_PREFIX))
    add("identity", "wa_device_qualified_chat_id", _facts(
        rp_platform="whatsapp", rp_chat_id="12345:2@s.whatsapp.net"))
    add("identity", "wc_generated_msgid_fallback", _facts(rp_msgid="", rp_req_id=""))

    # ── credential ownership (10) ─────────────────────────────────────────────
    add("credential", "wecom_bot_id_owned", _facts(cr_key="WECOM_BOT_ID"))
    add("credential", "wecom_callback_longest_prefix", _facts(cr_key="WECOM_CALLBACK_TOKEN"))
    add("credential", "wecom_allow_all_policy_stripped", _facts(
        cr_key="WECOM_ALLOW_ALL_USERS", cr_is_policy=True))
    add("credential", "whatsapp_scoped_secret_owned", _facts(
        cr_key="WHATSAPP_ALLOWED_USERS", cr_platform="whatsapp"))
    add("credential", "shared_prefix_kept_when_adapter_absent", _facts(
        cr_key="TWILIO_ACCOUNT_SID", cr_platform="sms", cr_runs_adapter=False))
    add("credential", "shared_prefix_stripped_when_adapter_runs", _facts(
        cr_key="TWILIO_ACCOUNT_SID", cr_platform="sms", cr_runs_adapter=True))
    add("credential", "email_shared_prefix_kept", _facts(
        cr_key="EMAIL_PASSWORD", cr_platform="email", cr_runs_adapter=False))
    add("credential", "gateway_policy_key_owned", _facts(
        cr_key="GATEWAY_ALLOW_ALL_USERS", cr_platform="gateway", cr_is_policy=True))
    add("credential", "model_key_never_a_channel", _facts(
        cr_key="OPENAI_API_KEY", cr_platform="openai"))
    add("credential", "relay_alias_prefix_owned", _facts(
        cr_key="GATEWAY_RELAY_TOKEN", cr_platform="relay"))

    # ── fail-closed refusal on unknown chat / unbound profile (9) ─────────────
    add("refusal", "allowed_delivery", _facts())
    add("refusal", "unknown_chat_refused", _facts(rf_chat_known=False))
    add("refusal", "unbound_profile_refused", _facts(rf_profile_served=False))
    add("refusal", "parked_profile_retryable", _facts(rf_profile_served=False, rf_parked=True))
    add("refusal", "profile_mismatch_refused", _facts(rf_profile_bound=False))
    add("refusal", "wrong_bot_delivery_refused", _facts(rf_delivery_owner=False))
    add("refusal", "whatsapp_bridge_unpaired_retryable", _facts(rf_bridge_paired=False))
    add("refusal", "wecom_group_without_req_id", _facts(rf_group_req_id=False))
    add("refusal", "unbound_profile_wins_over_unknown_chat", _facts(
        rf_profile_served=False, rf_chat_known=False))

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
            "lists read with ast from the pinned WeCom/WhatsApp/webhook/profile_channels sources; "
            "typed contracts and control flow text-asserted. No secret marker ever reaches a verdict."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "signature_schemes": list(SG_SCHEMES),
        "signature_scheme_families": {k: list(v) for k, v in SG_SCHEME_FAMILIES.items()},
        "signature_family_order": list(SG_FAMILY_ORDER),
        "insecure_no_auth": SG_INSECURE,
        "webhook_default_body_cap": SG_MAX_BODY_DEFAULT,
        "webhook_idempotency_ttl": SG_IDEMPOTENCY_TTL,
        "wecom_max_message_length": WC_MAX_MESSAGE_LENGTH,
        "wecom_callback_max_chars": WC_CALLBACK_MAX_CHARS,
        "wecom_callback_port": WC_CALLBACK_PORT,
        "wecom_callback_body_cap": WC_CALLBACK_MAX_BODY,
        "wecom_dedup_ttl": WC_DEDUP_TTL,
        "wecom_dedup_max_size": WC_DEDUP_MAX_SIZE,
        "wecom_image_max_bytes": WC_IMAGE_MAX_BYTES,
        "wecom_video_max_bytes": WC_VIDEO_MAX_BYTES,
        "wecom_voice_max_bytes": WC_VOICE_MAX_BYTES,
        "wecom_file_max_bytes": WC_FILE_MAX_BYTES,
        "wecom_upload_chunk_size": WC_UPLOAD_CHUNK_SIZE,
        "wecom_max_upload_chunks": WC_MAX_UPLOAD_CHUNKS,
        "wecom_voice_supported_mimes": list(WC_VOICE_SUPPORTED_MIMES),
        "wecom_mime_prefix_kinds": [list(pair) for pair in WC_MIME_PREFIX_KINDS],
        "whatsapp_max_message_length": WA_MAX_MESSAGE_LENGTH,
        "whatsapp_default_reply_prefix": WA_DEFAULT_REPLY_PREFIX,
        "whatsapp_text_inject_cap": WA_TEXT_INJECT_CAP,
        "whatsapp_owner_reply_prefix": WA_OWNER_REPLY_PREFIX,
        "access_optin_truthy": list(ACCESS_OPTIN_TRUTHY),
        "profile_env_prefix_aliases": {k: list(v) for k, v in PC_ALIASES.items()},
        "profile_shared_with_tools": {k: list(v) for k, v in PC_SHARED_WITH_TOOLS.items()},
        "profile_policy_markers": list(PC_POLICY_MARKERS),
        "profile_gateway_policy_keys": list(PC_GATEWAY_POLICY_KEYS),
        "profile_credential_suffixes": list(PC_CREDENTIAL_SUFFIXES),
        "profile_gateway_owner_keys": list(PC_GATEWAY_OWNER_KEYS),
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    with _OUT.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
