"""Record deterministic SIGNAL PLATFORM DECISION CORE results from pinned Python.

The Rust port (``rust/hermes_backend/src/gateway_signal.rs``) is a pure decision
layer over injected facts. Every expected value here is computed by a stdlib-only
mirror of the REAL pinned sources; the mirror is pinned to those sources with
``ast`` token asserts (plus literal text asserts for the two non-Python
authorities), so a drifted decision constant or renamed helper refuses to
regenerate fixtures.

Read sources (no network, no credentials, no user state, no live signal-cli):

* ``plugins/platforms/signal/`` — adapter, formatting, rate limit, registration,
  env bridge and the standalone sender's target convention.
* ``gateway/platforms/base.py`` / ``event.py`` / ``helpers.py`` /
  ``send_targets.py`` — sender authz, command parsing, opaque-log helpers.
* ``gateway/authz_mixin.py`` / ``slash_access.py`` — allowlist chain, pairing,
  DM vs group admins.
* ``utils/env.py`` — the truthy vocabulary used by ``SIGNAL_REQUIRE_MENTION``.
* ``gateway/AGENTS.md`` — ingress/egress guards and profile-scope invariants.
* ``rust/hermes_contracts/src/gateway_adapters.rs`` — the FIELD-NAME mirror;
  read only, never duplicated here (the core consumes opaque ids).

NO gateway module is imported. The only imports are the Python standard library.

Run with the pinned test python:
  <test python> migration/gen_gateway_signal_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_signal.json"

# --------------------------------------------------------------------------- #
# AST freshness guard — pin the exact decision points this core models.
# Each entry is (source path, required string/numeric/name tokens). A missing
# pin means the source drifted and the mirror must be reviewed first.
# --------------------------------------------------------------------------- #
_PINS: dict[str, tuple[str, ...]] = {
    "plugins/platforms/signal/adapter.py": (
        "_parse_comma_list", "_guess_extension", "_render_mentions",
        "_is_signal_service_id", "_looks_like_e164_number", "validate_signal_config",
        "SignalAdapter", "SIGNAL_MAX_ATTACHMENT_SIZE", "MAX_MESSAGE_LENGTH",
        "_QUOTE_AUTHOR_KEYS", "_unwrap_sync_message", "_apply_group_mention_rules",
        "_collect_attachments", "_handle_envelope", "_group_allowed",
        "_remember_recipient_identifiers", "_extract_quote_author",
        "_quote_references_own_message", "_remember_sent_message_timestamp",
        "_resolve_recipient", "_with_target", "_fetch_attachment", "_rpc",
        "_validate_send_result", "_split_signal_formatted_message", "_rpc_send",
        "_track_sent_timestamp", "_consume_sent_timestamp", "send_typing",
        "_resolve_image_path", "send_multiple_images", "_send_attachment_batch",
        "_send_reaction_rpc", "send_reaction", "remove_reaction",
        "_extract_reaction_target", "_reactions_enabled", "on_processing_start",
        "on_processing_complete", "get_chat_info", "sourceNumber", "sourceUuid",
        "storyMessage", "dataMessage", "editMessage", "groupInfo", "groupId",
        "groupName", "quote", "authorName", "authorProfileName", "mentions",
        "attachments", "contentType", "timestamp_ms", "targetAuthor",
        "targetTimestamp", "sendTyping", "sendReaction", "group:", "SUCCESS",
        "RATE_LIMIT_FAILURE", "100", "1024", "8000", "512", "500", "300.0",
    ),
    "plugins/platforms/signal/register.py": (
        "_parse_send_target", "NOT_EXPLICIT", "StandaloneSendPolicy",
        "MAX_MESSAGE_LENGTH", "SIGNAL_HOME_CHANNEL", "SIGNAL_ALLOWED_USERS",
        "group:", "signal",
    ),
    "plugins/platforms/signal/gateway_env.py": (
        "ENV_ENABLE_CREDENTIALS", "ENV_OVERRIDES", "home_step",
        "AUTHZ", "SIGNAL_HTTP_URL", "SIGNAL_ACCOUNT", "SIGNAL_IGNORE_STORIES",
        "ignore_stories", "SIGNAL_ALLOWED_USERS", "SIGNAL_ALLOW_ALL_USERS",
        "allowlist_suppresses_pairing",
    ),
    "plugins/platforms/signal/signal_format.py": (
        "markdown_to_signal", "_utf16_len", "MONOSPACE", "BOLD", "ITALIC",
        "STRIKETHROUGH", "40",
    ),
    "plugins/platforms/signal/signal_rate_limit.py": (
        "SIGNAL_MAX_ATTACHMENTS_PER_MSG", "32", "SIGNAL_RATE_LIMIT_MAX_ATTEMPTS",
        "2", "SIGNAL_BATCH_PACING_NOTICE_THRESHOLD", "10.0", "60.0", "5.0",
        "_signal_send_timeout", "SignalAttachmentScheduler", "feedback",
        "estimate_wait",
    ),
    "plugins/platforms/signal/standalone.py": (
        "_send_signal", "standalone_send", "SIGNAL_MAX_ATTACHMENTS_PER_MSG",
        "groupId", "recipient", "attachments",
    ),
    "utils/env.py": (
        "TRUTHY_STRINGS", "is_truthy_value", "1", "true", "yes", "on",
    ),
    "gateway/platforms/base.py": (
        "_is_sender_authorized", "build_source", "_canonicalize",
        "_drop_unresolved", "_session_key_profile", "configured_bot_user",
        "_enqueue_text_event", "_keep_typing", "set_authorization_check",
        "is_bot", "thread_id",
    ),
    "gateway/platforms/event.py": (
        "MessageEvent", "is_command", "get_command", "get_command_args",
        "_command_text", "_ATTACHMENT_REF_RE", "——", "–",
        "allow_gateway_control",
    ),
    "gateway/authz_mixin.py": (
        "_principal_authorized", "_chat_scoped_grant", "_is_user_authorized",
        "_allows", "_coerce_allow_set", "_env_truthy", "is_approved", "pair",
        "ignore", "group", "forum", "mentions", "all",
        "GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS",
    ),
    "gateway/slash_access.py": (
        "policy_from_extra", "policy_for_chat_type", "_SCOPE_KEYS",
        "group_allow_admin_from", "allow_admin_from", "user_allowed_commands",
        "help", "whoami", "deny", "approve",
    ),
    "gateway/platforms/helpers.py": ("hash_for_log", "redact_phone", "****"),
    "gateway/platforms/send_targets.py": (
        "NOT_EXPLICIT", "StandaloneSendPolicy", "parse_nonempty",
    ),
}

# Non-Python authorities: literal text pins only (no imports, no exec).
_TEXT_PINS: dict[str, tuple[str, ...]] = {
    "gateway/AGENTS.md": (
        "## The gateway has TWO message guards",
        "No user content in INFO+ logs",
        "## Profile scope (adapters, turns, and everything between turns)",
        "**Token locks.**",
        "Multiplex profile-scoped env reads MUST fail closed",
    ),
    "rust/hermes_contracts/src/gateway_adapters.rs": (
        "pub type AdapterDef",
        "pub static ADAPTERS",
        "pub fn config_keys_for",
    ),
}


def _ast_tokens(rel: str) -> set[str]:
    """String constants + identifiers/attributes/names present in one source."""
    tree = ast.parse((_REPO / rel).read_text(encoding="utf-8"))
    tokens: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant):
            if isinstance(node.value, str):
                tokens.add(node.value)
            elif isinstance(node.value, (int, float)) and not isinstance(node.value, bool):
                tokens.add(str(node.value))
        elif isinstance(node, ast.Name):
            tokens.add(node.id)
        elif isinstance(node, ast.Attribute):
            tokens.add(node.attr)
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            tokens.add(node.name)
    return tokens


def assert_source_pins() -> None:
    """Fail loudly before writing anything if a pinned decision point drifted."""
    for rel, required in _PINS.items():
        tokens = _ast_tokens(rel)
        missing = [pin for pin in required if pin not in tokens]
        if missing:
            raise AssertionError(f"{rel} no longer contains pinned tokens: {missing}")
    for rel, required in _TEXT_PINS.items():
        text = (_REPO / rel).read_text(encoding="utf-8")
        missing = [pin for pin in required if pin not in text]
        if missing:
            raise AssertionError(f"{rel} no longer contains pinned text: {missing}")


# --------------------------------------------------------------------------- #
# Python mirror of the Rust decision core (stdlib only; one function per Rust fn)
# --------------------------------------------------------------------------- #
TRUTHY = frozenset({"1", "true", "yes", "on"})
REACTIONS_DISABLED = frozenset({"false", "0", "no"})
AUTHZ_TRUTHY = frozenset({"true", "1", "yes"})
ALWAYS_ALLOWED_FOR_USERS = frozenset({"help", "whoami"})
CLOSED_FINGERPRINT = "closed"
SIGNAL_MAX_ATTACHMENT_SIZE = 100 * 1024 * 1024
SIGNAL_MAX_ATTACHMENTS_PER_MSG = 32
SIGNAL_MAX_MESSAGE_LENGTH = 8000
_UUID_RE = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)


def truthy(raw: str) -> bool:
    return raw.strip().lower() in TRUTHY


def reactions_enabled(raw: str) -> bool:
    return raw.strip().lower() not in REACTIONS_DISABLED


def authz_truthy(raw: str) -> bool:
    return raw.strip().lower() in AUTHZ_TRUTHY


def coerce_allow_set(raw: list[str]) -> list[str]:
    return sorted({entry.strip() for entry in raw if entry.strip()})


def allows(allowed: list[str], candidate: str) -> bool:
    return bool(candidate) and ("*" in allowed or candidate in allowed)


def normalize_profile_name(raw: str) -> str | None:
    stripped = raw.strip()
    if not stripped:
        return None
    return "default" if stripped.casefold() == "default" else stripped.lower()


def is_e164(value: str) -> bool:
    return value.startswith("+") and value[1:].isdigit() and 7 <= len(value) - 1 <= 15


def is_service_id(value: str) -> bool:
    return value.startswith(("PNI:", "u:")) or bool(_UUID_RE.fullmatch(value))


def identity_kind(value: str) -> str:
    if not value:
        return "none"
    if is_e164(value):
        return "e164"
    if is_service_id(value):
        return "service_id"
    return "opaque"


def ceil_div(value: int, divisor: int) -> int:
    if divisor == 0:
        return 1
    positive = max(1, value)
    return (positive + divisor - 1) // divisor


def signal_send_timeout(n: int) -> int:
    return 30 if n <= 0 else max(60, 5 * n)


def message_chunks(text_length: int, max_length: int) -> int:
    return ceil_div(text_length, max_length)


# -- A. envelope ------------------------------------------------------------ #
def decide_envelope(f: dict[str, Any]) -> dict[str, Any]:
    chat_kind = "group" if f["is_group"] else "dm"
    kind = f["kind"]

    def result(verdict: str, dispatch: bool, send_typing: bool, send_reaction: bool) -> dict[str, Any]:
        return {
            "verdict": verdict,
            "chat_kind": chat_kind,
            "dispatch": dispatch,
            "send_typing": send_typing,
            "send_reaction": send_reaction,
        }

    if kind == "typing":
        if f["typing_cooldown_active"] or f["typing_failures"] >= 3:
            return result("typing_skipped", False, False, False)
        return result("typing_send", False, True, False)
    if kind == "reaction":
        if (not f["reactions_on"] or not f["reaction_sender_allowlisted"]
                or f["authorization"] is False):
            return result("reaction_suppressed", False, False, False)
        if f["phase"] == "start":
            if f["reaction_target_present"]:
                return result("reaction_eyes", False, False, True)
            return result("reaction_noop", False, False, False)
        if (f["outcome"] == "cancelled" or not f["eyes_sent"]
                or not f["reaction_target_present"]):
            return result("reaction_noop", False, False, False)
        if f["outcome"] == "success":
            return result("reaction_success", False, False, True)
        if f["outcome"] == "failure":
            return result("reaction_failure", False, False, True)
        return result("reaction_noop", False, False, False)
    if kind == "message":
        if not f["sender_present"]:
            verdict = "drop_no_sender"
        elif f["is_sync_echo"]:
            verdict = "drop_echo"
        elif f["is_self_sender"] and not f["is_note_to_self"]:
            verdict = "drop_self"
        elif f["is_story"] and f["ignore_stories"]:
            verdict = "drop_story"
        elif not f["has_data_message"]:
            verdict = "drop_no_data"
        elif f["is_group"] and not f["group_allowed"]:
            verdict = "drop_group_not_allowed"
        elif f["require_mention"] and not f["bot_mentioned"]:
            verdict = "drop_not_mentioned"
        elif not f["has_content"]:
            verdict = "drop_contentless"
        elif f["is_group"]:
            verdict = "dispatch_group"
        else:
            verdict = "dispatch_dm"
        return result(verdict, verdict in {"dispatch_dm", "dispatch_group"}, False, False)
    return result("unknown_kind", False, False, False)


# -- B. authz --------------------------------------------------------------- #
def decide_authz(f: dict[str, Any]) -> dict[str, Any]:
    sender_kind = identity_kind(f["sender"])
    grant: str | None
    if f["trusted_upstream"]:
        grant = "trusted_upstream"
    elif f["is_group"] and f["chat_id_present"] and f["group_chat_allowed"]:
        grant = "group_chat_allowed"
    elif f["is_bot"] and f["allow_bots_mode"] in {"mentions", "all"}:
        grant = "allow_bots"
    elif not f["sender_present"] or not f["sender"]:
        grant = None
    elif f["platform_allow_all"]:
        grant = "allow_all_grant"
    elif f["role_authorized"]:
        grant = "role_authorized"
    elif f["pairing_approved"]:
        grant = "pairing_approved"
    else:
        allowed = sorted(set(
            coerce_allow_set(f["dm_allowed"])
            + coerce_allow_set(f["group_allowed_users"])
            + coerce_allow_set(f["global_allowed"])
        ))
        if allowed:
            grant = "allowlist_hit" if allows(allowed, f["sender"]) else None
        elif f["own_policy_verdict"] is not None:
            grant = "own_policy" if f["own_policy_verdict"] is True else None
        elif allows(coerce_allow_set(f["adapter_extra_allow"]), f["sender"]):
            grant = "adapter_extra"
        elif f["global_allow_all"]:
            grant = "global_allow_all"
        else:
            grant = None
    if grant is None:
        return {
            "verdict": "unauthorized", "authorized": False,
            "dispatch": False, "sender_kind": sender_kind,
        }
    if f["is_bot"] and (f["bot_loop_blocked"] or not f["bot_loop_admitted"]):
        return {
            "verdict": "dropped_bot_loop", "authorized": True,
            "dispatch": False, "sender_kind": sender_kind,
        }
    return {
        "verdict": grant, "authorized": True,
        "dispatch": True, "sender_kind": sender_kind,
    }


# -- C. media --------------------------------------------------------------- #
def classify_media(mimes: list[str]) -> str:
    if not mimes:
        return "text"
    if any(m.startswith("audio/") for m in mimes):
        return "voice"
    if any(m.startswith("image/") for m in mimes):
        return "photo"
    if any(m.startswith("video/") for m in mimes):
        return "video"
    return "document"


def decide_media(f: dict[str, Any]) -> dict[str, Any]:
    if f["direction"] == "outbound":
        if not f["outbound_file_present"]:
            verdict = "outbound_missing"
        elif f["outbound_file_size"] > f["max_attachment_bytes"]:
            verdict = "outbound_oversize"
        elif f["batch_count"] == 0:
            verdict = "empty_batch"
        else:
            verdict = "outbound_accepted"
        return {
            "verdict": verdict, "accepted": 0, "skipped_oversize": 0,
            "skipped_no_id": 0, "message_kind": "text",
            "batches": ceil_div(f["batch_count"], SIGNAL_MAX_ATTACHMENTS_PER_MSG),
            "send_timeout_seconds": signal_send_timeout(f["batch_count"]),
        }
    if f["ignore_attachments"] or not f["attachments"]:
        return {
            "verdict": "text_only", "accepted": 0, "skipped_oversize": 0,
            "skipped_no_id": 0, "message_kind": "text", "batches": 0,
            "send_timeout_seconds": 30,
        }
    if f["sender_authorized"] is not True:
        return {
            "verdict": "skipped_unauthorized", "accepted": 0,
            "skipped_oversize": 0, "skipped_no_id": len(f["attachments"]),
            "message_kind": "text", "batches": 0, "send_timeout_seconds": 30,
        }
    mimes: list[str] = []
    oversize = no_id = 0
    for att in f["attachments"]:
        if not att["id_present"]:
            no_id += 1
        elif att["size_bytes"] > f["max_attachment_bytes"]:
            oversize += 1
        else:
            mimes.append(att["mime"])
    accepted = len(mimes)
    if accepted == 0:
        verdict = "rejected_oversize" if oversize else "rejected_no_id"
    else:
        verdict = "accepted"
    return {
        "verdict": verdict, "accepted": accepted, "skipped_oversize": oversize,
        "skipped_no_id": no_id, "message_kind": classify_media(mimes),
        "batches": 0, "send_timeout_seconds": 30,
    }


# -- D. dedupe -------------------------------------------------------------- #
def dedupe_key(f: dict[str, Any]) -> str | None:
    if not f["key_present"] or not f["chat_ref"] or not f["timestamp_ms"]:
        return None
    return f"signal:{f['chat_ref']}:{f['timestamp_ms']}"


def reservation_outcome(f: dict[str, Any]) -> str:
    existing = f["reservation_existing"]
    if existing is None:
        return "created"
    if existing == CLOSED_FINGERPRINT:
        return "conflict"
    if existing == f["reservation_request"]:
        return "reused"
    return "conflict"


def decide_dedupe(f: dict[str, Any]) -> dict[str, Any]:
    key = dedupe_key(f)
    if f["echo_consumed"]:
        verdict = "echo_dropped"
    elif key is None:
        verdict = "no_key"
    elif key in f["seen_keys"]:
        verdict = "duplicate"
    else:
        verdict = "admitted"
    return {
        "verdict": verdict, "key": key, "reservation": reservation_outcome(f),
        "claim_released": bool(f["teardown_cancelled"] and key is not None),
    }


# -- E. reply --------------------------------------------------------------- #
def decide_reply(f: dict[str, Any]) -> dict[str, Any]:
    author_kind = identity_kind(f["quote_author"])
    has_quote = f["quote_present"] and bool(f["quote_id"])
    author_present = bool(f["quote_author"])
    own_message = bool(
        f["id_in_sent_timestamps"] or f["author_is_account"]
        or f["author_is_account_uuid"] or f["number_by_author_is_account"]
    )
    if not has_quote and not author_present:
        verdict = "none"
    elif own_message:
        verdict = "own_reply"
    else:
        verdict = "reply"
    return {
        "verdict": verdict,
        "reply_root": f"quote:{f['quote_id']}" if has_quote else None,
        "own_message": own_message,
        "author_kind": author_kind,
    }


# -- F. command ------------------------------------------------------------- #
_ATTACHMENT_REF_RE = re.compile(
    r"^(?:@(?:image|file|url):[^\n]+\n?)+", re.IGNORECASE
)


def strip_attachment_refs(text: str) -> str:
    return _ATTACHMENT_REF_RE.sub("", text.lstrip()).lstrip()


def normalize_command_args(args: str) -> str:
    return args.replace("——", "--").replace("—", "--").replace("–", "-")


def parse_command(text: str, allow_control: bool) -> tuple[str, bool] | None:
    if not allow_control:
        return None
    stripped = strip_attachment_refs(text)
    if not stripped.startswith("/"):
        return None
    parts = stripped[1:].split(maxsplit=1)
    raw_name = parts[0] if parts else ""
    name = raw_name.split("@", 1)[0].lower()
    if not name or "/" in name:
        return None
    args = parts[1] if len(parts) > 1 else ""
    normalize_command_args(args)  # mirrors the real helper; never emitted
    return name, bool(args)


def decide_command(f: dict[str, Any]) -> dict[str, Any]:
    parsed = parse_command(f["text"], f["allow_gateway_control"])
    if parsed is None:
        stripped = strip_attachment_refs(f["text"])
        invalid = f["allow_gateway_control"] and stripped.startswith("/")
        return {
            "verdict": "invalid_command" if invalid else "plain",
            "canonical": "", "args_present": False, "admin": False,
        }
    canonical, args_present = parsed
    admin_ids = coerce_allow_set(f["admin_ids"])
    admin = not f["gating_enabled"] or bool(f["sender"] and f["sender"] in admin_ids)
    user_commands = {
        entry.strip().lstrip("/").lower()
        for entry in f["user_allowed_commands"]
        if entry.strip().lstrip("/")
    }
    if "approve" in user_commands:
        user_commands.add("deny")
    allowed = canonical in ALWAYS_ALLOWED_FOR_USERS or canonical in user_commands
    verdict = "command_admin" if admin else "command_allowed" if allowed else "command_refused"
    return {
        "verdict": verdict, "canonical": canonical,
        "args_present": args_present, "admin": admin,
    }


# -- G. outbound ------------------------------------------------------------ #
def decide_outbound(f: dict[str, Any]) -> dict[str, Any]:
    def result(verdict: str, target_kind: str, chunks: int, resolution: str) -> dict[str, Any]:
        return {
            "verdict": verdict, "target_kind": target_kind,
            "chunks": chunks, "resolution": resolution,
        }

    def refused(verdict: str) -> dict[str, Any]:
        return result(verdict, "none", 1, "refused")

    if not f["profile_bound"]:
        return refused("refused_unbound_profile")
    if not f["profile_served"]:
        return refused("refused_unserved_profile")
    if not f["expected_bot"] or not f["observed_bot"] or f["expected_bot"] != f["observed_bot"]:
        return refused("refused_wrong_bot")
    if not f["credential_present"]:
        return refused("refused_no_credential")
    target = f["target_ref"].strip()
    if not target:
        return refused("refused_not_explicit")
    chunks = message_chunks(f["text_length"], f["max_message_length"])
    if target.startswith("group:"):
        group_id = target[len("group:"):].strip()
        if not group_id:
            return refused("refused_not_explicit")
        if not f["group_allowed"]:
            return refused("refused_group_not_allowed")
        return result("group_target", "group", chunks, "group_id")
    if is_e164(target):
        if f["uuid_for_number"]:
            return result("service_id_target", "recipient", chunks, "cached_service_id")
        if not f["recipient_known"]:
            return refused("refused_unknown_recipient")
        return result("recipient_target", "recipient", chunks, "direct")
    if is_service_id(target):
        return result("service_id_target", "recipient", chunks, "cached_service_id")
    return refused("refused_unknown_recipient")


# -- H. scope --------------------------------------------------------------- #
def token_lock_verdict(f: dict[str, Any]) -> str:
    requester = normalize_profile_name(f["requesting_profile"])
    holder = normalize_profile_name(f["lock_holder_profile"]) if f["lock_holder_profile"] else None
    if holder is None:
        return "lock_acquired"
    if holder == requester and (f["is_reconnect"] or f["holder_pid_alive"]):
        return "lock_acquired"
    if not f["holder_pid_alive"] or not f["holder_start_time_matches"]:
        return "stale_lock_recovered"
    return "lock_held_by_other_profile"


def decide_scope(f: dict[str, Any]) -> dict[str, Any]:
    requester = normalize_profile_name(f["requesting_profile"])
    served = [name for entry in f["served_profiles"] if (name := normalize_profile_name(entry))]
    if requester is None:
        state = "unbound"
    elif requester in served:
        state = "bound"
    else:
        state = "unserved"
    lock = token_lock_verdict(f)
    verdict = state if state in {"unbound", "unserved"} else lock
    return {"verdict": verdict, "profile_state": state, "token_lock": lock}


# --------------------------------------------------------------------------- #
# Case assembly — every case replays all eight bundles; only overrides vary.
# --------------------------------------------------------------------------- #
_DEFAULTS: dict[str, dict[str, Any]] = {
    "envelope": {
        "kind": "message", "phase": "start", "sender_present": False,
        "is_note_to_self": False, "is_sync_echo": False, "is_self_sender": False,
        "is_story": False, "ignore_stories": True, "has_data_message": False,
        "is_group": False, "group_allowed": False, "require_mention": False,
        "bot_mentioned": False, "has_content": False, "reactions_on": True,
        "reaction_sender_allowlisted": False, "authorization": None,
        "eyes_sent": False, "outcome": "success", "reaction_target_present": False,
        "typing_cooldown_active": False, "typing_failures": 0,
    },
    "authz": {
        "sender": "", "sender_present": False, "is_group": False,
        "chat_id_present": False, "group_chat_allowed": False,
        "trusted_upstream": False, "is_bot": False, "allow_bots_mode": "none",
        "platform_allow_all": False, "role_authorized": False,
        "pairing_approved": False, "dm_allowed": [], "group_allowed_users": [],
        "global_allowed": [], "own_policy_verdict": None,
        "adapter_extra_allow": [], "global_allow_all": False,
        "bot_loop_admitted": True, "bot_loop_blocked": False,
    },
    "media": {
        "direction": "inbound", "attachments": [], "has_text": True,
        "ignore_attachments": False, "sender_authorized": None,
        "max_attachment_bytes": SIGNAL_MAX_ATTACHMENT_SIZE,
        "outbound_file_present": False, "outbound_file_size": 0, "batch_count": 0,
    },
    "dedupe": {
        "chat_ref": "", "timestamp_ms": 0, "key_present": False,
        "seen_keys": [], "echo_consumed": False, "teardown_cancelled": False,
        "reservation_existing": None, "reservation_request": "",
    },
    "reply": {
        "quote_present": False, "quote_id": 0, "quote_author": "",
        "id_in_sent_timestamps": False, "author_is_account": False,
        "author_is_account_uuid": False, "number_by_author_is_account": False,
    },
    "command": {
        "text": "", "allow_gateway_control": True, "sender": "",
        "gating_enabled": False, "admin_ids": [], "user_allowed_commands": [],
    },
    "outbound": {
        "target_ref": "", "profile_bound": False, "profile_served": False,
        "expected_bot": "", "observed_bot": "", "credential_present": False,
        "group_allowed": False, "uuid_for_number": None, "recipient_known": True,
        "text_length": 0, "max_message_length": SIGNAL_MAX_MESSAGE_LENGTH,
    },
    "scope": {
        "requesting_profile": "", "served_profiles": [],
        "lock_holder_profile": None, "holder_pid_alive": False,
        "holder_start_time_matches": False, "is_reconnect": False,
    },
}

_MIRRORS = {
    "envelope": decide_envelope, "authz": decide_authz, "media": decide_media,
    "dedupe": decide_dedupe, "reply": decide_reply, "command": decide_command,
    "outbound": decide_outbound, "scope": decide_scope,
}


def _att(id_present: bool, size: int, mime: str) -> dict[str, Any]:
    return {"id_present": id_present, "size_bytes": size, "mime": mime}


def _case(name: str, **bundles: dict[str, Any]) -> dict[str, Any]:
    facts = {key: dict(_DEFAULTS[key]) | bundles.get(key, {}) for key in _DEFAULTS}
    expected = {key: _MIRRORS[key](facts[key]) for key in _DEFAULTS}
    return {"kind": "signal", "name": name, "facts": facts, "expected": expected}


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []
    msg = {"sender_present": True, "has_data_message": True, "has_content": True}

    # A. envelope routing (DM/group/story/echo/self/mention/lifecycle).
    cases.append(_case("gs_env_dm", envelope=dict(msg)))
    cases.append(_case("gs_env_group", envelope=dict(msg, is_group=True, group_allowed=True)))
    cases.append(_case("gs_env_no_sender", envelope={}))
    cases.append(_case("gs_env_story_ignored", envelope=dict(msg, is_story=True)))
    cases.append(_case("gs_env_story_kept", envelope=dict(msg, is_story=True, ignore_stories=False)))
    cases.append(_case("gs_env_sync_echo", envelope=dict(msg, is_sync_echo=True)))
    cases.append(_case("gs_env_self", envelope=dict(msg, is_self_sender=True)))
    cases.append(_case("gs_env_note_to_self", envelope=dict(msg, is_self_sender=True, is_note_to_self=True)))
    cases.append(_case("gs_env_no_data", envelope={"sender_present": True}))
    cases.append(_case("gs_env_group_closed", envelope=dict(msg, is_group=True)))
    cases.append(_case("gs_env_mention_missing", envelope=dict(msg, require_mention=True)))
    cases.append(_case("gs_env_mention_hit", envelope=dict(msg, require_mention=True, bot_mentioned=True)))
    cases.append(_case("gs_env_contentless", envelope={"sender_present": True, "has_data_message": True}))
    cases.append(_case("gs_env_typing_send", envelope={"kind": "typing"}))
    cases.append(_case("gs_env_typing_cooldown", envelope={"kind": "typing", "typing_cooldown_active": True}))
    cases.append(_case("gs_env_typing_backoff", envelope={"kind": "typing", "typing_failures": 3}))
    cases.append(_case("gs_env_reaction_eyes", envelope={
        "kind": "reaction", "phase": "start", "reaction_sender_allowlisted": True,
        "authorization": True, "reaction_target_present": True}))
    cases.append(_case("gs_env_reaction_success", envelope={
        "kind": "reaction", "phase": "complete", "reaction_sender_allowlisted": True,
        "authorization": True, "reaction_target_present": True, "eyes_sent": True}))
    cases.append(_case("gs_env_reaction_failure", envelope={
        "kind": "reaction", "phase": "complete", "reaction_sender_allowlisted": True,
        "authorization": True, "reaction_target_present": True, "eyes_sent": True,
        "outcome": "failure"}))
    cases.append(_case("gs_env_reaction_cancelled", envelope={
        "kind": "reaction", "phase": "complete", "reaction_sender_allowlisted": True,
        "authorization": True, "reaction_target_present": True, "eyes_sent": True,
        "outcome": "cancelled"}))
    cases.append(_case("gs_env_reaction_suppressed", envelope={
        "kind": "reaction", "phase": "start", "reactions_on": False,
        "reaction_sender_allowlisted": True, "reaction_target_present": True}))
    cases.append(_case("gs_env_unknown_kind", envelope={"kind": " receipts "}))

    # B. authz chain (pairing, group chat, bots, allowlists, own policy).
    cases.append(_case("gs_auth_allowlist", authz={
        "sender": "u-alice", "sender_present": True, "dm_allowed": [" u-alice "]}))
    cases.append(_case("gs_auth_wildcard", authz={
        "sender": "anyone", "sender_present": True, "global_allowed": ["*"]}))
    cases.append(_case("gs_auth_group_chat", authz={
        "is_group": True, "chat_id_present": True, "group_chat_allowed": True}))
    cases.append(_case("gs_auth_pairing", authz={
        "sender": "u-alice", "sender_present": True, "pairing_approved": True}))
    cases.append(_case("gs_auth_role", authz={
        "sender": "u-alice", "sender_present": True, "role_authorized": True}))
    cases.append(_case("gs_auth_allow_all", authz={
        "sender": "u-alice", "sender_present": True, "platform_allow_all": True}))
    cases.append(_case("gs_auth_own_true", authz={
        "sender": "u-alice", "sender_present": True, "own_policy_verdict": True}))
    cases.append(_case("gs_auth_own_false", authz={
        "sender": "u-alice", "sender_present": True, "own_policy_verdict": False,
        "global_allow_all": True}))
    cases.append(_case("gs_auth_extra", authz={
        "sender": "u-alice", "sender_present": True, "adapter_extra_allow": ["u-alice"]}))
    cases.append(_case("gs_auth_global", authz={
        "sender": "u-alice", "sender_present": True, "global_allow_all": True}))
    cases.append(_case("gs_auth_bot_allowed", authz={
        "sender": "peer-bot", "sender_present": True, "is_bot": True,
        "allow_bots_mode": "mentions"}))
    cases.append(_case("gs_auth_bot_loop", authz={
        "sender": "peer-bot", "sender_present": True, "is_bot": True,
        "pairing_approved": True, "bot_loop_blocked": True}))
    cases.append(_case("gs_auth_no_sender", authz={}))
    cases.append(_case("gs_auth_trusted", authz={"trusted_upstream": True}))

    # C. media eligibility / caps / batches.
    cases.append(_case("gs_media_photo", media={
        "attachments": [_att(True, 10, "image/png")], "sender_authorized": True}))
    cases.append(_case("gs_media_voice", media={
        "attachments": [_att(True, 10, "audio/aac")], "sender_authorized": True}))
    cases.append(_case("gs_media_video", media={
        "attachments": [_att(True, 10, "video/mp4")], "sender_authorized": True}))
    cases.append(_case("gs_media_document", media={
        "attachments": [_att(True, 10, "application/pdf")], "sender_authorized": True}))
    cases.append(_case("gs_media_prefix_priority", media={
        "attachments": [_att(True, 10, "image/png"), _att(True, 11, "audio/aac")],
        "sender_authorized": True}))
    cases.append(_case("gs_media_oversize", media={
        "attachments": [_att(True, SIGNAL_MAX_ATTACHMENT_SIZE + 1, "image/png")],
        "sender_authorized": True}))
    cases.append(_case("gs_media_no_id", media={
        "attachments": [_att(False, 10, "image/png")], "sender_authorized": True}))
    cases.append(_case("gs_media_unauthorized", media={
        "attachments": [_att(True, 10, "image/png")], "sender_authorized": False}))
    cases.append(_case("gs_media_unknown_auth", media={
        "attachments": [_att(True, 10, "image/png")], "sender_authorized": None}))
    cases.append(_case("gs_media_ignored", media={
        "attachments": [_att(True, 10, "image/png")], "ignore_attachments": True,
        "sender_authorized": True}))
    cases.append(_case("gs_media_outbound_ok", media={
        "direction": "outbound", "outbound_file_present": True,
        "outbound_file_size": 1000, "batch_count": 32}))
    cases.append(_case("gs_media_outbound_multi", media={
        "direction": "outbound", "outbound_file_present": True,
        "outbound_file_size": 1000, "batch_count": 40}))
    cases.append(_case("gs_media_outbound_missing", media={"direction": "outbound"}))
    cases.append(_case("gs_media_outbound_oversize", media={
        "direction": "outbound", "outbound_file_present": True,
        "outbound_file_size": SIGNAL_MAX_ATTACHMENT_SIZE + 1, "batch_count": 1}))
    cases.append(_case("gs_media_outbound_empty", media={
        "direction": "outbound", "outbound_file_present": True, "batch_count": 0}))

    # D. dedupe / idempotency.
    cases.append(_case("gs_ded_admitted", dedupe={"chat_ref": "ref-1", "timestamp_ms": 1234, "key_present": True}))
    cases.append(_case("gs_ded_duplicate", dedupe={
        "chat_ref": "ref-1", "timestamp_ms": 1234, "key_present": True,
        "seen_keys": ["signal:ref-1:1234"]}))
    cases.append(_case("gs_ded_echo", dedupe={
        "chat_ref": "ref-1", "timestamp_ms": 1234, "key_present": True,
        "echo_consumed": True}))
    cases.append(_case("gs_ded_no_key", dedupe={"timestamp_ms": 1234, "key_present": True}))
    cases.append(_case("gs_ded_res_created", dedupe={"reservation_request": "fp1"}))
    cases.append(_case("gs_ded_res_reused", dedupe={
        "reservation_request": "fp1", "reservation_existing": "fp1"}))
    cases.append(_case("gs_ded_res_closed", dedupe={
        "reservation_request": "fp1", "reservation_existing": "closed"}))
    cases.append(_case("gs_ded_res_conflict", dedupe={
        "reservation_request": "fp1", "reservation_existing": "fp2"}))
    cases.append(_case("gs_ded_refund", dedupe={
        "chat_ref": "ref-1", "timestamp_ms": 1234, "key_present": True,
        "teardown_cancelled": True}))

    # E. reply root / quote identity.
    cases.append(_case("gs_reply_none", reply={}))
    cases.append(_case("gs_reply_quote", reply={
        "quote_present": True, "quote_id": 42, "quote_author": "u-bob"}))
    cases.append(_case("gs_reply_own_id", reply={
        "quote_present": True, "quote_id": 42, "id_in_sent_timestamps": True}))
    cases.append(_case("gs_reply_own_author", reply={
        "quote_present": True, "quote_id": 42, "quote_author": "+12025550123",
        "author_is_account": True}))
    cases.append(_case("gs_reply_own_uuid", reply={
        "quote_present": True, "quote_id": 42, "quote_author": "u:abc",
        "author_is_account_uuid": True}))
    cases.append(_case("gs_reply_number_map", reply={
        "quote_present": True, "quote_id": 42, "quote_author": "+12025550123",
        "number_by_author_is_account": True}))
    cases.append(_case("gs_reply_author_only", reply={
        "quote_author": "u-bob", "id_in_sent_timestamps": True}))

    # F. command parsing + group admins.
    cases.append(_case("gs_cmd_plain", command={"text": "hello there"}))
    cases.append(_case("gs_cmd_admin", command={
        "text": "/stop now", "sender": "u-alice", "gating_enabled": True,
        "admin_ids": ["u-alice"]}))
    cases.append(_case("gs_cmd_user_allowed", command={
        "text": "/status", "sender": "u-bob", "gating_enabled": True,
        "admin_ids": ["u-alice"], "user_allowed_commands": ["status"]}))
    cases.append(_case("gs_cmd_refused", command={
        "text": "/model", "sender": "u-bob", "gating_enabled": True,
        "admin_ids": ["u-alice"]}))
    cases.append(_case("gs_cmd_floor", command={
        "text": "/help", "sender": "u-bob", "gating_enabled": True,
        "admin_ids": ["u-alice"]}))
    cases.append(_case("gs_cmd_deny_via_approve", command={
        "text": "/deny", "sender": "u-bob", "gating_enabled": True,
        "admin_ids": ["u-alice"], "user_allowed_commands": ["/approve"]}))
    cases.append(_case("gs_cmd_bot_suffix", command={
        "text": "/new@mybot now", "sender": "u-alice", "gating_enabled": True,
        "admin_ids": ["u-alice"]}))
    cases.append(_case("gs_cmd_path_rejected", command={"text": "/tmp/file"}))
    cases.append(_case("gs_cmd_attachment_ref", command={"text": "@image:/tmp/pic.png\n/stop"}))
    cases.append(_case("gs_cmd_control_off", command={
        "text": "/stop", "allow_gateway_control": False}))
    cases.append(_case("gs_cmd_empty_name", command={"text": "/"}))

    # G. outbound target resolution and fail-closed refusals.
    live = {"profile_bound": True, "profile_served": True,
            "expected_bot": "bot-a", "observed_bot": "bot-a",
            "credential_present": True}
    cases.append(_case("gs_out_dm", outbound=dict(live, target_ref="+12025550123")))
    cases.append(_case("gs_out_uuid_upgrade", outbound=dict(
        live, target_ref="+12025550123", uuid_for_number="u:abc")))
    cases.append(_case("gs_out_service_id", outbound=dict(live, target_ref="u:abc")))
    cases.append(_case("gs_out_group", outbound=dict(
        live, target_ref="group:g1", group_allowed=True)))
    cases.append(_case("gs_out_empty_group", outbound=dict(
        live, target_ref="group:", group_allowed=True)))
    cases.append(_case("gs_out_unknown_recipient", outbound=dict(
        live, target_ref="+12025550123", recipient_known=False)))
    cases.append(_case("gs_out_junk_recipient", outbound=dict(live, target_ref="not-an-id")))
    cases.append(_case("gs_out_unbound", outbound={"target_ref": "+12025550123"}))
    cases.append(_case("gs_out_unserved", outbound=dict(live, target_ref="+12025550123", profile_served=False)))
    cases.append(_case("gs_out_wrong_bot", outbound=dict(
        live, target_ref="+12025550123", observed_bot="bot-b")))
    cases.append(_case("gs_out_no_credential", outbound=dict(
        live, target_ref="+12025550123", credential_present=False)))
    cases.append(_case("gs_out_group_closed", outbound=dict(live, target_ref="group:g1")))
    cases.append(_case("gs_out_chunked", outbound=dict(
        live, target_ref="+12025550123", text_length=9000)))

    # H. profile scope + scoped phone lock.
    cases.append(_case("gs_scope_acquired", scope={
        "requesting_profile": "default", "served_profiles": ["default"]}))
    cases.append(_case("gs_scope_unbound", scope={"lock_holder_profile": "default"}))
    cases.append(_case("gs_scope_unserved", scope={
        "requesting_profile": "alice", "served_profiles": ["default"]}))
    cases.append(_case("gs_scope_held", scope={
        "requesting_profile": "alice", "served_profiles": ["default", "alice"],
        "lock_holder_profile": "default", "holder_pid_alive": True,
        "holder_start_time_matches": True}))
    cases.append(_case("gs_scope_stale", scope={
        "requesting_profile": "alice", "served_profiles": ["default", "alice"],
        "lock_holder_profile": "default", "holder_pid_alive": False,
        "holder_start_time_matches": True}))
    cases.append(_case("gs_scope_reconnect", scope={
        "requesting_profile": "default", "served_profiles": ["default"],
        "lock_holder_profile": "default", "holder_pid_alive": True,
        "holder_start_time_matches": True, "is_reconnect": True}))
    cases.append(_case("gs_scope_case", scope={
        "requesting_profile": "  DEFAULT ", "served_profiles": ["default"]}))

    return cases


def main() -> None:
    assert_source_pins()
    cases = build_cases()
    assert len(cases) > 60, len(cases)
    assert len({case["name"] for case in cases}) == len(cases), "duplicate case names"
    assert all(case["kind"] == "signal" for case in cases)
    assert all(set(case["expected"]) == set(_DEFAULTS) for case in cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
