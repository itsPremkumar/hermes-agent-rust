"""Record deterministic **state-DB write-semantics** pure decisions for the Rust gateway.

This is a decision core, not the SQL. Every decision below is a verbatim mirror of real Python
fact-derivations, read with :mod:`ast` from the pinned sources (no import, no service, no clock,
filesystem, config, DB, socket or thread is touched):

* ``persistence/sqlite/conversation/_store/sessions.py`` — ``_insert_session_row`` /
  ``worker_lifecycle.insert_session_row_in_transaction`` keep-existing upsert, the tombstone
  refusal and ``end_session`` / ``_end_and_bump`` first-end-wins + generation bump.
* ``persistence/sqlite/conversation/_store/messages.py`` — ``_check_transcript_write_guards``
  (compression-lock / turn-lease / ended-parent fences), ``_encode_content`` (``\\x00json:``
  sentinel, literal-sentinel double-encode), ``_bump_session_counters`` and ``append_message``.
* ``persistence/sqlite/conversation/_store/compression.py`` — ``publish_compression_child`` /
  ``_publish_compression_child_on_conn`` (lease-lost / auto-end-clear / deliberate-end / empty
  handoff fences, generation bump).
* ``persistence/sqlite/conversation/_store/prompt_refresh.py`` + ``agent/prompt_refresh.py`` —
  monotonic refresh epochs and the cache-boundary invalidation (which sessions' stored-prompt
  rows must be rewritten).
* ``persistence/sqlite/authority/_runtime_ends.py`` / ``_runtime.py`` — ``begin_runtime_epoch``
  (single-writer ownership fence) and the ``_epoch`` gate.
* ``persistence/sqlite/authority/_admission_store.py`` — ``admit_session_input`` (idempotent by
  identity+digest, queue cap, gate), ``claim_session_input`` (FIFO single-writer + generation),
  ``settle_session_input`` and ``cancel_session_input`` (generation/replay fences).
* ``persistence/sqlite/authority/coordination.py`` — ``_claim_lease_row`` /
  ``try_acquire_compression_lock`` / ``refresh_compression_lock`` / ``release_compression_lock``.

Field lists and constants are read with :mod:`ast` from those real sources; import-time
assertions fail fixture generation on drift. Case inputs are injected facts; ``expected`` values
are the mirrors' results. Rust replay: ``rust/hermes_backend/tests/gateway_state_writes_parity.rs``;
Python freshness guard: ``migration/test_gateway_state_writes_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_state_writes_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_SCHEMA_DDL = _REPO / "persistence" / "sqlite" / "_schema_ddl.py"
_COMMON = _REPO / "persistence" / "sqlite" / "_state" / "common.py"
_VOCAB = _REPO / "persistence" / "authority" / "vocabulary.py"
_AUTH_COORD = _REPO / "persistence" / "authority" / "coordination.py"
_PROMPT_STORE = _REPO / "persistence" / "sqlite" / "conversation" / "_store" / "prompt_refresh.py"
_PROMPT_AGENT = _REPO / "agent" / "prompt_refresh.py"
_CORE = _REPO / "persistence" / "sqlite" / "conversation" / "_store" / "core.py"
_MESSAGES_SQL = _REPO / "persistence" / "sqlite" / "conversation" / "_store" / "messages_sql.py"
_MESSAGE_SESSION = _REPO / "persistence" / "sqlite" / "conversation" / "_store" / "sessions.py"
_OUT = _REPO / "migration" / "fixtures" / "gateway_state_writes.json"

KINDS = (
    "session_upsert", "session_end", "message_append", "epoch", "admit", "claim",
    "settle", "cancel", "lease_acquire", "lease_refresh", "lease_release",
    "compress_publish", "refresh_request", "refresh_invalidate",
)

# Hard-coded mirrors, asserted against the real source at import time.
RESET_END_REASONS = ("session_reset", "session_switch", "idle", "daily", "suspended", "resume_pending_expired")
RECOVERABLE_END_REASONS = ("agent_close", "ws_orphan_reap", "superseded_by_resume", "startup_orphan_reap")
AUTOMATIC_END_REASONS_EXTRA = ("tui_shutdown", "ws_disconnect", "idle_timeout", "lru_evict")
ADMISSION_QUEUE_MAX = 32
REPLAY_MAX_AGE_SECONDS = 48 * 3600.0
JSON_SENTINEL = "\x00json:"
PROFILE_KEY = "prompt_refresh.epoch"
SESSION_KEY_PREFIX = "prompt_refresh.epoch:"
SESSION_EPOCH_KEY = "prompt_refresh_epoch"
ADMISSION_STATUSES = ("queued", "started", "unknown", "terminal")
SETTLE_OUTCOMES = ("completed", "interrupted", "rejected", "failed")
STANDING_STATUSES = ("started", "unknown")
SESSION_BIND_FIELDS = (
    "source", "model", "model_config", "system_prompt_hash", "started_at",
    "parent_session_id", "cwd", "profile_name",
)
AUTOMATIC_END_REASONS = frozenset(RECOVERABLE_END_REASONS) | set(AUTOMATIC_END_REASONS_EXTRA)

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `StateWriteFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "now",
    "su_old", "su_new", "su_retired",
    "se_ended_at", "se_end_reason", "se_existing_reason", "se_source", "se_session_key", "se_generation",
    "ma_reject_compression_lock", "ma_lock_holder", "ma_lock_expires_at", "ma_lock_holder_dead",
    "ma_compression_lock_holder", "ma_reject_active_turn_lease", "ma_turn_lease_holder",
    "ma_lease_holder", "ma_lease_expires_at", "ma_lease_holder_dead", "ma_turn_lease_ttl",
    "ma_ended_by_compression", "ma_allow_closed_compression_parent", "ma_role", "ma_content",
    "ma_tool_calls", "ma_message_uid", "ma_message_count_before", "ma_tool_call_count_before",
    "ep_before", "ep_instance_id", "ep_profile_unowned",
    "ad_epoch", "ad_runtime_epoch", "ad_session_exists", "ad_existing", "ad_digest",
    "ad_queued_count", "ad_gate_refusal", "ad_new_admission_id",
    "cl_epoch", "cl_runtime_epoch", "cl_session_exists", "cl_blocked_statuses", "cl_workers",
    "cl_head_any", "cl_head", "cl_queued_head", "cl_runtime_generation", "cl_queued_owner_epoch",
    "cl_transcript_mark",
    "st_epoch", "st_runtime_epoch", "st_row_found", "st_row_status", "st_row_owner_epoch",
    "st_row_generation", "st_runtime_generation", "st_runtime_revision", "st_outcome",
    "ca_epoch", "ca_runtime_epoch", "ca_row_found", "ca_row_status", "ca_row_outcome",
    "la_holder", "la_existing", "la_now", "la_ttl",
    "lr_holder", "lr_row_holder", "lr_row_exists", "lr_now", "lr_ttl",
    "ls_holder", "ls_row_holder", "ls_row_exists",
    "cp_require_lease", "cp_lock_holder", "cp_lock_row_holder", "cp_lock_expires_at",
    "cp_require_refresh", "cp_lease_ttl", "cp_parent_ended", "cp_parent_end_reason",
    "cp_messages", "cp_generation_before", "cp_child_id",
    "rr_profile_epoch", "rr_session_epoch", "rr_session_id",
    "ri_requested", "ri_applied", "ri_session_ids",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "session_upsert": ("kind", "refused", "refusal", "row", "content_addressed"),
    "session_end": ("kind", "changed", "end_reason_after", "reset_reason", "generation_after"),
    "message_append": ("kind", "refusal", "renew_lease", "reclaim_lock", "reclaim_lease",
                       "encoded_content", "tool_count", "message_count_after",
                       "tool_call_count_after", "message_uid"),
    "epoch": ("kind", "epoch_after", "refused"),
    "admit": ("kind", "created", "refusal", "admission_id", "status", "owner_epoch"),
    "claim": ("kind", "outcome", "refusal", "generation", "owner_epoch", "transcript_mark",
              "queued_owner_epoch"),
    "settle": ("kind", "refusal", "status_after", "runtime_revision_after"),
    "cancel": ("kind", "refusal", "status_after"),
    "lease_acquire": ("kind", "acquired", "reclaimed_holder", "expires_at"),
    "lease_refresh": ("kind", "refreshed", "expires_at"),
    "lease_release": ("kind", "deleted"),
    "compress_publish": ("kind", "refusal", "clear_auto_end", "generation_after",
                         "message_count", "target_session_id"),
    "refresh_request": ("kind", "epoch", "key"),
    "refresh_invalidate": ("kind", "rebuild", "epoch_after", "rewrite_sessions", "rewrite_columns"),
}

# Rewrite columns for the cache-boundary invalidation, fixed by the two real contracts.
REWRITE_COLUMNS = ("system_prompt", "system_prompt_hash", f"model_config.{SESSION_EPOCH_KEY}")


# --------------------------------------------------------------------------- #
# Read real shapes / constants (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _numeric(expr: ast.expr) -> float:
    """Evaluate a constant numeric expression (literals + ``* + -``) without importing."""
    if isinstance(expr, ast.Constant) and isinstance(expr.value, (int, float)):
        return expr.value
    if isinstance(expr, ast.UnaryOp) and isinstance(expr.op, ast.USub):
        return -_numeric(expr.operand)
    if isinstance(expr, ast.BinOp):
        left, right = _numeric(expr.left), _numeric(expr.right)
        if isinstance(expr.op, ast.Mult):
            return left * right
        if isinstance(expr.op, ast.Add):
            return left + right
        if isinstance(expr.op, ast.Sub):
            return left - right
    raise AssertionError(f"unsupported numeric expression: {ast.dump(expr)}")


def _assign_literal(path: Path, name: str) -> Any:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is None:
            continue
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            if isinstance(value, ast.BinOp):
                return _numeric(value)
            return ast.literal_eval(value)
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _automatic_extra() -> tuple[str, ...]:
    """The literal set unioned with ``_RECOVERABLE_END_REASONS`` in ``_AUTOMATIC_END_REASONS``."""
    for node in _tree(_COMMON).body:
        value: ast.expr | None = None
        name = ""
        if isinstance(node, ast.Assign) and isinstance(node.value, ast.BinOp):
            name = node.targets[0].id if isinstance(node.targets[0], ast.Name) else ""
            value = node.value
        elif isinstance(node, ast.AnnAssign) and isinstance(node.value, ast.BinOp):
            name = node.target.id if isinstance(node.target, ast.Name) else ""
            value = node.value
        if name == "_AUTOMATIC_END_REASONS" and isinstance(value, ast.BinOp):
            for side in (value.left, value.right):
                if isinstance(side, ast.Set):
                    return tuple(e.value for e in side.elts
                                 if isinstance(e, ast.Constant) and isinstance(e.value, str))
    raise AssertionError("_state/common.py: _AUTOMATIC_END_REASONS literal set not found")


def _insert_columns() -> tuple[str, ...]:
    sql = _assign_literal(_MESSAGES_SQL, "_INSERT_MESSAGE_SQL")
    return tuple(re.findall(r"\w+", sql.split("(", 1)[1].split(")", 1)[0]))


def _bump_generation_sql() -> str:
    return _assign_literal(_MESSAGES_SQL, "_BUMP_GENERATION_SQL")


# Import-time drift assertions: mirrors must equal the real pinned source.
assert _assign_literal(_SCHEMA_DDL, "_RESET_END_REASONS") == RESET_END_REASONS
assert _assign_literal(_COMMON, "_RECOVERABLE_END_REASONS") == RECOVERABLE_END_REASONS
assert _automatic_extra() == AUTOMATIC_END_REASONS_EXTRA
assert _assign_literal(_VOCAB, "ADMISSION_QUEUE_MAX") == ADMISSION_QUEUE_MAX
assert _assign_literal(_AUTH_COORD, "DELEGATION_REPLAY_MAX_AGE_SECONDS") == REPLAY_MAX_AGE_SECONDS
assert _assign_literal(_CORE, "_CONTENT_JSON_PREFIX") == JSON_SENTINEL
assert _assign_literal(_PROMPT_STORE, "PROFILE_KEY") == PROFILE_KEY
assert _assign_literal(_PROMPT_STORE, "SESSION_KEY_PREFIX") == SESSION_KEY_PREFIX
assert _assign_literal(_PROMPT_AGENT, "SESSION_EPOCH_KEY") == SESSION_EPOCH_KEY
assert len(_insert_columns()) == 27
assert len(ADMISSION_STATUSES) == 4
assert set(FACT_KEYS) == {
    "now",
    "su_old", "su_new", "su_retired",
    "se_ended_at", "se_end_reason", "se_existing_reason", "se_source", "se_session_key", "se_generation",
    "ma_reject_compression_lock", "ma_lock_holder", "ma_lock_expires_at", "ma_lock_holder_dead",
    "ma_compression_lock_holder", "ma_reject_active_turn_lease", "ma_turn_lease_holder",
    "ma_lease_holder", "ma_lease_expires_at", "ma_lease_holder_dead", "ma_turn_lease_ttl",
    "ma_ended_by_compression", "ma_allow_closed_compression_parent", "ma_role", "ma_content",
    "ma_tool_calls", "ma_message_uid", "ma_message_count_before", "ma_tool_call_count_before",
    "ep_before", "ep_instance_id", "ep_profile_unowned",
    "ad_epoch", "ad_runtime_epoch", "ad_session_exists", "ad_existing", "ad_digest",
    "ad_queued_count", "ad_gate_refusal", "ad_new_admission_id",
    "cl_epoch", "cl_runtime_epoch", "cl_session_exists", "cl_blocked_statuses", "cl_workers",
    "cl_head_any", "cl_head", "cl_queued_head", "cl_runtime_generation", "cl_queued_owner_epoch",
    "cl_transcript_mark",
    "st_epoch", "st_runtime_epoch", "st_row_found", "st_row_status", "st_row_owner_epoch",
    "st_row_generation", "st_runtime_generation", "st_runtime_revision", "st_outcome",
    "ca_epoch", "ca_runtime_epoch", "ca_row_found", "ca_row_status", "ca_row_outcome",
    "la_holder", "la_existing", "la_now", "la_ttl",
    "lr_holder", "lr_row_holder", "lr_row_exists", "lr_now", "lr_ttl",
    "ls_holder", "ls_row_holder", "ls_row_exists",
    "cp_require_lease", "cp_lock_holder", "cp_lock_row_holder", "cp_lock_expires_at",
    "cp_require_refresh", "cp_lease_ttl", "cp_parent_ended", "cp_parent_end_reason",
    "cp_messages", "cp_generation_before", "cp_child_id",
    "rr_profile_epoch", "rr_session_epoch", "rr_session_id",
    "ri_requested", "ri_applied", "ri_session_ids",
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _bind(**over: Any) -> dict:
    base: dict[str, Any] = {key: None for key in SESSION_BIND_FIELDS}
    base["source"] = ""
    base.update(over)
    return {key: base[key] for key in SESSION_BIND_FIELDS}


def _session_upsert(f: dict) -> dict:
    """Keep-existing upsert; only the ``source='unknown'`` placeholder is replaced."""
    old, new = f["su_old"], f["su_new"]
    row: dict[str, Any] = {}
    for key in SESSION_BIND_FIELDS:
        if old is None:
            row[key] = new.get(key)
        elif key == "source":
            row[key] = new.get("source") if old.get("source") == "unknown" else old.get("source")
        else:
            row[key] = old.get(key) if old.get(key) is not None else new.get(key)
    refused = bool(f["su_retired"])
    return {
        "kind": "session_upsert", "refused": refused,
        "refusal": "retired" if refused else "",
        "row": row,
        "content_addressed": bool(new.get("system_prompt_hash")),
    }


def _session_end(f: dict) -> dict:
    """First end stamp wins; only a written boundary rotates the peer's generation."""
    changed = f["se_ended_at"] is None
    reason = f["se_end_reason"] if changed else f["se_existing_reason"]
    reset = f["se_end_reason"] in RESET_END_REASONS
    bump = changed and reset and bool(f["se_source"]) and bool(f["se_session_key"])
    return {
        "kind": "session_end", "changed": changed,
        "end_reason_after": reason, "reset_reason": reset,
        "generation_after": f["se_generation"] + 1 if bump else f["se_generation"],
    }


