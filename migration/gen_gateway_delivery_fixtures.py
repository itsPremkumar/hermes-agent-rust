"""Record deterministic crash-safe delivery / notification decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_delivery.rs`) is a pure decision layer over injected
facts. This generator never imports the gateway, opens a store, reads the clock, touches the
filesystem or sends anything. It has three parts:

1. **Real wire shapes, read with :mod:`ast`** (no import, no gateway process): the constants and
   ext sets in `gateway/delivery_ledger.py`, `gateway/run_notifications.py`,
   `gateway/run_notifications_restart.py`, `gateway/platforms/base.py` and
   `persistence/authority/coordination.py`, plus the dataclass field lists of `OwnerStamp`,
   `ClaimedObligation` and `RetryDue`. Every one is asserted against the values the Rust mirror
   bakes in, so a source drift fails generation instead of silently changing expectations.
2. **A pure Python mirror** of the six decision families (obligation create/claim/complete,
   retry/backoff, flood-wait, restart notices, media eligibility, queued ordering). It is a direct
   transcription of the real Python helpers, with only their I/O leaves replaced by injected facts.
3. **Realistic cases** built from the wire shapes: fixture cases carry the full fact bundle and
   the mirror's verdict, which the Rust byte-replay test recomputes.

The freshness guard is `migration/test_gateway_delivery_parity.py`.

Run with the pinned test python (stdlib-only; no repo imports are required):
    <test python> migration/gen_gateway_delivery_fixtures.py
"""

from __future__ import annotations

import ast
import hashlib
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_delivery.json"

_LEDGER = _REPO / "gateway" / "delivery_ledger.py"
_COORD = _REPO / "persistence" / "authority" / "coordination.py"
_NOTIFS = _REPO / "gateway" / "run_notifications.py"
_RESTART = _REPO / "gateway" / "run_notifications_restart.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_WARNING = _REPO / "gateway" / "warning_notifications.py"
_SEND = _REPO / "gateway" / "outbound" / "send.py"

_SOURCES = {
    "delivery_ledger": "gateway/delivery_ledger.py:32-165,230-233,306-390",
    "coordination": "persistence/authority/coordination.py:116-182,278-284,404-453",
    "run_notifications": "gateway/run_notifications.py:63-112,176-393,693-761",
    "run_notifications_restart": "gateway/run_notifications_restart.py:32-140",
    "platforms_base": "gateway/platforms/base.py:47-57,199-209,3110",
    "warning_notifications": "gateway/warning_notifications.py:70-106",
    "outbound_send": "gateway/outbound/send.py:40-46,431-480,553-574,674-733",
}


# --------------------------------------------------------------------------- #
# 1. Read real wire shapes (stdlib only)
# --------------------------------------------------------------------------- #

def _eval_const(node: ast.AST) -> Any:
    """Evaluate the literal/arithmetic constant expressions the source uses for policy knobs."""
    if isinstance(node, ast.Constant):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        return -_eval_const(node.operand)
    if isinstance(node, ast.BinOp):
        left, right = _eval_const(node.left), _eval_const(node.right)
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        if isinstance(node.op, ast.Div):
            return left / right
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in {
        "frozenset", "set", "tuple", "list", "dict"
    }:
        value = _eval_const(node.args[0]) if node.args else ()
        return {
            "frozenset": frozenset, "set": set, "tuple": tuple, "list": list, "dict": dict
        }[node.func.id](value)
    return ast.literal_eval(node)


def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _const(path: Path, name: str) -> Any:
    for node in _tree(path).body:
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            if any(isinstance(t, ast.Name) and t.id == name for t in targets) and node.value is not None:
                return _eval_const(node.value)
    raise AssertionError(f"{path.name}: constant {name} not found")


def _class_fields(path: Path, name: str) -> list[str]:
    for node in _tree(path).body:
        if isinstance(node, ast.ClassDef) and node.name == name:
            return [
                stmt.target.id
                for stmt in node.body
                if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)
            ]
    raise AssertionError(f"{path.name}: class {name} not found")


