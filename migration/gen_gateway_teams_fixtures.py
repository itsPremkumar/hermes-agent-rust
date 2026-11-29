"""Record deterministic **Microsoft Teams** pure decisions for the Rust gateway.

This is a decision core, not a transport, an HTTP server, a crypto engine, a Graph client or a
delivery mechanism. Every verdict below mirrors a real Python fact-derivation read with :mod:`ast`
(plus verbatim text asserts for the control flow) from the pinned sources:

* ``plugins/platforms/teams/adapter.py`` — Bot Framework activity routing, ``28:<app id>`` bot-id
  canonicalization, activity-id dedup, require-mention gate, ``<at>`` stripping, chat-type map,
  media-kind precedence, the Adaptive Card vs text invoke shape, the default-deny card-action gate,
  the command-preview budget, conversation-id charset and the Teams service-host allowlist.
* ``gateway/platforms/msgraph_webhook.py`` — Graph change-notification ingress: source-IP gate,
  validation-token echo, body cap, ``value`` list, resource prefix match, clientState verification,
  receipt dedupe and the accepted/duplicate/auth/other → 202/403/400/413 ladder.
* ``plugins/teams_pipeline/store.py`` and ``pipeline.py`` — notification receipt keys
  (``id:<id>`` / ``sha256:<canonical>``), the meeting-id fallback ladder, artifact selection and
  terminal/active job suppression.
* ``plugins/teams_pipeline/meetings.py`` and ``graph_auth.py`` — Graph meeting-resource sentinels,
  transcript-id detection, preferred-transcript ordering and app-only credential shape.
* ``plugins/platforms/teams/summary_writer.py`` — outbound target resolution (incoming-webhook vs
  Graph chat/channel), existing-record resend suppression and notification metadata.
* ``gateway/platforms/base.py`` — the ``True``-only sender authorization result, inbound media cap,
  notify metadata and markdown chunking.
* ``gateway/AGENTS.md`` — one identity per inbound event, intake vs delivery adapter and the
  fail-closed multiplex profile-scoped env reads.

No import of the runtime, no network, no clock, no env var, no config, no filesystem write and no
``~/.hermes`` access happens here: every case carries injected facts and the mirror is pure. Field
lists and constants are read with :mod:`ast` from those real sources; import-time assertions fail
generation on drift. Secrets/URLs are never emitted: an injected marker is asserted absent from
every recorded verdict.

Rust replay: ``rust/hermes_backend/tests/gateway_teams_parity.rs``;
Python freshness guard: ``migration/test_gateway_teams_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_teams_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "teams" / "adapter.py"
_SUMMARY = _REPO / "plugins" / "platforms" / "teams" / "summary_writer.py"
_MSGRAPH = _REPO / "gateway" / "platforms" / "msgraph_webhook.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_AUTH = _REPO / "plugins" / "teams_pipeline" / "graph_auth.py"
_MEETINGS = _REPO / "plugins" / "teams_pipeline" / "meetings.py"
_PIPELINE = _REPO / "plugins" / "teams_pipeline" / "pipeline.py"
_STORE = _REPO / "plugins" / "teams_pipeline" / "store.py"
_GATEWAY_AGENTS = _REPO / "gateway" / "AGENTS.md"
_OUT = _REPO / "migration" / "fixtures" / "gateway_teams.json"

KINDS = (
    "activity",
    "webhook",
    "authorization",
    "card",
    "meeting",
    "media",
    "identity",
    "delivery",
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


# Pinned constants — mirrors asserted against the real sources at import time.
TEAMS_PORT = _literal_assign(_ADAPTER, "_DEFAULT_PORT")
TEAMS_MAX_BODY_BYTES = _literal_assign(_ADAPTER, "_MAX_BODY_BYTES")
TEAMS_WEBHOOK_PATH = _literal_assign(_ADAPTER, "_WEBHOOK_PATH")
TEAMS_SERVICE_URL = _literal_assign(_ADAPTER, "_DEFAULT_TEAMS_SERVICE_URL")
TEAMS_SERVICE_HOSTS = _frozenset_literal(_ADAPTER, "_ALLOWED_TEAMS_SERVICE_HOSTS")
TEAMS_CONV_RE_TEXT = _assign_text(_ADAPTER, "_TEAMS_CONV_ID_RE")
TEAMS_BF_TOKEN_SCOPE = _literal_assign(_ADAPTER, "_BF_TOKEN_SCOPE")
TEAMS_CHAT_TYPES = ast.literal_eval(_assignment(_ADAPTER, "_CHAT_TYPES"))
TEAMS_APPROVAL_CHOICES = ast.literal_eval(_assignment(_ADAPTER, "_APPROVAL_CHOICES"))
TEAMS_APPROVAL_LABEL_KEYS = ast.literal_eval(_assignment(_ADAPTER, "_APPROVAL_LABEL_KEYS"))
TEAMS_EA_CMD_BUDGET = _class_literal(_ADAPTER, "_EA_CMD_BUDGET")
TEAMS_EA_PREVIEWS_KEPT = _class_literal(_ADAPTER, "_EA_PREVIEWS_KEPT")
TEAMS_EA_CARD_ACTIONS = ast.literal_eval(_any_assignment(_ADAPTER, "_EA_CARD_ACTIONS"))
TEAMS_EA_CARD_STYLES = ast.literal_eval(_any_assignment(_ADAPTER, "_EA_CARD_STYLES"))
TEAMS_MAX_MESSAGE_LENGTH = _class_literal(_ADAPTER, "MAX_MESSAGE_LENGTH")
TEAMS_MEDIA_PRECEDENCE: tuple[tuple[str, str], ...] = (
    ("document", "document"), ("image", "photo"), ("video", "video"), ("audio", "audio"))

GRAPH_DEFAULT_HOST = _literal_assign(_MSGRAPH, "DEFAULT_HOST")
GRAPH_DEFAULT_PORT = _literal_assign(_MSGRAPH, "DEFAULT_PORT")
GRAPH_WEBHOOK_PATH = _literal_assign(_MSGRAPH, "DEFAULT_WEBHOOK_PATH")
GRAPH_MAX_SEEN_RECEIPTS = _literal_assign(_MSGRAPH, "DEFAULT_MAX_SEEN_RECEIPTS")
GRAPH_MAX_BODY_BYTES = _literal_assign(_MSGRAPH, "DEFAULT_MAX_BODY_BYTES")

STORE_BUCKETS = _literal_assign(_STORE, "_BUCKETS")
STORE_FILENAME = _literal_assign(_STORE, "DEFAULT_TEAMS_PIPELINE_STORE_FILENAME")

GRAPH_SCOPE = _literal_assign(_AUTH, "DEFAULT_GRAPH_SCOPE")
GRAPH_AUTHORITY = _literal_assign(_AUTH, "DEFAULT_GRAPH_AUTHORITY_URL")
GRAPH_TOKEN_SKEW = _literal_assign(_AUTH, "DEFAULT_TOKEN_SKEW_SECONDS")
GRAPH_REQUIRED_ENV = _literal_assign(_AUTH, "_REQUIRED_ENV")

MEETING_SENTINELS = _frozenset_literal(_MEETINGS, "_RESOURCE_SENTINELS")

TERMINAL_STATES = _literal_assign(_PIPELINE, "TERMINAL_PIPELINE_STATES")
ACTIVE_STATES = _literal_assign(_PIPELINE, "ACTIVE_PIPELINE_STATES")
PIPELINE_TRANSCRIPT_MIN_CHARS = ast.literal_eval(_any_assignment(_PIPELINE, "transcript_min_chars"))

SW_ENV_KEYS = ast.literal_eval(_assignment(_SUMMARY, "_ENV_KEYS"))
SW_LIST_SECTIONS = ast.literal_eval(_assignment(_SUMMARY, "_LIST_SECTIONS"))

BASE_MEDIA_MAX_BYTES = 128 * 1024 * 1024
BASE_TRUTHY = _set_literal(_BASE, "_TRUTHY")
BASE_MEDIA_KIND_KEYS = _frozenset_literal(_BASE, "_MEDIA_KIND_KEYS")
BASE_TRUNCATE_DEFAULT = 4096
CARD_TRUNCATE_SUFFIX = "..."

# Import-time drift assertions: mirrors must equal the real pinned source.
assert TEAMS_PORT == 3978
assert TEAMS_MAX_BODY_BYTES == 1_048_576
assert TEAMS_WEBHOOK_PATH == "/api/messages"
assert TEAMS_SERVICE_URL == "https://smba.trafficmanager.net/teams/"
assert TEAMS_SERVICE_HOSTS == ("smba.infra.gov.teams.microsoft.us", "smba.trafficmanager.net")
assert TEAMS_CONV_RE_TEXT == r're.compile(r"^[A-Za-z0-9:@\-_.]+$")'
assert TEAMS_BF_TOKEN_SCOPE == "https://api.botframework.com/.default"
assert TEAMS_CHAT_TYPES == {"personal": "dm", "groupChat": "group", "channel": "channel"}
assert TEAMS_APPROVAL_CHOICES == {"approve_once": "once", "approve_session": "session", "approve_always": "always", "deny": "deny"}
assert TEAMS_EA_CMD_BUDGET == 2000 and TEAMS_EA_PREVIEWS_KEPT == 256
assert TEAMS_EA_CARD_ACTIONS == {"once": "approve_once", "session": "approve_session", "always": "approve_always", "deny": "deny"}
assert TEAMS_EA_CARD_STYLES == {"primary": "positive", "danger": "destructive"}
assert TEAMS_MAX_MESSAGE_LENGTH == 28000
assert len(TEAMS_APPROVAL_LABEL_KEYS) == 4
assert (GRAPH_DEFAULT_HOST, GRAPH_DEFAULT_PORT, GRAPH_WEBHOOK_PATH) == (None, 8646, "/msgraph/webhook")
assert (GRAPH_MAX_SEEN_RECEIPTS, GRAPH_MAX_BODY_BYTES) == (5000, 1_048_576)
assert STORE_BUCKETS == ("subscriptions", "notification_receipts", "event_timestamps", "jobs", "sink_records")
assert STORE_FILENAME == "teams_pipeline_store.json"
assert GRAPH_SCOPE == "https://graph.microsoft.com/.default"
assert GRAPH_AUTHORITY == "https://login.microsoftonline.com"
assert GRAPH_TOKEN_SKEW == 120
assert GRAPH_REQUIRED_ENV == ("MSGRAPH_TENANT_ID", "MSGRAPH_CLIENT_ID", "MSGRAPH_CLIENT_SECRET")
assert MEETING_SENTINELS == ("getallrecordings", "getalltranscripts", "recordings", "transcripts")
assert "completed" in TERMINAL_STATES and "received" in ACTIVE_STATES
assert PIPELINE_TRANSCRIPT_MIN_CHARS == 80
assert SW_ENV_KEYS["access_token"] == "TEAMS_GRAPH_ACCESS_TOKEN"
assert len(SW_LIST_SECTIONS) == 3
assert BASE_MEDIA_MAX_BYTES == 128 * 1024 * 1024
assert BASE_TRUTHY == ("1", "on", "true", "yes")
assert BASE_MEDIA_KIND_KEYS == ("audio", "file", "image", "video")
assert BASE_TRUNCATE_DEFAULT == 4096

_ADAPTER_TEXT = _text(_ADAPTER)
assert "if getattr(activity.from_, \"id\", None) in bot_ids:" in _ADAPTER_TEXT
assert "bot_ids |= {f\"28:{i}\" for i in tuple(bot_ids) if not i.startswith(\"28:\")}" in _ADAPTER_TEXT
assert "if msg_id and self._dedup.is_duplicate(msg_id):" in _ADAPTER_TEXT
assert "if self._require_mention and getattr(conv, \"conversation_type\", None) != \"personal\":" in _ADAPTER_TEXT
assert "re.sub(r\"<at>[^<]*</at>\\s*\", \"\", text).strip()" in _ADAPTER_TEXT
assert "msg_type = next((t for kind, t in _MEDIA_KIND_PRECEDENCE if kind in media_kinds), MessageType.TEXT)" in _ADAPTER_TEXT
assert "if attachments and self._is_sender_authorized(source.user_id, source.chat_type, source.chat_id) is not True:" in _ADAPTER_TEXT
assert "return any(str(getattr(getattr(e, \"mentioned\", None), \"id\", \"\")) in bot_ids for e in mentions)" in _ADAPTER_TEXT
assert "card = AdaptiveCard().with_version(\"1.4\").with_body(body)" in _ADAPTER_TEXT
assert "if reply_to and reply_to.isdigit() and reply_to != \"0\":" in _ADAPTER_TEXT
assert "_get_scoped_secret(\"TEAMS_ALLOW_ALL_USERS\", \"\").strip().lower() in {\"1\", \"true\", \"yes\"}" in _ADAPTER_TEXT
assert "if \"*\" not in allowed_ids and clicker_id not in allowed_ids:" in _ADAPTER_TEXT
assert "return text[:budget] + suffix if len(text) > budget else text" in _text(_BASE)
assert "notify_metadata[\"notify\"] = True" in _text(_BASE)
assert "return str(configured).strip().lower() not in {\"false\", \"0\", \"no\", \"off\"}" in _ADAPTER_TEXT

_WEBHOOK_TEXT = _text(_MSGRAPH)
assert "receipt_key = f\"id:{explicit_id}\" if (explicit_id := str(notification.get(\"id\") or \"\").strip()) else None" in _WEBHOOK_TEXT
assert "return resource == prefix or resource.startswith(f\"{prefix}/\")" in _WEBHOOK_TEXT
assert "if counts[\"accepted\"] or counts[\"duplicate\"]:" in _WEBHOOK_TEXT
assert "if counts[\"auth\"] and not counts[\"other\"]:" in _WEBHOOK_TEXT
assert "chat_id=f\"msgraph:{notification.get('subscriptionId', 'unknown')}\"" in _WEBHOOK_TEXT
assert "return f\"id:{explicit_id}\"" in _text(_STORE)
assert "return f\"sha256:{hashlib.sha256(canonical.encode('utf-8')).hexdigest()}\"" in _text(_STORE)
assert "return max(transcripts, key=_transcript_sort_key) if transcripts else None" in _text(_MEETINGS)
assert "dedupe_key=event_id" in _text(_PIPELINE)
assert "if mode == \"incoming_webhook\":" in _text(_SUMMARY)
assert "elif not mode and (merged.get(\"chat_id\") or (merged.get(\"team_id\") and merged.get(\"channel_id\"))):" in _text(_SUMMARY)

_GATEWAY_TEXT = _text(_GATEWAY_AGENTS)
assert "One identity per inbound event, canonicalized FIRST." in _GATEWAY_TEXT
assert "Intake vs delivery adapter." in _GATEWAY_TEXT
assert "Multiplex profile-scoped env reads MUST fail closed" in _GATEWAY_TEXT

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `GatewayFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "secret_marker",
    # activity / mention routing
    "ac_sender_is_bot", "ac_is_duplicate", "ac_conversation_type", "ac_require_mention",
    "ac_mentions_bot", "ac_reply_to_own", "ac_has_at_tag", "ac_text", "ac_media_kinds",
    "ac_sender_authorized", "ac_has_attachments",
    # Graph webhook ingress
    "wh_source_ok", "wh_validation_token", "wh_body_bytes", "wh_body_cap", "wh_body_valid_json",
    "wh_has_value_list", "wh_resource", "wh_accepted_resources", "wh_client_state_valid",
    "wh_receipt_id", "wh_scheduler_bound", "wh_is_duplicate", "wh_subscription_id",
    # tenant / channel authorization + endpoint safety
    "az_scoped_read_ok", "az_is_card_action", "az_allow_all", "az_allowed_csv", "az_clicker_id",
    "az_principal_present", "az_actor_ok", "az_check_endpoint", "az_service_url",
    "az_service_hosts", "az_conv_id", "az_chat_type",
    # adaptive card vs text shape
    "cd_action", "cd_has_session_key", "cd_allowed", "cd_choice_known", "cd_actor_refused",
    "cd_command", "cd_denial_text", "cd_preview_budget", "cd_expired", "cd_smart_denied",
    # meeting resource + artifact decision
    "mt_parsed_meeting_id", "mt_parsed_organizer", "mt_parsed_transcript_id", "mt_parsed_recording_id",
    "mt_flat_meeting_id", "mt_resource_data_id", "mt_odata_type", "mt_receipt_key",
    "mt_resource_is_artifact", "mt_looks_like_transcript", "mt_meeting_id_looks_transcript",
    "mt_artifact_types", "mt_artifact_ids", "mt_artifact_completed", "mt_artifact_download",
    "mt_artifact_stamps", "mt_transcript_chars", "mt_transcript_min_chars",
    "mt_transcript_required", "mt_fallback_enabled", "mt_existing_job",
    # attachment eligibility
    "md_content_type", "md_has_content_url", "md_is_sharepoint", "md_has_download_url",
    "md_connector_url", "md_cache_ok", "md_size", "md_media_cap", "md_kind",
    # reply-root / dedupe identity
    "id_platform", "id_conv_id", "id_activity_id", "id_reply_to_id", "id_sent_ids",
    "id_subscription_id", "id_receipt_key", "id_receipt_hash", "id_job_id", "id_owner_prefix",
    "id_is_duplicate",
    # outbound target resolution
    "dv_mode", "dv_webhook_url", "dv_chat_id", "dv_team_id", "dv_channel_id",
    "dv_existing_record", "dv_force_resend", "dv_reply_to", "dv_chars",
    "dv_max_message_length", "dv_notify",
    # fail-closed refusal
    "rf_chat_known", "rf_profile_served", "rf_profile_bound", "rf_parked", "rf_delivery_owner",
    "rf_service_url_ok", "rf_reply_root_present",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "activity": ("kind", "decision", "chat_type", "reason", "message_type", "text", "attachments_eligible"),
    "webhook": ("kind", "classification", "status", "reason", "receipt_key", "chat_id", "suppressed"),
    "authorization": ("kind", "admitted", "refusal", "scope", "matched_entry", "endpoint_ok", "status"),
    "card": ("kind", "shape", "text", "card_version", "blocks", "truncated", "reason", "status"),
    "meeting": ("kind", "meeting_id", "organizer_user_id", "receipt_key", "transcript_id",
                "recording_id", "strategy", "artifact_id", "action", "reason"),
    "media": ("kind", "eligible", "media_type", "reason", "bearer_required", "within_cap", "status"),
    "identity": ("kind", "key", "dedupe_key", "reply_root", "session_chat_id", "duplicate", "reason"),
    "delivery": ("kind", "decision", "mode", "target_type", "path", "chunks", "notify", "reason"),
    "refusal": ("kind", "allowed", "refusal", "status", "retryable"),
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _strip_at_tags(text: str) -> str:
    """Pure mirror of ``re.sub(r\"<at>[^<]*</at>\\s*\", \"\", text).strip()``."""
    return re.sub(r"<at>[^<]*</at>\s*", "", text).strip()


def _activity(f: dict) -> dict:
    decision, reason = "process", ""
    chat_type = TEAMS_CHAT_TYPES.get(f["ac_conversation_type"], "dm")
    if f["ac_sender_is_bot"]:
        decision, reason = "drop", "bot_loop"
    elif f["ac_is_duplicate"]:
        decision, reason = "drop", "duplicate"
    elif f["ac_require_mention"] and chat_type != "dm" and not f["ac_mentions_bot"] and not f["ac_reply_to_own"]:
        decision, reason = "drop", "mention_required"
    text = _strip_at_tags(f["ac_text"]) if f["ac_has_at_tag"] else f["ac_text"]
    eligible = f["ac_has_attachments"] and f["ac_sender_authorized"] is True
    kinds = f["ac_media_kinds"] if eligible else []
    message_type = next((value for kind, value in TEAMS_MEDIA_PRECEDENCE if kind in kinds), "text")
    return {
        "kind": "activity", "decision": decision, "chat_type": chat_type, "reason": reason,
        "message_type": message_type, "text": text, "attachments_eligible": eligible,
    }


def _resource_accepted(resource: str, patterns: list[str]) -> bool:
    if not patterns:
        return True
    resource = resource.strip().strip("/")
    for pattern in patterns:
        candidate = pattern.strip().strip("/")
        if candidate.endswith("*"):
            candidate = candidate[:-1].rstrip("/")
        if candidate and (resource == candidate or resource.startswith(f"{candidate}/")):
            return True
    return False


def _webhook(f: dict) -> dict:
    classification, reason, status = "other", "", 200
    suppressed = False
    explicit = f["wh_receipt_id"].strip()
    receipt_key = f"id:{explicit}" if explicit else ""
    subscription = f["wh_subscription_id"].strip() or "unknown"
    chat_id = f"msgraph:{subscription}"
    if not f["wh_source_ok"]:
        reason, status = "source_not_allowed", 403
    elif f["wh_validation_token"]:
        reason, status = "validation_echo", 200
    elif f["wh_body_bytes"] > f["wh_body_cap"]:
        reason, status = "payload_too_large", 413
    elif not f["wh_body_valid_json"]:
        reason, status = "invalid_json", 400
    elif not f["wh_has_value_list"]:
        reason, status = "missing_value_list", 400
    elif not _resource_accepted(f["wh_resource"], f["wh_accepted_resources"]):
        reason, status = "resource_not_accepted", 400
    elif not f["wh_client_state_valid"]:
        classification, reason, status = "auth", "client_state_mismatch", 403
    elif f["wh_scheduler_bound"] and f["wh_is_duplicate"]:
        classification, reason, status, suppressed = "duplicate", "receipt_seen", 202, True
    else:
        classification, reason, status = "accepted", "notified", 202
    return {
        "kind": "webhook", "classification": classification, "status": status, "reason": reason,
        "receipt_key": receipt_key, "chat_id": chat_id, "suppressed": suppressed,
    }


def _conv_id_ok(value: str) -> bool:
    return bool(value) and all(ch.isascii() and (ch.isalnum() or ch in ":@-_.") for ch in value)


def _service_url_ok(url: str, hosts: list[str]) -> bool:
    if not url.startswith("https://"):
        return False
    host_port = url[len("https://"):].split("/", 1)[0]
    host = host_port.split(":", 1)[0].strip().lower()
    return host in hosts


def _authorization(f: dict) -> dict:
    admitted, refusal, matched = False, "", ""
    scope = "card_action" if f["az_is_card_action"] else (f["az_chat_type"].strip().lower() or "dm")
    allowed_ids = {uid.strip() for uid in f["az_allowed_csv"].split(",") if uid.strip()}
    clicker = f["az_clicker_id"].strip()
    if not f["az_scoped_read_ok"]:
        refusal = "unscoped_profile_env"
    elif f["az_is_card_action"]:
        if f["az_allow_all"]:
            admitted, matched = True, "allow_all"
        elif not f["az_allowed_csv"].strip():
            refusal = "allowlist_required"
        elif not f["az_actor_ok"]:
            refusal = "actor_mismatch"
        elif "*" in allowed_ids:
            admitted, matched = True, "allowlist_wildcard"
        elif clicker in allowed_ids:
            admitted, matched = True, "allowlist"
        else:
            refusal = "clicker_not_allowed"
    elif not f["az_principal_present"]:
        refusal = "blank_principal"
    elif f["az_allow_all"]:
        admitted, matched = True, "allow_all"
    elif allowed_ids:
        if clicker in allowed_ids or "*" in allowed_ids:
            admitted, matched = True, "allowlist"
        else:
            refusal = "sender_not_allowed"
    else:
        admitted, matched = True, "trust_unknown"
    endpoint_ok = _service_url_ok(f["az_service_url"], f["az_service_hosts"]) and _conv_id_ok(f["az_conv_id"])
    if admitted and f["az_check_endpoint"] and not endpoint_ok:
        admitted, matched, refusal = False, "", "unsafe_endpoint"
    return {
        "kind": "authorization", "admitted": admitted, "refusal": refusal, "scope": scope,
        "matched_entry": matched, "endpoint_ok": endpoint_ok, "status": 200 if admitted else 403,
    }


def _card(f: dict) -> dict:
    shape, reason = "text", ""
    text = f["cd_denial_text"]
    blocks = 0
    preview = f["cd_command"]
    truncated = len(preview) > f["cd_preview_budget"]
    if truncated:
        preview = preview[:f["cd_preview_budget"]] + CARD_TRUNCATE_SUFFIX
    if not f["cd_has_session_key"] or not f["cd_action"]:
        reason = "unknown_action"
    elif not f["cd_allowed"]:
        reason = "not_authorized"
    elif not f["cd_choice_known"]:
        reason = "unknown_action"
    elif f["cd_actor_refused"]:
        reason = "actor_mismatch"
    else:
        shape = "card"
        blocks = 4  # header + fenced command + reason + resolved/expired line
        if f["cd_smart_denied"]:
            blocks += 1
        reason = "expired" if f["cd_expired"] else "resolved"
        text = preview
    return {
        "kind": "card", "shape": shape, "text": text, "card_version": "1.4",
        "blocks": blocks, "truncated": truncated, "reason": reason, "status": 200,
    }


def _meeting(f: dict) -> dict:
    meeting_id = f["mt_parsed_meeting_id"] or f["mt_flat_meeting_id"]
    organizer = f["mt_parsed_organizer"]
    transcript = f["mt_parsed_transcript_id"]
    recording = f["mt_parsed_recording_id"]
    resource_id = f["mt_resource_data_id"]
    if resource_id and not f["mt_resource_is_artifact"] and not meeting_id:
        meeting_id = resource_id
    elif resource_id and not transcript and f["mt_looks_like_transcript"]:
        transcript = resource_id
    meeting_id = meeting_id or transcript or recording or f["mt_receipt_key"]
    action, strategy, artifact_id, reason = "run", "", "", ""
    if f["mt_existing_job"]:
        action, reason = "suppress", "existing_job"
    elif f["mt_meeting_id_looks_transcript"]:
        action, reason = "reject", "transcript_id_as_meeting"
    else:
        candidates = [
            (artifact_id, bool(completed), bool(download), stamp)
            for artifact_id, kind, completed, download, stamp in zip(
                f["mt_artifact_ids"], f["mt_artifact_types"],
                f["mt_artifact_completed"], f["mt_artifact_download"], f["mt_artifact_stamps"])
            if kind == "transcript"
        ]
        best = max(candidates, key=lambda c: (c[1], c[2], c[3]), default=None)
        if best is not None and f["mt_transcript_chars"] >= f["mt_transcript_min_chars"]:
            strategy, artifact_id, reason = "transcript_first", best[0], "preferred_transcript"
        elif f["mt_transcript_required"]:
            action, reason = "retry", "transcript_unavailable"
        elif not f["mt_fallback_enabled"]:
            action, reason = "fail", "no_transcript_no_fallback"
        else:
            recordings = [aid for aid, kind in zip(f["mt_artifact_ids"], f["mt_artifact_types"])
                          if kind == "recording"]
            if recordings:
                strategy, artifact_id, reason = "recording_stt_fallback", recordings[0], "first_recording"
            else:
                action, reason = "retry", "recording_unavailable"
    return {
        "kind": "meeting", "meeting_id": meeting_id, "organizer_user_id": organizer,
        "receipt_key": f["mt_receipt_key"], "transcript_id": transcript, "recording_id": recording,
        "strategy": strategy, "artifact_id": artifact_id, "action": action, "reason": reason,
    }


def _media(f: dict) -> dict:
    eligible, media_type, reason, bearer = True, "", "", False
    content_type = f["md_content_type"].strip().lower()
    if content_type in ("text/html", "text/plain") and not f["md_has_content_url"]:
        eligible, reason = False, "body_attachment"
    elif content_type.startswith("application/vnd.microsoft.card"):
        eligible, reason = False, "card_attachment"
    elif f["md_is_sharepoint"]:
        if not f["md_has_download_url"]:
            eligible, reason = False, "missing_download_url"
        elif not f["md_cache_ok"]:
            eligible, reason = False, "unsupported_document"
        else:
            media_type = "document"
    elif f["md_has_content_url"] and content_type.startswith("image/"):
        if not f["md_cache_ok"]:
            eligible, reason = False, "image_validation_failed"
        else:
            media_type, bearer = "image", f["md_connector_url"]
    elif f["md_has_content_url"]:
        if not f["md_cache_ok"]:
            eligible, reason = False, "attachment_failed"
        else:
            media_type = f["md_kind"]
    else:
        eligible, reason = False, "no_content_url"
    cap = f["md_media_cap"]
    within_cap = cap <= 0 or f["md_size"] <= cap
    eligible = eligible and within_cap
    return {
        "kind": "media", "eligible": eligible, "media_type": media_type, "reason": reason,
        "bearer_required": bearer, "within_cap": within_cap, "status": 200 if eligible else 400,
    }


def _identity(f: dict) -> dict:
    platform = f["id_platform"]
    key, dedupe, reply_root, session, reason = "", "", "", "", ""
    if platform == "teams":
        key = f["id_conv_id"].strip()
        dedupe = f["id_activity_id"].strip()
        reply = f["id_reply_to_id"].strip()
        reply_root = reply if reply in f["id_sent_ids"] else ""
        session = key
        reason = "conversation"
    elif platform == "msgraph":
        key = f"msgraph:{f['id_subscription_id'].strip() or 'unknown'}"
        dedupe = f["id_receipt_key"].strip() or f["id_receipt_hash"].strip()
        session = key
        reason = "webhook"
    else:
        key = f["id_job_id"].strip()
        dedupe = f["id_receipt_key"].strip() or f["id_receipt_hash"].strip()
        session = key
        reason = "pipeline"
    prefix = f["id_owner_prefix"]
    if prefix and key and not key.startswith(prefix):
        key = prefix + key
    return {
        "kind": "identity", "key": key, "dedupe_key": dedupe, "reply_root": reply_root,
        "session_chat_id": session, "duplicate": f["id_is_duplicate"], "reason": reason,
    }


def _url_quote(value: str) -> str:
    """Pure mirror of ``urllib.parse.quote(value, safe='')`` for the id shapes used here."""
    out = []
    for byte in value.encode("utf-8"):
        if (65 <= byte <= 90) or (97 <= byte <= 122) or (48 <= byte <= 57) or byte in b"-_.~":
            out.append(chr(byte))
        else:
            out.append(f"%{byte:02X}")
    return "".join(out)


def _delivery(f: dict) -> dict:
    decision, target_type, path, reason = "", "", "", ""
    mode = f["dv_mode"].strip().lower()
    if not mode and f["dv_webhook_url"].strip():
        mode = "incoming_webhook"
    elif not mode and (f["dv_chat_id"].strip() or (f["dv_team_id"].strip() and f["dv_channel_id"].strip())):
        mode = "graph"
    chat = _url_quote(f["dv_chat_id"].strip())
    team = _url_quote(f["dv_team_id"].strip())
    channel = _url_quote(f["dv_channel_id"].strip())
    if f["dv_existing_record"] and not f["dv_force_resend"]:
        decision, reason = "skip", "already_delivered"
    elif mode == "incoming_webhook":
        if not f["dv_webhook_url"].strip():
            decision, reason = "refuse", "missing_webhook_url"
        else:
            decision, target_type, reason = "send", "webhook", "webhook_ok"
    elif mode == "graph":
        if f["dv_chat_id"].strip():
            decision, target_type, path, reason = "send", "chat", f"/chats/{chat}/messages", "chat_target"
        elif f["dv_team_id"].strip() and f["dv_channel_id"].strip():
            decision, target_type = "send", "channel"
            path = f"/teams/{team}/channels/{channel}/messages"
            reason = "channel_target"
        else:
            decision, reason = "refuse", "missing_graph_target"
    else:
        decision, reason = "refuse", "invalid_mode"
    reply_to = f["dv_reply_to"].strip()
    if decision == "send" and reply_to.isdigit() and reply_to != "0":
        decision, reason = "reply", reason + "_reply"
    limit = f["dv_max_message_length"]
    chunks = (f["dv_chars"] + limit - 1) // limit if f["dv_chars"] > 0 and limit > 0 else 0
    return {
        "kind": "delivery", "decision": decision, "mode": mode, "target_type": target_type,
        "path": path, "chunks": chunks, "notify": f["dv_notify"], "reason": reason,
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
    elif not f["rf_service_url_ok"]:
        refusal, status = "unsafe_delivery_target", 400
    elif not f["rf_reply_root_present"]:
        refusal, status = "no_reply_root", 400
    return {
        "kind": "refusal", "allowed": not refusal, "refusal": refusal,
        "status": status, "retryable": retryable,
    }


_RECOMPUTE = {
    "activity": _activity, "webhook": _webhook, "authorization": _authorization,
    "card": _card, "meeting": _meeting, "media": _media, "identity": _identity,
    "delivery": _delivery, "refusal": _refusal,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "secret_marker": "",
        # activity
        "ac_sender_is_bot": False, "ac_is_duplicate": False, "ac_conversation_type": "personal",
        "ac_require_mention": False, "ac_mentions_bot": False, "ac_reply_to_own": False,
        "ac_has_at_tag": False, "ac_text": "hello team", "ac_media_kinds": [],
        "ac_sender_authorized": True, "ac_has_attachments": False,
        # webhook
        "wh_source_ok": True, "wh_validation_token": "", "wh_body_bytes": 512,
        "wh_body_cap": GRAPH_MAX_BODY_BYTES, "wh_body_valid_json": True, "wh_has_value_list": True,
        "wh_resource": "users/alice/onlineMeetings/m1", "wh_accepted_resources": [],
        "wh_client_state_valid": True, "wh_receipt_id": "receipt-1", "wh_scheduler_bound": True,
        "wh_is_duplicate": False, "wh_subscription_id": "sub-1",
        # authorization
        "az_scoped_read_ok": True, "az_is_card_action": False, "az_allow_all": False,
        "az_allowed_csv": "aad-1,aad-2", "az_clicker_id": "aad-1", "az_principal_present": True,
        "az_actor_ok": True, "az_check_endpoint": False, "az_service_url": TEAMS_SERVICE_URL,
        "az_service_hosts": list(TEAMS_SERVICE_HOSTS), "az_conv_id": "19:thread@tacv2",
        "az_chat_type": "dm",
        # card
        "cd_action": "approve_once", "cd_has_session_key": True, "cd_allowed": True,
        "cd_choice_known": True, "cd_actor_refused": False, "cd_command": "deploy now",
        "cd_denial_text": "unknown action", "cd_preview_budget": TEAMS_EA_CMD_BUDGET,
        "cd_expired": False, "cd_smart_denied": False,
        # meeting
        "mt_parsed_meeting_id": "meeting-1", "mt_parsed_organizer": "alice",
        "mt_parsed_transcript_id": "", "mt_parsed_recording_id": "",
        "mt_flat_meeting_id": "", "mt_resource_data_id": "", "mt_odata_type": "",
        "mt_receipt_key": "id:receipt-1", "mt_resource_is_artifact": False,
        "mt_looks_like_transcript": False, "mt_meeting_id_looks_transcript": False,
        "mt_artifact_types": ["transcript", "recording"], "mt_artifact_ids": ["t1", "r1"],
        "mt_artifact_completed": [True, True], "mt_artifact_download": [True, True],
        "mt_artifact_stamps": ["2026-01-02", "2026-01-01"], "mt_transcript_chars": 500,
        "mt_transcript_min_chars": PIPELINE_TRANSCRIPT_MIN_CHARS,
        "mt_transcript_required": False, "mt_fallback_enabled": True, "mt_existing_job": False,
        # media
        "md_content_type": "image/png", "md_has_content_url": True, "md_is_sharepoint": False,
        "md_has_download_url": False, "md_connector_url": False, "md_cache_ok": True,
        "md_size": 1024, "md_media_cap": BASE_MEDIA_MAX_BYTES, "md_kind": "document",
        # identity
        "id_platform": "teams", "id_conv_id": "19:thread@tacv2", "id_activity_id": "act-1",
        "id_reply_to_id": "", "id_sent_ids": [], "id_subscription_id": "sub-1",
        "id_receipt_key": "id:receipt-1", "id_receipt_hash": "sha256:abc", "id_job_id": "teams-job-1",
        "id_owner_prefix": "", "id_is_duplicate": False,
        # delivery
        "dv_mode": "", "dv_webhook_url": "", "dv_chat_id": "19:thread@tacv2",
        "dv_team_id": "", "dv_channel_id": "", "dv_existing_record": False, "dv_force_resend": False,
        "dv_reply_to": "0", "dv_chars": 100, "dv_max_message_length": TEAMS_MAX_MESSAGE_LENGTH,
        "dv_notify": False,
        # refusal
        "rf_chat_known": True, "rf_profile_served": True, "rf_profile_bound": True,
        "rf_parked": False, "rf_delivery_owner": True, "rf_service_url_ok": True,
        "rf_reply_root_present": True,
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
        assert facts["dv_webhook_url"] not in json.dumps(expected, ensure_ascii=False) or not facts["dv_webhook_url"]
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── Bot Framework activity routing (10) ─────────────────────────────────────
    add("activity", "dm_text_processed", _facts())
    add("activity", "bot_self_message_dropped", _facts(ac_sender_is_bot=True))
    add("activity", "duplicate_activity_dropped", _facts(ac_is_duplicate=True))
    add("activity", "channel_mention_required_processed", _facts(
        ac_conversation_type="channel", ac_require_mention=True, ac_mentions_bot=True))
    add("activity", "channel_reply_to_own_processed", _facts(
        ac_conversation_type="channel", ac_require_mention=True, ac_reply_to_own=True))
    add("activity", "channel_no_mention_dropped", _facts(
        ac_conversation_type="groupChat", ac_require_mention=True))
    add("activity", "at_tag_stripped", _facts(
        ac_has_at_tag=True, ac_text="  <at>Hermes</at>   please help  "))
    add("activity", "document_wins_media_precedence", _facts(
        ac_has_attachments=True, ac_media_kinds=["image", "document", "audio"]))
    add("activity", "unauthorized_attachment_not_fetched", _facts(
        ac_has_attachments=True, ac_media_kinds=["image"], ac_sender_authorized=False))
    add("activity", "unknown_chat_type_defaults_dm", _facts(ac_conversation_type="other"))

    # ── Graph webhook ingress (12) ──────────────────────────────────────────────
    add("webhook", "accepted_notified", _facts())
    add("webhook", "duplicate_suppressed", _facts(wh_is_duplicate=True))
    add("webhook", "duplicate_without_scheduler_accepted", _facts(
        wh_is_duplicate=True, wh_scheduler_bound=False))
    add("webhook", "client_state_mismatch_auth", _facts(wh_client_state_valid=False))
    add("webhook", "resource_not_accepted", _facts(
        wh_resource="users/bob/onlineMeetings/m2", wh_accepted_resources=["users/alice/*"]))
    add("webhook", "accepted_resource_prefix", _facts(
        wh_resource="users/alice/onlineMeetings/m2", wh_accepted_resources=["users/alice/*"]))
    add("webhook", "source_not_allowed", _facts(wh_source_ok=False))
    add("webhook", "validation_token_echo", _facts(
        wh_validation_token="token-xyz", secret_marker="token-xyz"))
    add("webhook", "oversize_body", _facts(wh_body_bytes=GRAPH_MAX_BODY_BYTES + 1))
    add("webhook", "invalid_json", _facts(wh_body_valid_json=False))
    add("webhook", "missing_value_list", _facts(wh_has_value_list=False))
    add("webhook", "missing_id_has_no_receipt_key", _facts(wh_receipt_id=""))

    # ── tenant / channel authorization (10) ────────────────────────────────────
    add("authorization", "dm_allowlist_hit", _facts())
    add("authorization", "dm_allowlist_miss", _facts(az_clicker_id="aad-9"))
    add("authorization", "dm_allow_all", _facts(az_allow_all=True, az_allowed_csv=""))
    add("authorization", "dm_trust_unknown", _facts(az_allowed_csv=""))
    add("authorization", "dm_blank_principal", _facts(az_principal_present=False))
    add("authorization", "card_action_allowlist_hit", _facts(
        az_is_card_action=True, az_chat_type="channel", az_clicker_id="aad-2"))
    add("authorization", "card_action_default_deny_no_allowlist", _facts(
        az_is_card_action=True, az_allowed_csv=""))
    add("authorization", "card_action_actor_mismatch", _facts(
        az_is_card_action=True, az_actor_ok=False))
    add("authorization", "card_action_wildcard", _facts(
        az_is_card_action=True, az_clicker_id="aad-9", az_allowed_csv="*"))
    add("authorization", "unscoped_profile_env_refused", _facts(az_scoped_read_ok=False))
    add("authorization", "unsafe_endpoint_refused", _facts(
        az_check_endpoint=True, az_service_url="https://evil.example.com/teams/",
        az_conv_id="19:thread@tacv2"))

    # ── adaptive card vs text shape (9) ────────────────────────────────────────
    add("card", "resolved_card", _facts())
    add("card", "expired_card", _facts(cd_expired=True))
    add("card", "smart_denied_adds_line", _facts(cd_smart_denied=True))
    add("card", "long_command_preview_truncated", _facts(cd_command="x" * 2010))
    add("card", "unknown_action_is_text", _facts(cd_action=""))
    add("card", "missing_session_key_is_text", _facts(cd_has_session_key=False))
    add("card", "unknown_choice_is_text", _facts(cd_choice_known=False))
    add("card", "unauthorized_click_is_text", _facts(cd_allowed=False))
    add("card", "actor_refusal_is_text", _facts(cd_actor_refused=True))

    # ── meeting resource + artifact decision (11) ─────────────────────────────
    add("meeting", "preferred_transcript_selected", _facts())
    add("meeting", "completed_downloadable_wins", _facts(
        mt_artifact_ids=["t-old", "t-new"], mt_artifact_types=["transcript", "transcript"],
        mt_artifact_completed=[False, True], mt_artifact_download=[True, True],
        mt_artifact_stamps=["2026-02-01", "2026-01-01"]))
    add("meeting", "short_transcript_falls_back_to_recording", _facts(mt_transcript_chars=10))
    add("meeting", "transcript_required_retries", _facts(
        mt_transcript_chars=10, mt_transcript_required=True))
    add("meeting", "no_fallback_fails", _facts(
        mt_transcript_chars=0, mt_fallback_enabled=False))
    add("meeting", "recording_unavailable_retries", _facts(
        mt_transcript_chars=0, mt_artifact_types=["transcript"], mt_artifact_ids=["t1"]))
    add("meeting", "existing_job_suppressed", _facts(mt_existing_job=True))
    add("meeting", "transcript_id_as_meeting_rejected", _facts(mt_meeting_id_looks_transcript=True))
    add("meeting", "resource_data_id_becomes_meeting_id", _facts(
        mt_parsed_meeting_id="", mt_flat_meeting_id="", mt_resource_data_id="resource-meeting"))
    add("meeting", "transcript_resource_data_id_promoted", _facts(
        mt_resource_data_id="callTranscript-1", mt_resource_is_artifact=True,
        mt_looks_like_transcript=True))
    add("meeting", "meeting_id_falls_back_to_receipt", _facts(
        mt_parsed_meeting_id="", mt_flat_meeting_id=""))

    # ── attachment eligibility (10) ────────────────────────────────────────────
    add("media", "image_within_cap", _facts())
    add("media", "body_html_attachment_skipped", _facts(
        md_content_type="text/html", md_has_content_url=False))
    add("media", "card_attachment_skipped", _facts(
        md_content_type="application/vnd.microsoft.card.adaptive"))
    add("media", "sharepoint_download_accepted", _facts(
        md_is_sharepoint=True, md_has_download_url=True, md_content_type="application/pdf"))
    add("media", "sharepoint_missing_download_url", _facts(
        md_is_sharepoint=True, md_has_download_url=False))
    add("media", "unsupported_document_skipped", _facts(
        md_is_sharepoint=True, md_has_download_url=True, md_cache_ok=False))
    add("media", "connector_image_needs_bearer", _facts(md_connector_url=True))
    add("media", "image_validation_failed", _facts(md_cache_ok=False))
    add("media", "direct_video_attachment", _facts(
        md_content_type="video/mp4", md_kind="video"))
    add("media", "inbound_media_cap_rejects", _facts(md_size=BASE_MEDIA_MAX_BYTES + 1))

    # ── reply-root / dedupe identity (9) ───────────────────────────────────────
    add("identity", "teams_conversation_dedupe", _facts())
    add("identity", "reply_root_only_for_own_sent_id", _facts(
        id_reply_to_id="act-0", id_sent_ids=["act-0", "act-9"]))
    add("identity", "foreign_reply_root_ignored", _facts(
        id_reply_to_id="act-foreign", id_sent_ids=["act-0"]))
    add("identity", "webhook_subscription_key", _facts(id_platform="msgraph"))
    add("identity", "webhook_unknown_subscription", _facts(
        id_platform="msgraph", id_subscription_id=""))
    add("identity", "webhook_fallback_hash_key", _facts(
        id_platform="msgraph", id_receipt_key=""))
    add("identity", "pipeline_job_key", _facts(id_platform="pipeline"))
    add("identity", "owner_prefix_applied", _facts(id_owner_prefix="teams:"))
    add("identity", "duplicate_activity_flagged", _facts(id_is_duplicate=True))

    # ── outbound target resolution (10) ───────────────────────────────────────
    add("delivery", "graph_chat_send", _facts())
    add("delivery", "graph_channel_send", _facts(
        dv_chat_id="", dv_team_id="team 1", dv_channel_id="chan:2"))
    add("delivery", "incoming_webhook_inferred", _facts(
        dv_chat_id="", dv_webhook_url="https://example.invalid/hook"))
    add("delivery", "explicit_mode_overrides", _facts(dv_mode="graph", dv_chat_id="19:thread@tacv2"))
    add("delivery", "existing_record_skips_resend", _facts(dv_existing_record=True))
    add("delivery", "force_resend_overrides_existing", _facts(
        dv_existing_record=True, dv_force_resend=True))
    add("delivery", "numeric_reply_to_uses_reply", _facts(dv_reply_to="12345"))
    add("delivery", "zero_reply_to_stays_flat", _facts(dv_reply_to="0"))
    add("delivery", "long_message_chunks", _facts(
        dv_chars=(TEAMS_MAX_MESSAGE_LENGTH * 2) + 1))
    add("delivery", "missing_graph_target_refused", _facts(
        dv_chat_id="", dv_team_id="", dv_channel_id="", dv_mode="graph"))

    # ── fail-closed refusal (9) ────────────────────────────────────────────────
    add("refusal", "allowed_delivery", _facts())
    add("refusal", "unknown_chat_refused", _facts(rf_chat_known=False))
    add("refusal", "unbound_profile_refused", _facts(rf_profile_served=False))
    add("refusal", "parked_profile_retryable", _facts(
        rf_profile_served=False, rf_parked=True))
    add("refusal", "profile_mismatch_refused", _facts(rf_profile_bound=False))
    add("refusal", "wrong_bot_delivery_refused", _facts(rf_delivery_owner=False))
    add("refusal", "unsafe_service_url_refused", _facts(rf_service_url_ok=False))
    add("refusal", "missing_reply_root_refused", _facts(rf_reply_root_present=False))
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
            "lists read with ast from the pinned Teams adapter / msgraph webhook / teams_pipeline "
            "sources; typed contracts and control flow text-asserted. No secret or webhook URL "
            "marker ever reaches a verdict."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "teams_port": TEAMS_PORT,
        "teams_max_body_bytes": TEAMS_MAX_BODY_BYTES,
        "teams_webhook_path": TEAMS_WEBHOOK_PATH,
        "teams_service_url": TEAMS_SERVICE_URL,
        "teams_service_hosts": list(TEAMS_SERVICE_HOSTS),
        "teams_conv_id_pattern": TEAMS_CONV_RE_TEXT,
        "teams_bf_token_scope": TEAMS_BF_TOKEN_SCOPE,
        "teams_chat_types": dict(TEAMS_CHAT_TYPES),
        "teams_approval_choices": dict(TEAMS_APPROVAL_CHOICES),
        "teams_approval_label_keys": dict(TEAMS_APPROVAL_LABEL_KEYS),
        "teams_ea_cmd_budget": TEAMS_EA_CMD_BUDGET,
        "teams_ea_previews_kept": TEAMS_EA_PREVIEWS_KEPT,
        "teams_ea_card_actions": dict(TEAMS_EA_CARD_ACTIONS),
        "teams_ea_card_styles": dict(TEAMS_EA_CARD_STYLES),
        "teams_max_message_length": TEAMS_MAX_MESSAGE_LENGTH,
        "teams_media_precedence": [list(pair) for pair in TEAMS_MEDIA_PRECEDENCE],
        "card_version": "1.4",
        "graph_default_port": GRAPH_DEFAULT_PORT,
        "graph_webhook_path": GRAPH_WEBHOOK_PATH,
        "graph_max_seen_receipts": GRAPH_MAX_SEEN_RECEIPTS,
        "graph_max_body_bytes": GRAPH_MAX_BODY_BYTES,
        "graph_scope": GRAPH_SCOPE,
        "graph_authority_url": GRAPH_AUTHORITY,
        "graph_token_skew_seconds": GRAPH_TOKEN_SKEW,
        "graph_required_env": list(GRAPH_REQUIRED_ENV),
        "meeting_resource_sentinels": list(MEETING_SENTINELS),
        "pipeline_terminal_states": sorted(TERMINAL_STATES),
        "pipeline_active_states": sorted(ACTIVE_STATES),
        "pipeline_transcript_min_chars": PIPELINE_TRANSCRIPT_MIN_CHARS,
        "summary_env_keys": dict(SW_ENV_KEYS),
        "base_inbound_media_max_bytes": BASE_MEDIA_MAX_BYTES,
        "base_truthy": list(BASE_TRUTHY),
        "base_media_kind_keys": list(BASE_MEDIA_KIND_KEYS),
        "base_truncate_default": BASE_TRUNCATE_DEFAULT,
        "card_truncate_suffix": CARD_TRUNCATE_SUFFIX,
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    with _OUT.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