def _encode_content(content: Any) -> Any:
    """``messages._encode_content`` over an injected JSON value (surrogates already clean)."""
    if isinstance(content, str) and not content.startswith(JSON_SENTINEL):
        return content
    if content is None or isinstance(content, (int, float)):
        return content
    try:
        return JSON_SENTINEL + json.dumps(content)
    except (TypeError, ValueError):
        return str(content)


def _tool_calls_count(tool_calls: Any) -> int:
    """``messages_sql._tool_calls_count``."""
    return 0 if tool_calls is None else (len(tool_calls) if isinstance(tool_calls, list) else 1)


def _message_append(f: dict) -> dict:
    """``_check_transcript_write_guards`` + ``_encode_content`` + ``_bump_session_counters``."""
    now = f["now"]
    renew_lease = reclaim_lock = reclaim_lease = False
    refusal = ""
    # (1) compression lock, only for destructive mutations that opt in.
    if f["ma_reject_compression_lock"] and f["ma_lock_holder"] is not None:
        lock_stale = (f["ma_lock_expires_at"] is not None and f["ma_lock_expires_at"] <= now) or f["ma_lock_holder_dead"]
        if lock_stale:
            reclaim_lock = True
        elif f["ma_lock_holder"] != f["ma_compression_lock_holder"]:
            refusal = "compression_in_progress"
    # (2) turn lease: a matching owner renews an expired row; a rejected mutation reclaims a stale one.
    if not refusal and (f["ma_turn_lease_holder"] or f["ma_reject_active_turn_lease"]):
        if f["ma_turn_lease_holder"]:
            if f["ma_lease_holder"] is None or f["ma_lease_holder"] != f["ma_turn_lease_holder"]:
                refusal = "turn_lease_lost"
            elif f["ma_lease_expires_at"] is not None and f["ma_lease_expires_at"] <= now:
                renew_lease = True
        elif f["ma_lease_holder"] is not None:
            lease_stale = (f["ma_lease_expires_at"] is not None and f["ma_lease_expires_at"] <= now) or f["ma_lease_holder_dead"]
            if not lease_stale:
                refusal = "turn_lease_active"
            else:
                reclaim_lease = True
    # (3) ended compression parent (destructive writers only).
    if not refusal and f["ma_ended_by_compression"] and not f["ma_allow_closed_compression_parent"]:
        refusal = "compression_parent_closed"
    tool_count = _tool_calls_count(f["ma_tool_calls"])
    return {
        "kind": "message_append", "refusal": refusal,
        "renew_lease": renew_lease, "reclaim_lock": reclaim_lock, "reclaim_lease": reclaim_lease,
        "encoded_content": _encode_content(f["ma_content"]),
        "tool_count": tool_count,
        "message_count_after": f["ma_message_count_before"] + 1,
        "tool_call_count_after": f["ma_tool_call_count_before"] + tool_count,
        "message_uid": f["ma_message_uid"],
    }