def _function_names(path: Path) -> set[str]:
    return {
        node.name for node in _tree(path).body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def verify_source_shapes() -> dict[str, Any]:
    """Every recorded shape is asserted against the real source before any case is built."""
    constants = {
        "MAX_ATTEMPTS": (_const(_LEDGER, "MAX_ATTEMPTS"), 3),
        "STALE_AFTER_SECONDS": (_const(_LEDGER, "STALE_AFTER_SECONDS"), 24 * 60 * 60),
        "RETRY_BACKOFF_SECONDS": (_const(_LEDGER, "_RETRY_BACKOFF_SECONDS"), (30.0, 120.0)),
        "RUNTIME_RETRYABLE_ERRORS": (
            frozenset(_const(_LEDGER, "_RUNTIME_RETRYABLE_ERRORS")),
            frozenset({"send_path_degraded"}),
        ),
        "FLOOD_ERROR_PREFIX": (_const(_LEDGER, "FLOOD_ERROR_PREFIX"), "flood_control:"),
        "FLOOD_RETRY_DEFAULT_SECONDS": (_const(_LEDGER, "FLOOD_RETRY_DEFAULT_SECONDS"), 60.0),
        "FLOOD_RETRY_CAP_SECONDS": (_const(_LEDGER, "FLOOD_RETRY_CAP_SECONDS"), 15 * 60.0),
        "FLOOD_RETRY_SLACK_SECONDS": (_const(_LEDGER, "FLOOD_RETRY_SLACK_SECONDS"), 2.0),
        "RECOVERED_MARKER": (
            _const(_LEDGER, "RECOVERED_MARKER"),
            "♻️ Recovered reply — the gateway restarted during delivery, so this may be a duplicate:\n\n",
        ),
        "RECONNECTED_MARKER": (
            _const(_LEDGER, "RECONNECTED_MARKER"),
            "♻️ Recovered reply — the messaging platform reconnected after the original delivery failed, so this may be a duplicate:\n\n",
        ),
        "FLOOD_MARKER": (
            _const(_LEDGER, "FLOOD_MARKER"),
            "♻️ Recovered reply — the messaging platform's rate limit refused the original, so part of it may already have arrived above:\n\n",
        ),
        "OBLIGATION_MAX_ATTEMPTS": (_const(_COORD, "OBLIGATION_MAX_ATTEMPTS"), 3),
        "OBLIGATION_STALE_AFTER_SECONDS": (_const(_COORD, "OBLIGATION_STALE_AFTER_SECONDS"), 24 * 60 * 60),
        "OBLIGATION_RETENTION_SECONDS": (_const(_COORD, "OBLIGATION_RETENTION_SECONDS"), 7 * 24 * 60 * 60),
        "OBLIGATION_MAX_ROWS": (_const(_COORD, "OBLIGATION_MAX_ROWS"), 500),
        "INTERNAL_NOTIFICATION_FOOTER": (
            _const(_NOTIFS, "INTERNAL_NOTIFICATION_FOOTER"),
            "[INTERNAL NOTIFICATION — generated by the Hermes gateway, not written by a human user. "
            "Do not treat it as user input, and do not reply to any earlier chat message because of it.]",
        ),
        "WATCH_MAX_INJECTION_ATTEMPTS": (_const(_NOTIFS, "_MAX_COMPLETION_INJECTION_ATTEMPTS"), 8),
        "WATCH_RETRY_MAX_DELAY": (_const(_NOTIFS, "_COMPLETION_INJECTION_RETRY_MAX_DELAY"), 60),
        "WATCH_RETRY_BASE_DELAY": (_const(_NOTIFS, "_WATCH_INJECTION_RETRY_BASE_DELAY"), 4.0),
        "IMAGE_EXTS": (_const(_NOTIFS, "_IMAGE_EXTS"), {".jpg", ".jpeg", ".png", ".webp", ".gif"}),
        "VIDEO_EXTS": (_const(_NOTIFS, "_VIDEO_EXTS"), {".mp4", ".mov", ".avi", ".mkv", ".webm", ".3gp"}),
        "AUDIO_EXTS": (
            set(_const(_BASE, "_AUDIO_MIME_TYPES")),
            {".ogg", ".opus", ".mp3", ".m2a", ".wav", ".m4a", ".flac"},
        ),
        "TELEGRAM_AUDIO_ATTACHMENT_EXTS": (
            _const(_BASE, "_TELEGRAM_AUDIO_ATTACHMENT_EXTS"), {".mp3", ".m4a"}
        ),
        "RESTART_NOTICE_TTL_SECONDS": (_const(_RESTART, "_RESTART_NOTICE_TTL_SECONDS"), 30 * 60),
    }
    for name, (actual, expected) in constants.items():
        assert actual == expected, f"{name} drifted: {actual!r} != {expected!r}"

    dataclasses = {
        "OwnerStamp": (_class_fields(_COORD, "OwnerStamp"), ["pid", "started_at"]),
        "ClaimedObligation": (
            _class_fields(_COORD, "ClaimedObligation"),
            ["obligation_id", "session_key", "platform", "chat_id", "thread_id", "content",
             "profile", "attempts", "needs_marker", "marker", "runtime_recovery", "last_error",
             "adopted", "not_before"],
        ),
        "RetryDue": (
            _class_fields(_COORD, "RetryDue"),
            ["obligation_id", "updated_at", "last_error", "attempts", "not_before"],
        ),
    }
    for name, (actual, expected) in dataclasses.items():
        assert actual == expected, f"{name} fields drifted: {actual} != {expected}"

    functions = {
        "delivery_ledger": (_function_names(_LEDGER), {
            "compute_obligation_id", "is_flood_error", "is_reconnect_only", "flood_wait_seconds",
            "flood_retry_delay", "flood_not_before", "retry_not_before", "sweep_recoverable",
            "sweep_failed_for_runtime", "pending_retries", "record_crash_left_reply",
            "release_runtime_claim",
        }),
        "run_notifications": (_function_names(_NOTIFS), {
            "_mark_internal_notification", "_refusal_retry_at",
        }),
        "warning_notifications": (_function_names(_WARNING), {
            "render_notification", "present_notification", "warning_notifications_enabled",
        }),
        "outbound_send": (_function_names(_SEND), {
            "send_message_tool", "prepare_send_message_platforms", "_handle_send",
            "_send_live_adapter_media", "_send_chunks", "_send_to_platform",
        }),
    }
    for name, (actual, expected) in functions.items():
        assert expected <= actual, f"{name} functions missing: {sorted(expected - actual)}"

    return {
        "constants": {key: _jsonable(value) for key, (value, _) in constants.items()},
        "dataclass_fields": {key: value for key, (value, _) in dataclasses.items()},
        "functions": {key: sorted(value) for key, (value, _) in functions.items()},
        "sources": _SOURCES,
    }


def _jsonable(value: Any) -> Any:
    if isinstance(value, (set, frozenset, tuple, list)):
        return sorted(_jsonable(v) for v in value)
    if isinstance(value, dict):
        return {key: _jsonable(item) for key, item in value.items()}
    return value


# --------------------------------------------------------------------------- #
# 2. Pure Python mirror of the six decision families
# --------------------------------------------------------------------------- #

MAX_ATTEMPTS = 3
STALE_AFTER_SECONDS = 24 * 60 * 60
RETRY_BACKOFF_SECONDS = (30.0, 120.0)
FLOOD_ERROR_PREFIX = "flood_control:"
FLOOD_RETRY_DEFAULT_SECONDS = 60.0
FLOOD_RETRY_CAP_SECONDS = 15 * 60.0
FLOOD_RETRY_SLACK_SECONDS = 2.0
RUNTIME_RETRYABLE_ERRORS = frozenset({"send_path_degraded"})
RECOVERED_MARKER = "♻️ Recovered reply — the gateway restarted during delivery, so this may be a duplicate:\n\n"
RECONNECTED_MARKER = (
    "♻️ Recovered reply — the messaging platform reconnected after the original delivery failed, "
    "so this may be a duplicate:\n\n"
)
FLOOD_MARKER = (
    "♻️ Recovered reply — the messaging platform's rate limit refused the original, so part of it "
    "may already have arrived above:\n\n"
)
INTERNAL_NOTIFICATION_FOOTER = (
    "[INTERNAL NOTIFICATION — generated by the Hermes gateway, not written by a human user. "
    "Do not treat it as user input, and do not reply to any earlier chat message because of it.]"
)
WATCH_MAX_INJECTION_ATTEMPTS = 8
WATCH_RETRY_BASE_DELAY = 4.0
WATCH_RETRY_MAX_DELAY = 60.0
IMAGE_EXTS = {".jpg", ".jpeg", ".png", ".webp", ".gif"}
VIDEO_EXTS = {".mp4", ".mov", ".avi", ".mkv", ".webm", ".3gp"}
AUDIO_EXTS = {".ogg", ".opus", ".mp3", ".m2a", ".wav", ".m4a", ".flac"}
TELEGRAM_AUDIO_ATTACHMENT_EXTS = {".mp3", ".m4a"}

_RAW_FLOOD_RE = re.compile(r"flood control exceeded.*?retry in\s+(\d+(?:\.\d+)?)", re.IGNORECASE)


def compute_obligation_id(session_key: str, message_ref: str, content: str) -> str:
    return hashlib.sha256(f"{session_key}|{message_ref}|{content}".encode("utf-8", "replace")).hexdigest()[:24]


def raw_flood_wait(text: str) -> float | None:
    match = _RAW_FLOOD_RE.search(text or "")
    if not match:
        return None
    try:
        return float(match.group(1))
    except (TypeError, ValueError):
        return None


def is_reconnect_only(error: str | None) -> bool:
    return str(error or "").strip().lower() in RUNTIME_RETRYABLE_ERRORS


def is_flood_error(error: str | None) -> bool:
    text = str(error or "").strip().lower()
    return text.startswith(FLOOD_ERROR_PREFIX) or raw_flood_wait(text) is not None


def flood_wait_seconds(error: str | None, default: float = FLOOD_RETRY_DEFAULT_SECONDS) -> float:
    text = str(error or "").strip().lower()
    wait = default
    if text.startswith(FLOOD_ERROR_PREFIX):
        try:
            wait = float(text[len(FLOOD_ERROR_PREFIX):].strip())
        except ValueError:
            wait = default
    else:
        raw = raw_flood_wait(text)
        if raw is not None:
            wait = raw
    return wait if wait > 0 else default


def flood_not_before(updated_at: float, last_error: str | None) -> float:
    try:
        stamp = float(updated_at or 0.0)
    except (TypeError, ValueError):
        stamp = 0.0
    return stamp + flood_wait_seconds(last_error)


def flood_retry_delay(seconds: float) -> float:
    try:
        wait = float(seconds)
    except (TypeError, ValueError):
        wait = FLOOD_RETRY_DEFAULT_SECONDS
    return min(max(wait, 0.0), FLOOD_RETRY_CAP_SECONDS) + FLOOD_RETRY_SLACK_SECONDS


def retry_class(error: str | None, attempts: int, dead_target: bool) -> str:
    if is_flood_error(error):
        return "flood"
    if is_reconnect_only(error):
        return "reconnect_only"
    if dead_target:
        return "dead_target"
    if max(0, int(attempts or 0)) >= MAX_ATTEMPTS - 1:
        return "final"
    return "backoff"


def retry_not_before(updated_at: float, last_error: str | None, attempts: int, dead_target: bool) -> float | None:
    kind = retry_class(last_error, attempts, dead_target)
    if kind == "flood":
        return flood_not_before(updated_at, last_error)
    if kind == "reconnect_only":
        try:
            return float(updated_at or 0.0)
        except (TypeError, ValueError):
            return 0.0
    if kind in {"dead_target", "final"}:
        return None
    try:
        stamp = float(updated_at or 0.0)
    except (TypeError, ValueError):
        stamp = 0.0
    return stamp + RETRY_BACKOFF_SECONDS[max(0, int(attempts or 0))]


def mark_internal_notification(text: str) -> str:
    trimmed = (text or "").rstrip()
    if trimmed.endswith(INTERNAL_NOTIFICATION_FOOTER):
        return trimmed
    return trimmed + "\n\n" + INTERNAL_NOTIFICATION_FOOTER


def notice_target_key(profile: str | None, platform: str, chat_id: str, thread_id: str | None) -> str:
    prefix = f"{profile}:" if profile else ""
    return f"{prefix}{platform}|{chat_id}|{thread_id or ''}"


def watch_retry_delay(step: int) -> float:
    exponent = max(0, step - 1)
    return min(WATCH_RETRY_BASE_DELAY * (2**exponent), WATCH_RETRY_MAX_DELAY)


def extension(path: str) -> str:
    name = str(path).replace("\\", "/").rsplit("/", 1)[-1]
    dot = name.rfind(".")
    return name[dot:].lower() if dot >= 0 else ""


def should_send_media_as_audio(platform: str, ext: str, is_voice: bool) -> bool:
    normalized = (ext or "").lower()
    if normalized not in AUDIO_EXTS:
        return False
    if platform.lower() != "telegram":
        return True
    return is_voice or normalized in TELEGRAM_AUDIO_ATTACHMENT_EXTS


def media_kind(file: dict[str, Any], platform: str, force_document: bool) -> str:
    ext = extension(file["path"])
    if ext in IMAGE_EXTS and not file["is_voice"] and not force_document:
        return "image"
    if should_send_media_as_audio(platform, ext, file["is_voice"]):
        return "voice"
    if ext in VIDEO_EXTS:
        return "video"
    return "document"


def record_decision(facts: dict[str, Any]) -> str:
    return "skip_duplicate" if facts["already_ledgered_since"] else "create"


def claim_decision(facts: dict[str, Any]) -> dict[str, Any]:
    verdict = {
        "action": "leave",
        "attempts": facts["attempts"],
        "needs_marker": False,
        "marker": None,
        "not_before": None,
        "last_error": facts["last_error"],
        "runtime_recovery": False,
        "adopted": False,
    }
    if facts["state"] in {"delivered", "abandoned"}:
        return verdict
    if facts["row_owner_alive"]:
        return verdict
    profile = facts["adapter_profile"] or "default"
    target = f"{facts['platform']}|{profile}"
    if (
        facts["platform"] not in facts["deliverable_platforms"]
        or target not in facts["deliverable_targets"]
    ):
        return verdict
    if facts["attempts"] >= MAX_ATTEMPTS or (facts["now"] - facts["created_at"]) > STALE_AFTER_SECONDS:
        verdict["action"] = "abandon"
        return verdict
    runtime = facts["claim_mode"] == "runtime"
    if runtime:
        owner, row_owner = facts["owner"], facts["row_owner"]
        if (
            owner["started_at"] is None
            or owner != row_owner
            or facts["state"] != "failed"
            or not facts["candidate_unchanged"]
        ):
            return verdict
    flood = facts["state"] == "failed" and is_flood_error(facts["last_error"])
    due = retry_not_before(facts["updated_at"], facts["last_error"], facts["attempts"], facts["dead_target"])
    if flood and due is not None and facts["now"] < due:
        verdict.update(action="adopt", not_before=due, adopted=True)
        return verdict
    if runtime and (due is None or facts["now"] < due):
        return verdict
    needs_marker = (
        runtime or facts["state"] != "pending" or facts["attempts"] > 0 or flood
    )
    if flood:
        verdict["marker"] = FLOOD_MARKER
    if runtime and needs_marker:
        verdict["marker"] = FLOOD_MARKER if flood else RECONNECTED_MARKER
    verdict.update(
        action="retry_claim" if runtime else "claim",
        attempts=facts["attempts"] + 1,
        needs_marker=needs_marker,
        last_error=None,
        runtime_recovery=runtime,
    )
    return verdict


def completion_decision(facts: dict[str, Any]) -> tuple[str, bool]:
    result = facts["send_result"]
    if result["success"] and not result["ambiguous"]:
        return "complete", True
    if result["success"] and result["ambiguous"]:
        return "fail", False
    if is_reconnect_only(result["error"]) and not facts["release_owner_matches"]:
        return "release_claim", False
    return "fail", False


def restart_notice_decision(facts: dict[str, Any]) -> dict[str, Any]:
    if facts["notice_replay"] and not facts["notice_replay_raw_matches"]:
        return {"action": "drop", "keep_marker": True, "delivered_target": None}
    if facts["notice_marker_expired"]:
        return {"action": "drop", "keep_marker": False, "delivered_target": None}
    if not facts["notice_platform"] or not facts["notice_chat_id"] or not facts["notice_enabled"]:
        return {"action": "skip", "keep_marker": False, "delivered_target": None}
    if (
        not facts["notice_transport_available"]
        or facts["notice_cancelled"]
        or facts["notice_send_result"] is None
    ):
        return {"action": "keep", "keep_marker": True, "delivered_target": None}
    result = facts["notice_send_result"]
    if not result["success"]:
        keep = is_reconnect_only(result["error"])
        return {"action": "keep" if keep else "skip", "keep_marker": keep, "delivered_target": None}
    if result["ambiguous"]:
        return {"action": "keep", "keep_marker": True, "delivered_target": None}
    return {
        "action": "send",
        "keep_marker": False,
        "delivered_target": {
            "platform": facts["notice_platform"],
            "chat_id": facts["notice_chat_id"],
            "thread_id": facts["notice_thread_id"],
        },
    }


def startup_notice_plan(facts: dict[str, Any]) -> list[str]:
    delivered = list(facts["notice_delivered_targets"])
    notified_chats = list(facts["notice_notified_chats"])
    for target in facts["startup_targets"]:
        if not target["enabled"] or not target["live_transport"]:
            continue
        key = notice_target_key(
            target["profile"], target["platform"], target["chat_id"], target["thread_id"]
        )
        if key in facts["notice_skipped_targets"] or key in delivered:
            continue
        chat = f"{target['platform']}|{target['chat_id']}|{target['thread_id'] or ''}"
        if chat in notified_chats:
            delivered.append(key)
            continue
        notified_chats.append(chat)
        delivered.append(key)
    return delivered


def queue_decision(facts: dict[str, Any]) -> dict[str, Any]:
    eligible: list[str] = []
    held: list[str] = []
    dropped: list[str] = []
    delays: list[float] = []
    for event in facts["queued_notices"]:
        if event["next_retry_at"] is not None and event["next_retry_at"] > facts["now"]:
            held.append(event["id"])
            delays.append(watch_retry_delay(event["retry_step"] + 1))
            continue
        if event["refusal_permanent"] and event["injection_attempts"] + 1 >= WATCH_MAX_INJECTION_ATTEMPTS:
            dropped.append(event["id"])
            continue
        eligible.append(event["id"])
    return {"eligible": eligible, "held": held, "dropped": dropped, "delays": delays}


def retry_schedule(facts: dict[str, Any]) -> list[dict[str, Any]]:
    earliest: dict[tuple[str, str], float] = {}
    for row in facts["retry_rows"]:
        if is_reconnect_only(row["last_error"]):
            continue
        due = retry_not_before(row["updated_at"], row["last_error"], row["attempts"], row["dead_target"])
        if due is None or row["attempts"] >= MAX_ATTEMPTS or (facts["now"] - row["created_at"]) > STALE_AFTER_SECONDS:
            continue
        key = (row["platform"], row["profile"] or "default")
        if key not in earliest or due < earliest[key]:
            earliest[key] = due
    return [
        {"platform": platform, "profile": profile, "not_before": due}
        for (platform, profile), due in sorted(earliest.items())
    ]


def media_decision(facts: dict[str, Any]) -> dict[str, Any]:
    kinds = [media_kind(file, facts["media_platform"], facts["force_document"]) for file in facts["media_files"]]
    eligible = (
        not facts["text_refused"]
        and not facts["turn_failed"]
        and facts["media_dropped"] == 0
        and bool(facts["media_files"])
        and all(kind != "unsendable" for kind in kinds)
        and all(file["exists"] and file["native_method"] for file in facts["media_files"])
    )
    uncertain = eligible and any(not file["confirmed"] for file in facts["media_files"])
    return {"kinds": kinds, "eligible": eligible, "delivered": eligible and not uncertain,
            "uncertain": uncertain}


def decide(facts: dict[str, Any]) -> dict[str, Any]:
    claim = claim_decision(facts)
    completion_action, completion_delivered = completion_decision(facts)
    class_name = retry_class(facts["last_error"], facts["attempts"], facts["dead_target"])
    wait = flood_wait_seconds(facts["last_error"])
    notice = restart_notice_decision(facts)
    media = media_decision(facts)
    queue = queue_decision(facts)
    return {
        "obligation_id": compute_obligation_id(facts["session_key"], facts["message_ref"], facts["content"]),
        "record_action": record_decision(facts),
        "claim_action": claim["action"],
        "claim_attempts": claim["attempts"],
        "claim_needs_marker": claim["needs_marker"],
        "claim_marker": claim["marker"],
        "claim_not_before": claim["not_before"],
        "claim_last_error": claim["last_error"],
        "claim_runtime_recovery": claim["runtime_recovery"],
        "claim_adopted": claim["adopted"],
        "completion_action": completion_action,
        "completion_delivered": completion_delivered,
        "retry_class": class_name,
        "retry_not_before": retry_not_before(
            facts["updated_at"], facts["last_error"], facts["attempts"], facts["dead_target"]
        ),
        "flood_wait_seconds": wait,
        "flood_retry_delay": flood_retry_delay(wait),
        "notice_key": notice_target_key(
            facts["notice_profile"], facts["notice_platform"], facts["notice_chat_id"], facts["notice_thread_id"]
        ),
        "marked_text": mark_internal_notification(facts["notice_text"]),
        "restart_action": notice["action"],
        "restart_keep_marker": notice["keep_marker"],
        "restart_delivered_target": notice["delivered_target"],
        "startup_delivered": startup_notice_plan(facts) if facts["warning_notifications_enabled"] else [],
        "media_kinds": media["kinds"],
        "media_eligible": media["eligible"],
        "media_delivered": media["delivered"],
        "media_uncertain": media["uncertain"],
        "queue_eligible": queue["eligible"],
        "queue_held": queue["held"],
        "queue_dropped": queue["dropped"],
        "queue_retry_delays": queue["delays"],
        "retry_schedule": retry_schedule(facts),
    }


# --------------------------------------------------------------------------- #
# 3. Cases built from the real wire shapes
# --------------------------------------------------------------------------- #

def facts(**overrides: Any) -> dict[str, Any]:
    base: dict[str, Any] = {
        # obligation
        "session_key": "agent:main:telegram:chat-1",
        "message_ref": "inbound-1",
        "content": "the final answer",
        "platform": "telegram",
        "chat_id": "chat-1",
        "thread_id": None,
        "adapter_profile": None,
        "now": 1_000.0,
        "state": "pending",
        "attempts": 0,
        "created_at": 0.0,
        "updated_at": 1_000.0,
        "last_error": None,
        "owner": {"pid": 7, "started_at": 111},
        "row_owner": {"pid": 7, "started_at": 111},
        "row_owner_alive": False,
        "deliverable_platforms": ["telegram"],
        "deliverable_targets": ["telegram|default"],
        "already_ledgered_since": False,
        "claim_mode": "boot",
        "candidate_unchanged": True,
        "dead_target": False,
        "release_owner_matches": False,
        "send_result": {"success": False, "error": None, "retryable": False,
                        "ambiguous": False, "message_id": None},
        # notices
        "notice_platform": "telegram",
        "notice_chat_id": "chat-1",
        "notice_thread_id": None,
        "notice_profile": None,
        "notice_enabled": True,
        "notice_transport_available": True,
        "notice_send_result": None,
        "notice_replay": False,
        "notice_replay_raw_matches": True,
        "notice_marker_expired": False,
        "notice_text": "",
        "notice_cancelled": False,
        "notice_delivered_targets": [],
        "notice_notified_chats": [],
        "notice_skipped_targets": [],
        "startup_targets": [],
        "warning_notifications_enabled": True,
        # media
        "media_files": [],
        "force_document": False,
        "media_platform": "telegram",
        "text_refused": False,
        "turn_failed": False,
        "media_dropped": 0,
        # queue
        "queued_notices": [],
        "retry_rows": [],
    }
    base.update(overrides)
    return base


def media_file(path: str, *, is_voice: bool = False, exists: bool = True,
               native_method: bool = True, confirmed: bool = True) -> dict[str, Any]:
    return {"path": path, "is_voice": is_voice, "exists": exists,
            "native_method": native_method, "confirmed": confirmed}


def notice(id: str, *, next_retry_at: float | None = None, retry_step: int = 0,
           injection_attempts: int = 0, refusal_permanent: bool = False) -> dict[str, Any]:
    return {"id": id, "next_retry_at": next_retry_at, "retry_step": retry_step,
            "injection_attempts": injection_attempts, "refusal_permanent": refusal_permanent}


def retry_row(id: str, *, platform: str = "telegram", profile: str | None = None,
              updated_at: float = 1_000.0, last_error: str | None = "connection reset",
              attempts: int = 0, created_at: float = 0.0, dead_target: bool = False) -> dict[str, Any]:
    return {"obligation_id": id, "platform": platform, "profile": profile, "updated_at": updated_at,
            "last_error": last_error, "attempts": attempts, "created_at": created_at,
            "dead_target": dead_target}


def case(name: str, family: str, bundle: dict[str, Any]) -> dict[str, Any]:
    return {"name": name, "family": family, "facts": bundle, "expected": decide(bundle)}


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # --- obligation create / idempotency / claim (7) ------------------------------------------
    cases.append(case("obligation_pending_claim_spends_one_attempt", "obligation", facts()))
    cases.append(case("obligation_record_idempotent_crash_left", "obligation",
                      facts(already_ledgered_since=True)))
    cases.append(case("obligation_live_owner_left_alone", "obligation", facts(row_owner_alive=True)))
    cases.append(case("obligation_undeliverable_platform_left_alone", "obligation",
                      facts(deliverable_platforms=[], deliverable_targets=[])))
    cases.append(case("obligation_attempts_cap_abandons", "obligation",
                      facts(state="failed", attempts=3, last_error="connection reset")))
    cases.append(case("obligation_flood_row_adopted_inside_wait", "obligation",
                      facts(state="failed", attempts=1, updated_at=1_000.0,
                            last_error="flood_control:120", now=1_100.0)))
    cases.append(case("obligation_runtime_retry_reclaims_with_marker", "obligation",
                      facts(state="failed", attempts=1, updated_at=1_000.0,
                            last_error="connection reset", now=1_200.0, claim_mode="runtime")))

    # --- completion / restart notice (7) -------------------------------------------------------
    cases.append(case("completion_confirmed_marks_delivered", "completion",
                      facts(send_result={"success": True, "error": None, "retryable": False,
                                         "ambiguous": False, "message_id": "m1"})))
    cases.append(case("completion_ambiguous_never_claims_success", "completion",
                      facts(send_result={"success": True, "error": None, "retryable": False,
                                         "ambiguous": True, "message_id": None})))
    cases.append(case("completion_degraded_claim_released_unsent", "completion",
                      facts(send_result={"success": False, "error": "send_path_degraded",
                                         "retryable": True, "ambiguous": False, "message_id": None})))
    cases.append(case("notice_internal_footer_idempotent", "notice",
                      facts(notice_text="Process finished.  ")))
    cases.append(case("restart_notice_kept_on_degraded_send", "notice",
                      facts(notice_text="restarted", notice_send_result={
                          "success": False, "error": "send_path_degraded", "retryable": True,
                          "ambiguous": False, "message_id": None})))
    cases.append(case("restart_notice_delivered_target", "notice",
                      facts(notice_text="restarted", notice_thread_id="t9", notice_send_result={
                          "success": True, "error": None, "retryable": False,
                          "ambiguous": False, "message_id": "m2"})))
    cases.append(case("restart_replay_superseded_marker_dropped", "notice",
                      facts(notice_replay=True, notice_replay_raw_matches=False, notice_text="stale")))

    # --- retry / flood-wait (6) -----------------------------------------------------------------
    cases.append(case("retry_backoff_first_tier", "retry", facts(last_error="connection reset")))
    cases.append(case("retry_backoff_second_tier", "retry", facts(attempts=1, last_error="503 upstream")))
    cases.append(case("retry_last_attempt_reserved_for_boot", "retry",
                      facts(attempts=2, last_error="503 upstream")))
    cases.append(case("retry_reconnect_only_due_at_once", "retry", facts(last_error="send_path_degraded")))
    cases.append(case("retry_dead_target_is_final", "retry", facts(last_error="forbidden", dead_target=True)))
    cases.append(case("flood_raw_platform_wording", "retry",
                      facts(last_error="Flood control exceeded. Retry in 185 seconds")))

    # --- media eligibility (5) ------------------------------------------------------------------
    cases.append(case("media_image_batch_and_voice", "media",
                      facts(media_files=[media_file("/tmp/pic.JPG"),
                                         media_file("/tmp/voice.ogg", is_voice=True)])))
    cases.append(case("media_telegram_audio_attachment_is_voice", "media",
                      facts(media_files=[media_file("/tmp/song.mp3")])))
    cases.append(case("media_force_document_overrides_image", "media",
                      facts(force_document=True, media_files=[media_file("/tmp/pic.png")])))
    cases.append(case("media_text_refused_skips_attachments", "media",
                      facts(text_refused=True, media_files=[media_file("/tmp/pic.png")])))
    cases.append(case("media_unacked_is_uncertain_not_delivered", "media",
                      facts(media_files=[media_file("/tmp/pic.png", confirmed=False)])))

    # --- queued ordering / retry timers (5) -----------------------------------------------------
    cases.append(case("queue_fifo_hold_eligible_drop", "queue",
                      facts(queued_notices=[
                          notice("held", next_retry_at=1_020.0, retry_step=1),
                          notice("ready"),
                          notice("perm", refusal_permanent=True, injection_attempts=7),
                      ])))
    cases.append(case("queue_bounded_backoff_caps", "queue",
                      facts(queued_notices=[notice("later", next_retry_at=1_200.0, retry_step=5)])))
    cases.append(case("retry_timers_dedup_and_sort", "queue",
                      facts(retry_rows=[
                          retry_row("b", platform="slack", profile="default", updated_at=900.0),
                          retry_row("a", platform="telegram", updated_at=1_100.0),
                          retry_row("c", platform="telegram", updated_at=1_050.0),
                          retry_row("reconnect", last_error="send_path_degraded"),
                          retry_row("final", attempts=2),
                      ])))
    cases.append(case("startup_notices_dedupe_shared_chat", "notice",
                      facts(startup_targets=[
                          {"profile": None, "platform": "telegram", "chat_id": "c1",
                           "thread_id": None, "enabled": True, "live_transport": True},
                          {"profile": "secondary", "platform": "telegram", "chat_id": "c1",
                           "thread_id": None, "enabled": True, "live_transport": True},
                          {"profile": None, "platform": "slack", "chat_id": "c2",
                           "thread_id": None, "enabled": False, "live_transport": True},
                      ])))
    cases.append(case("startup_notices_suppressed_by_display_gate", "notice",
                      facts(warning_notifications_enabled=False, startup_targets=[
                          {"profile": None, "platform": "telegram", "chat_id": "c1",
                           "thread_id": None, "enabled": True, "live_transport": True},
                      ])))

    return cases


def build_fixture() -> dict[str, Any]:
    cases = build_cases()
    assert len(cases) == 30, len(cases)
    assert len({row["name"] for row in cases}) == len(cases), "duplicate case names"
    counts: dict[str, int] = {}
    for row in cases:
        counts[row["family"]] = counts.get(row["family"], 0) + 1
    return {
        "meta": {
            "wire_shapes": verify_source_shapes(),
            "counts": {"cases": len(cases), "by_family": counts},
        },
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({fixture['meta']['counts']['cases']} cases)")


if __name__ == "__main__":
    main()