def _epoch(f: dict) -> dict:
    """``begin_runtime_epoch``: ownership fence then monotonic bump."""
    refused = bool(f["ep_profile_unowned"])
    before = f["ep_before"] or 0
    return {
        "kind": "epoch",
        "epoch_after": before if refused else before + 1,
        "refused": refused,
    }


def _admit(f: dict) -> dict:
    """``admit_session_input``: epoch gate, identity+digest idempotency, queue cap, gate."""
    def refused(reason: str) -> dict:
        return {"kind": "admit", "created": False, "refusal": reason,
                "admission_id": "", "status": "", "owner_epoch": 0}
    if f["ad_epoch"] != f["ad_runtime_epoch"]:
        return refused("stale_epoch")
    if not f["ad_session_exists"]:
        return refused("not_found")
    old = f["ad_existing"]
    if old is not None:
        if old["payload_digest"] != f["ad_digest"]:
            return refused("admission_conflict")
        return {"kind": "admit", "created": False, "refusal": "",
                "admission_id": "", "status": old["status"], "owner_epoch": old["owner_epoch"]}
    if f["ad_queued_count"] >= ADMISSION_QUEUE_MAX:
        return refused("queue_full")
    if f["ad_gate_refusal"]:
        return refused(f["ad_gate_refusal"])
    return {"kind": "admit", "created": True, "refusal": "",
            "admission_id": f["ad_new_admission_id"], "status": "queued", "owner_epoch": f["ad_epoch"]}


def _claim(f: dict) -> dict:
    """``claim_session_input``: FIFO head + single-writer + generation bump."""
    def out(outcome: str, refusal: str = "", generation: int = 0, owner_epoch: int = 0,
            transcript_mark: int = 0, queued_owner_epoch: int = 0) -> dict:
        return {"kind": "claim", "outcome": outcome, "refusal": refusal,
                "generation": generation, "owner_epoch": owner_epoch,
                "transcript_mark": transcript_mark, "queued_owner_epoch": queued_owner_epoch}
    if f["cl_epoch"] != f["cl_runtime_epoch"]:
        return out("none", "stale_epoch")
    if "unknown" in f["cl_blocked_statuses"] or "unknown" in f["cl_workers"]:
        return out("none", "unknown_execution")
    if not f["cl_session_exists"]:
        return out("none", "not_found")
    if f["cl_blocked_statuses"] or f["cl_workers"]:
        return out("none")
    head = f["cl_queued_head"]
    if head is None:
        return out("none")
    if not f["cl_head_any"] and f["cl_head"] != head:
        return out("head_mismatch")
    return out("claimed", generation=f["cl_runtime_generation"] + 1, owner_epoch=f["cl_epoch"],
               transcript_mark=f["cl_transcript_mark"], queued_owner_epoch=f["cl_queued_owner_epoch"])


def _settle(f: dict) -> dict:
    """``settle_session_input``: started-owner-generation fence then terminal + revision bump."""
    def out(refusal: str = "", status: str = "", revision: int = 0) -> dict:
        return {"kind": "settle", "refusal": refusal,
                "status_after": status, "runtime_revision_after": revision}
    if f["st_outcome"] not in SETTLE_OUTCOMES:
        return out("invalid_params")
    if f["st_epoch"] != f["st_runtime_epoch"]:
        return out("stale_epoch")
    if not f["st_row_found"]:
        return out("not_found")
    if (f["st_row_status"] != "started" or f["st_row_owner_epoch"] != f["st_epoch"]
            or not isinstance(f["st_row_generation"], int)
            or f["st_row_generation"] != f["st_runtime_generation"]):
        return out("stale_generation")
    return out(status="terminal", revision=f["st_runtime_revision"] + 1)


def _cancel(f: dict) -> dict:
    """``cancel_session_input``: only a queued row is cancellable."""
    def out(refusal: str = "", status: str = "") -> dict:
        return {"kind": "cancel", "refusal": refusal, "status_after": status}
    if f["ca_epoch"] != f["ca_runtime_epoch"]:
        return out("stale_epoch")
    if not f["ca_row_found"]:
        return out("not_found")
    if f["ca_row_status"] == "unknown":
        return out("unknown_execution")
    if f["ca_row_status"] == "started" or f["ca_row_outcome"] == "steer":
        return out("stale_generation")
    if f["ca_row_status"] == "queued":
        return out(status="cancelled")
    return out(status=f["ca_row_status"])


def _lease_acquire(f: dict) -> dict:
    """``_claim_lease_row``: DELETE stale holder, INSERT OR IGNORE, SELECT to confirm owner."""
    existing = f["la_existing"]
    expires_at = f["la_now"] + f["la_ttl"]
    if existing is None:
        return {"kind": "lease_acquire", "acquired": True, "reclaimed_holder": "", "expires_at": expires_at}
    stale = (existing["expires_at"] < f["la_now"]) or bool(existing["holder_dead"])
    if stale:
        return {"kind": "lease_acquire", "acquired": True,
                "reclaimed_holder": existing["holder"], "expires_at": expires_at}
    return {"kind": "lease_acquire", "acquired": existing["holder"] == f["la_holder"],
            "reclaimed_holder": "", "expires_at": expires_at}


def _lease_refresh(f: dict) -> dict:
    """``refresh_compression_lock``: ownership decided by holder alone (TTL revival)."""
    return {
        "kind": "lease_refresh",
        "refreshed": bool(f["lr_row_exists"] and f["lr_row_holder"] == f["lr_holder"]),
        "expires_at": f["lr_now"] + f["lr_ttl"],
    }


def _lease_release(f: dict) -> dict:
    """``release_compression_lock``: holder-qualified DELETE."""
    return {
        "kind": "lease_release",
        "deleted": bool(f["ls_row_exists"] and f["ls_row_holder"] == f["ls_holder"]),
    }


def _compress_publish(f: dict) -> dict:
    """``_publish_compression_child_on_conn`` preconditions + runtime_generation bump."""
    def out(refusal: str = "", clear: bool = False, generation: int = 0,
            count: int = 0, target: str = "") -> dict:
        return {"kind": "compress_publish", "refusal": refusal, "clear_auto_end": clear,
                "generation_after": generation, "message_count": count, "target_session_id": target}
    if f["cp_require_lease"]:
        holder_ok = (f["cp_lock_row_holder"] is not None
                     and f["cp_lock_row_holder"] == f["cp_lock_holder"]
                     and f["cp_lock_expires_at"] is not None
                     and f["cp_lock_expires_at"] > f["now"])
        if not holder_ok:
            return out("lease_lost")
    clear = False
    if f["cp_parent_ended"]:
        if f["cp_parent_end_reason"] in AUTOMATIC_END_REASONS:
            clear = True
        else:
            return out("parent_ended")
    if not f["cp_messages"]:
        return out("empty_handoff")
    return out(clear=clear, generation=f["cp_generation_before"] + 1,
               count=len(f["cp_messages"]), target=f["cp_child_id"])


def _refresh_request(f: dict) -> dict:
    """``prompt_refresh.request_prompt_refresh``: max(profile, session) + 1."""
    key = PROFILE_KEY if not f["rr_session_id"] else SESSION_KEY_PREFIX + f["rr_session_id"]
    return {
        "kind": "refresh_request",
        "epoch": max(f["rr_profile_epoch"], f["rr_session_epoch"]) + 1,
        "key": key,
    }


def _refresh_invalidate(f: dict) -> dict:
    """Cache-boundary invalidation: only sessions replaying a stored prompt are rebuilt."""
    rebuild = bool(f["ri_requested"] and f["ri_applied"] < f["ri_requested"])
    return {
        "kind": "refresh_invalidate",
        "rebuild": rebuild,
        "epoch_after": f["ri_requested"] if rebuild else f["ri_applied"],
        "rewrite_sessions": list(f["ri_session_ids"]) if rebuild else [],
        "rewrite_columns": list(REWRITE_COLUMNS),
    }


_RECOMPUTE = {
    "session_upsert": _session_upsert, "session_end": _session_end,
    "message_append": _message_append, "epoch": _epoch, "admit": _admit,
    "claim": _claim, "settle": _settle, "cancel": _cancel,
    "lease_acquire": _lease_acquire, "lease_refresh": _lease_refresh,
    "lease_release": _lease_release, "compress_publish": _compress_publish,
    "refresh_request": _refresh_request, "refresh_invalidate": _refresh_invalidate,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "now": 1_700_000_100.0,
        # session upsert
        "su_old": None,
        "su_new": _bind(source="tui", model="gpt-4o", model_config='{"provider":"x"}',
                        system_prompt_hash="sha-new", started_at=1000.0,
                        parent_session_id=None, cwd="/work", profile_name="default"),
        "su_retired": False,
        # session end
        "se_ended_at": None, "se_end_reason": "compression", "se_existing_reason": None,
        "se_source": "telegram", "se_session_key": "chat:1", "se_generation": 4,
        # message append
        "ma_reject_compression_lock": False, "ma_lock_holder": None,
        "ma_lock_expires_at": None, "ma_lock_holder_dead": False,
        "ma_compression_lock_holder": None, "ma_reject_active_turn_lease": False,
        "ma_turn_lease_holder": None, "ma_lease_holder": None,
        "ma_lease_expires_at": None, "ma_lease_holder_dead": False, "ma_turn_lease_ttl": 300.0,
        "ma_ended_by_compression": False, "ma_allow_closed_compression_parent": False,
        "ma_role": "user", "ma_content": "hello", "ma_tool_calls": None,
        "ma_message_uid": "uid-fixed", "ma_message_count_before": 5, "ma_tool_call_count_before": 2,
        # epoch
        "ep_before": None, "ep_instance_id": "inst-1", "ep_profile_unowned": False,
        # admit
        "ad_epoch": 3, "ad_runtime_epoch": 3, "ad_session_exists": True,
        "ad_existing": None, "ad_digest": "digest-a", "ad_queued_count": 0,
        "ad_gate_refusal": "", "ad_new_admission_id": "adm-new",
        # claim
        "cl_epoch": 3, "cl_runtime_epoch": 3, "cl_session_exists": True,
        "cl_blocked_statuses": [], "cl_workers": [], "cl_head_any": True,
        "cl_head": None, "cl_queued_head": "adm-head", "cl_runtime_generation": 7,
        "cl_queued_owner_epoch": 2, "cl_transcript_mark": 42,
        # settle
        "st_epoch": 3, "st_runtime_epoch": 3, "st_row_found": True, "st_row_status": "started",
        "st_row_owner_epoch": 3, "st_row_generation": 8, "st_runtime_generation": 8,
        "st_runtime_revision": 5, "st_outcome": "completed",
        # cancel
        "ca_epoch": 3, "ca_runtime_epoch": 3, "ca_row_found": True,
        "ca_row_status": "queued", "ca_row_outcome": "",
        # lease acquire
        "la_holder": "me", "la_existing": None, "la_now": 1_700_000_100.0, "la_ttl": 300.0,
        # lease refresh / release
        "lr_holder": "me", "lr_row_holder": "me", "lr_row_exists": True,
        "lr_now": 1_700_000_100.0, "lr_ttl": 300.0,
        "ls_holder": "me", "ls_row_holder": "me", "ls_row_exists": True,
        # compress publish
        "cp_require_lease": True, "cp_lock_holder": "me", "cp_lock_row_holder": "me",
        "cp_lock_expires_at": 1_700_000_200.0, "cp_require_refresh": False, "cp_lease_ttl": 300.0,
        "cp_parent_ended": False, "cp_parent_end_reason": None,
        "cp_messages": [{"role": "user", "content": "hi"}], "cp_generation_before": 4, "cp_child_id": "child-1",
        # refresh
        "rr_profile_epoch": 0, "rr_session_epoch": 0, "rr_session_id": "",
        "ri_requested": 3, "ri_applied": 1, "ri_session_ids": ["s-a", "s-b"],
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    base.update(overrides)
    return base


def _lease(holder: str, expires_at: float, dead: bool = False) -> dict:
    return {"holder": holder, "expires_at": expires_at, "holder_dead": dead}


def _admission(digest: str, status: str = "queued", owner_epoch: int = 3,
               generation: int | None = None) -> dict:
    return {"payload_digest": digest, "status": status, "owner_epoch": owner_epoch,
            "generation": generation}


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert tuple(expected) == VERDICT_KEYS[kind], (kind, name, tuple(expected) ^ VERDICT_KEYS[kind])
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── session upsert (4) ───────────────────────────────────────────────────────
    add("session_upsert", "upsert_fresh_insert_all_new", _facts())
    add("session_upsert", "upsert_keeps_existing_non_null", _facts(su_old=_bind(
        source="tui", model="old-model", model_config='{"provider":"old"}',
        system_prompt_hash="sha-old", started_at=999.0, parent_session_id="p-old", cwd="/old",
        profile_name="p1")))
    add("session_upsert", "upsert_replaces_unknown_source_placeholder", _facts(su_old=_bind(
        source="unknown", model="old-model", system_prompt_hash="sha-old")))
    add("session_upsert", "upsert_retired_tombstone_refuses", _facts(su_retired=True))

    # ── session end (3) ──────────────────────────────────────────────────────────
    add("session_end", "end_open_rotates_generation", _facts())
    add("session_end", "end_already_ended_keeps_first_reason", _facts(
        se_ended_at=900.0, se_existing_reason="compression", se_end_reason="idle"))
    add("session_end", "end_non_boundary_does_not_rotate", _facts(se_end_reason="agent_close"))
    add("session_end", "end_boundary_without_route_does_not_rotate", _facts(se_session_key=""))

    # ── message append (6) ───────────────────────────────────────────────────────
    add("message_append", "append_clean_commit", _facts())
    add("message_append", "append_list_content_sentinels", _facts(
        ma_content=[{"type": "text", "text": "hi"}]))
    add("message_append", "append_literal_sentinel_double_encodes", _facts(
        ma_content=JSON_SENTINEL + "smuggle"))
    add("message_append", "append_tool_calls_bump_counter", _facts(ma_tool_calls=[{"id": "1"}, {"id": "2"}]))
    add("message_append", "append_stale_lock_reclaimed", _facts(
        ma_reject_compression_lock=True, ma_lock_holder="other",
        ma_lock_expires_at=1_700_000_050.0, ma_compression_lock_holder="me"))
    add("message_append", "append_foreign_lock_refuses", _facts(
        ma_reject_compression_lock=True, ma_lock_holder="other",
        ma_lock_expires_at=1_700_000_400.0, ma_compression_lock_holder="me"))
    add("message_append", "append_lost_turn_lease_refuses", _facts(
        ma_turn_lease_holder="me", ma_lease_holder="other"))
    add("message_append", "append_expired_own_lease_renews", _facts(
        ma_turn_lease_holder="me", ma_lease_holder="me", ma_lease_expires_at=1_700_000_050.0))
    add("message_append", "append_ended_compression_parent_refuses", _facts(ma_ended_by_compression=True))
    add("message_append", "append_mutation_reclaims_stale_lease", _facts(
        ma_reject_active_turn_lease=True, ma_lease_holder="other",
        ma_lease_expires_at=1_700_000_050.0, ma_lease_holder_dead=True))

    # ── epoch (3) ────────────────────────────────────────────────────────────────
    add("epoch", "epoch_begin_from_none", _facts())
    add("epoch", "epoch_begin_bumps", _facts(ep_before=6))
    add("epoch", "epoch_unowned_profile_refuses", _facts(ep_before=6, ep_profile_unowned=True))

    # ── admit (5) ────────────────────────────────────────────────────────────────
    add("admit", "admit_new_creates_queued", _facts())
    add("admit", "admit_exact_replay_returns_existing", _facts(
        ad_existing=_admission("digest-a", status="terminal", owner_epoch=1)))
    add("admit", "admit_digest_conflict_refuses", _facts(ad_existing=_admission("digest-b")))
    add("admit", "admit_queue_full_refuses", _facts(ad_queued_count=ADMISSION_QUEUE_MAX))
    add("admit", "admit_stale_epoch_refuses", _facts(ad_epoch=2))

    # ── claim (5) ────────────────────────────────────────────────────────────────
    add("claim", "claim_head_bumps_generation", _facts())
    add("claim", "claim_head_mismatch_returns_false", _facts(cl_head_any=False, cl_head="adm-other"))
    add("claim", "claim_blocked_returns_none", _facts(cl_blocked_statuses=["started"]))
    add("claim", "claim_unknown_refuses", _facts(cl_workers=["unknown"]))
    add("claim", "claim_no_queue_returns_none", _facts(cl_queued_head=None))

    # ── settle (3) ───────────────────────────────────────────────────────────────
    add("settle", "settle_terminal_bumps_revision", _facts())
    add("settle", "settle_stale_generation_refuses", _facts(st_runtime_generation=9))
    add("settle", "settle_invalid_outcome_refuses", _facts(st_outcome="mystery"))

    # ── cancel (3) ───────────────────────────────────────────────────────────────
    add("cancel", "cancel_queued_succeeds", _facts())
    add("cancel", "cancel_started_refuses", _facts(ca_row_status="started"))
    add("cancel", "cancel_unknown_refuses", _facts(ca_row_status="unknown"))

    # ── lease acquire (3) ────────────────────────────────────────────────────────
    add("lease_acquire", "lease_acquire_fresh", _facts())
    add("lease_acquire", "lease_acquire_reclaims_expired", _facts(
        la_existing=_lease("other", 1_700_000_050.0)))
    add("lease_acquire", "lease_acquire_held_by_other_fails", _facts(
        la_existing=_lease("other", 1_700_000_400.0)))
    add("lease_acquire", "lease_acquire_reclaims_dead_holder", _facts(
        la_existing=_lease("dead-pid", 1_700_000_400.0, dead=True)))

    # ── lease refresh / release (3) ──────────────────────────────────────────────
    add("lease_refresh", "lease_refresh_owner_revives", _facts(lr_row_holder="me"))
    add("lease_refresh", "lease_refresh_non_owner_fails", _facts(lr_row_holder="other"))
    add("lease_release", "lease_release_owner_deletes", _facts())
    add("lease_release", "lease_release_non_owner_noop", _facts(ls_row_holder="other"))

    # ── compress publish (5) ─────────────────────────────────────────────────────
    add("compress_publish", "publish_clean_commit", _facts())
    add("compress_publish", "publish_lease_lost_refuses", _facts(cp_lock_row_holder="other"))
    add("compress_publish", "publish_clears_automatic_end", _facts(
        cp_parent_ended=True, cp_parent_end_reason="idle_timeout"))
    add("compress_publish", "publish_deliberate_end_refuses", _facts(
        cp_parent_ended=True, cp_parent_end_reason="user_delete"))
    add("compress_publish", "publish_empty_handoff_refuses", _facts(cp_messages=[]))

    # ── refresh (6) ──────────────────────────────────────────────────────────────
    add("refresh_request", "refresh_request_profile_first", _facts())
    add("refresh_request", "refresh_request_session_scoped", _facts(
        rr_profile_epoch=4, rr_session_epoch=9, rr_session_id="s-a"))
    add("refresh_request", "refresh_request_profile_wins", _facts(
        rr_profile_epoch=12, rr_session_epoch=9, rr_session_id="s-a"))
    add("refresh_invalidate", "refresh_invalidate_rebuilds_stored_prompts", _facts())
    add("refresh_invalidate", "refresh_invalidate_current_no_rebuild", _facts(
        ri_requested=3, ri_applied=3))
    add("refresh_invalidate", "refresh_invalidate_no_request_no_rebuild", _facts(
        ri_requested=0, ri_applied=0))

    # Every kind's union of expected keys must cover its whole verdict allowlist.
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
            "All facts injected (no clock/env/DB/fs/thread). Constants + field lists read "
            "with ast from the real persistence/authority/agent sources; see module docstring."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "reset_end_reasons": list(RESET_END_REASONS),
        "automatic_end_reasons": sorted(AUTOMATIC_END_REASONS),
        "admission_queue_max": ADMISSION_QUEUE_MAX,
        "replay_max_age_seconds": REPLAY_MAX_AGE_SECONDS,
        "json_sentinel": JSON_SENTINEL,
        "refresh_profile_key": PROFILE_KEY,
        "refresh_session_key_prefix": SESSION_KEY_PREFIX,
        "session_epoch_key": SESSION_EPOCH_KEY,
        "rewrite_columns": list(REWRITE_COLUMNS),
        "insert_message_columns": list(_insert_columns()),
        "bump_generation_sql": _bump_generation_sql(),
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    _OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
