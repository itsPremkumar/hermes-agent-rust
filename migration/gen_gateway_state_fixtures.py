"""Record deterministic gateway **in-memory session-state** pure decisions.

Phase 3's native session registry is a decision core only. Every decision below is a
verbatim mirror of a real Python fact-derivation in:

* ``tui_gateway/methods_session.py`` — ``_create_session`` (id minting, idempotency,
  seed coercion, stored/resolved ids, row-persistence gate), ``_session_row_summary``
  (the compact listing projection), ``_listing_rows`` / ``session.list`` / ``most_recent``
  (ordering, source deny-list, hidden/archived filtering, limit), ``_denied_source`` and
  ``_auto_resume_denied_source``.
* ``tui_gateway/session_registry.py`` — ``_new_session_key`` / ``_MINTED_SESSION_KEY_RE`` /
  ``_is_server_minted_key`` / ``_any_live_session_claims_key`` (minted-key validation and
  the fail-closed materialization gate).
* ``tui_gateway/session_history.py`` — ``_coerce_seed_history`` / ``_history_to_messages``
  (only ``user``/``assistant``/``system`` seeds, ``display_kind="hidden"`` excluded from
  the wire) and ``_start_inflight_turn`` / ``_append_inflight_delta``.
* ``tui_gateway/prompt_turn.py`` — ``_commit_turn_history`` (user row at submit,
  assistant rows at commit, ``history_version`` CAS, pivot-marker merge, desync warning).
* ``persistence/conversation/sessions.py`` — ``INTERNAL_LISTING_SOURCES`` and
  ``SessionOrder`` (the real deny-list and order vocabulary).
* ``session_rules/session_ids.py`` — ``new_session_id`` (the ``YYYYMMDD_HHMMSS_<hex6>``
  stored-id shape).

Field lists are read with :mod:`ast` from those real sources — no import, no service,
no clock, filesystem, config, DB, socket or thread is touched. The case inputs are
injected facts; ``expected`` values are the mirrors' results. The Rust replay lives in
``rust/hermes_backend/tests/gateway_state_parity.rs``; the freshness guard is
``migration/test_gateway_state_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_state_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_METHODS_SESSION = _REPO / "tui_gateway" / "methods_session.py"
_METHODS_PROFILES = _REPO / "tui_gateway" / "methods_profiles.py"
_SESSION_HISTORY = _REPO / "tui_gateway" / "session_history.py"
_SESSION_REGISTRY = _REPO / "tui_gateway" / "session_registry.py"
_SESSIONS_PY = _REPO / "persistence" / "conversation" / "sessions.py"
_CONTRACTS_SESSIONS = _REPO / "tui_gateway" / "contracts" / "sessions.py"
_SESSION_IDS = _REPO / "session_rules" / "session_ids.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_state.json"

KINDS = ("mint", "idem", "create", "info", "append", "list", "recent")

# Hard-coded mirrors of the ast-read source shapes. The generator asserts them against
# the real source at import time so a drift fails the fixture generation itself.
SESSION_ROW_FIELDS = (
    "id", "resolved_id", "title", "preview", "started_at", "message_count",
    "source", "_lineage_root_id", "live_message_count",
)
SEED_MESSAGE_FIELDS = ("role", "content", "text", "display_kind")
CREATE_RESULT_FIELDS = ("session_id", "stored_session_id", "message_count", "messages", "info")
SEED_ROLES = ("user", "assistant", "system")
DENIED_SOURCES = ("kanban", "tool", "oneshot")
LISTING_ORDERS = ("started_at", "last_active")
MINTED_KEY_PATTERN = r"^\d{8}_\d{6}_[0-9a-f]{6}$"
STORED_HEX_LEN = 6
RUNTIME_HEX_LEN = 8

# The one injected-fact shape. Every case carries exactly these keys (Python defaults
# fill the rest), and the Rust `SessionStateFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "stamp", "stored_hex", "runtime_hex", "seed_messages", "idem_key", "idem_sid",
    "idem_stored_id", "idem_session_live", "idem_age", "idem_ttl", "target", "found",
    "lazy", "live_claims_target", "tip_id", "revision", "mutated",
    "copy_parent_history", "parent_session_id", "parent_history", "explicit_cwd",
    "remote_cwd", "row", "tip_row", "live_message_count", "before_messages",
    "history_version", "current_version", "user_text", "assistant_text",
    "user_display_kind", "assistant_display_kind", "seq", "events_emitted",
    "pivot_marker_only", "rows", "include_hidden", "limit", "order", "include_subagents",
)

# Verdict keys per kind (`kind` is the serde internal tag and is always present).
VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "mint": ("kind", "session_id", "stored_session_id", "minted_key_valid",
             "is_server_minted", "materialize"),
    "idem": ("kind", "reuse", "expired", "session_id"),
    "create": ("kind", "session_id", "stored_session_id", "resolved_id", "revision",
               "message_count", "messages", "idempotent_reuse", "persist_row", "error"),
    "info": ("kind", *SESSION_ROW_FIELDS),
    "append": ("kind", "appended", "history_version_after", "message_count_after",
               "seq_after", "committed", "warning"),
    "list": ("kind", "sessions"),
    "recent": ("kind", "session"),
}

_MINTED_RE = re.compile(MINTED_KEY_PATTERN)
_DENIED = frozenset(DENIED_SOURCES)


# --------------------------------------------------------------------------- #
# Read real shapes (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _func(path: Path, name: str) -> ast.FunctionDef:
    for node in ast.walk(_tree(path)):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node  # type: ignore[return-value]
    raise AssertionError(f"{path.name}: function {name} not found")


def _return_dict(node: ast.AST) -> ast.Dict:
    for child in ast.walk(node):
        if isinstance(child, ast.Return) and isinstance(child.value, ast.Dict):
            return child.value
    raise AssertionError("no literal dict returned")


def _dict_keys(d: ast.Dict) -> list[str]:
    """Keys in source order, expanding ``**{...}`` / ``**(a if ... else {..})`` inline."""
    out: list[str] = []
    for key, value in zip(d.keys, d.values):
        if isinstance(key, ast.Constant) and isinstance(key.value, str):
            out.append(key.value)
        elif key is None:
            for sub in ast.walk(value):
                if isinstance(sub, ast.Dict):
                    out.extend(
                        k.value for k in sub.keys
                        if isinstance(k, ast.Constant) and isinstance(k.value, str)
                    )
    return out


def _class_fields(path: Path, class_name: str) -> tuple[str, ...]:
    for node in _tree(path).body:
        if isinstance(node, ast.ClassDef) and node.name == class_name:
            fields: list[str] = []
            for stmt in node.body:
                if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
                    continue
                wire = stmt.target.id
                if isinstance(stmt.value, ast.Call):
                    for kw in stmt.value.keywords:
                        if kw.arg == "alias" and isinstance(kw.value, ast.Constant):
                            wire = kw.value.value
                fields.append(wire)
            return tuple(fields)
    raise AssertionError(f"{path.name}: class {class_name} not found")


def _assign_literal(path: Path, name: str) -> Any:
    tree = _tree(path)
    for node in tree.body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is None:
            continue
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return ast.literal_eval(value)
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _module_level_assign(name: str) -> str:
    """The regex argument of ``<name> = re.compile(r"...")`` in session_registry."""
    tree = _tree(_SESSION_REGISTRY)
    for node in tree.body:
        if not isinstance(node, ast.Assign) or not isinstance(node.value, ast.Call):
            continue
        if not any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
            continue
        call = node.value
        if isinstance(call.func, ast.Attribute) and call.func.attr == "compile" and call.args:
            pattern = call.args[0]
            if isinstance(pattern, ast.Constant) and isinstance(pattern.value, str):
                return pattern.value
    raise AssertionError(f"session_registry.py: re.compile assignment {name} not found")


def _new_runtime_hex_len() -> int:
    """``uuid.uuid4().hex[:8]`` in ``methods_session._new_runtime_ids``."""
    for node in ast.walk(_func(_METHODS_SESSION, "_new_runtime_ids")):
        if not isinstance(node, ast.Subscript):
            continue
        slice_node = node.slice
        if isinstance(slice_node, ast.Slice) and isinstance(slice_node.upper, ast.Constant):
            if isinstance(slice_node.upper.value, int):
                return slice_node.upper.value
        if isinstance(slice_node, ast.Constant) and isinstance(slice_node.value, int):
            return slice_node.value
    raise AssertionError("_new_runtime_ids: hex slice length not found")


def _seed_roles() -> tuple[str, ...]:
    """The ``item.get("role") not in (...)`` allowlist in ``_coerce_seed_history``."""
    for node in ast.walk(_func(_SESSION_HISTORY, "_coerce_seed_history")):
        if not isinstance(node, ast.Compare) or not any(
            isinstance(op, ast.NotIn) for op in node.ops
        ):
            continue
        for comp in node.comparators:
            if isinstance(comp, (ast.Tuple, ast.List)):
                values = tuple(
                    e.value for e in comp.elts
                    if isinstance(e, ast.Constant) and isinstance(e.value, str)
                )
                if values == SEED_ROLES:
                    return values
    raise AssertionError("_coerce_seed_history: seed role allowlist not found")


def _session_order_values() -> tuple[str, ...]:
    for node in _tree(_SESSIONS_PY).body:
        if isinstance(node, ast.ClassDef) and node.name == "SessionOrder":
            return tuple(
                stmt.value.value for stmt in node.body
                if isinstance(stmt, ast.Assign) and isinstance(stmt.value, ast.Constant)
                and isinstance(stmt.value.value, str)
                and any(isinstance(t, ast.Name) for t in stmt.targets)
            )
    raise AssertionError("SessionOrder enum not found")


def _session_row_fields() -> tuple[str, ...]:
    """The row summary's literal keys plus the ``_display_count_field`` contribution."""
    head = _dict_keys(_return_dict(_func(_METHODS_SESSION, "_session_row_summary")))
    tail = _dict_keys(_return_dict(_func(_METHODS_PROFILES, "_display_count_field")))
    return tuple(head + tail)


# Import-time drift assertions: the hard-coded mirrors must equal the real source lists.
assert _session_row_fields() == SESSION_ROW_FIELDS
assert _class_fields(_CONTRACTS_SESSIONS, "SeedMessage") == SEED_MESSAGE_FIELDS
assert _class_fields(_CONTRACTS_SESSIONS, "SessionCreateResult") == CREATE_RESULT_FIELDS
assert _seed_roles() == SEED_ROLES
assert tuple(_assign_literal(_SESSIONS_PY, "INTERNAL_LISTING_SOURCES")) == DENIED_SOURCES
assert _session_order_values() == LISTING_ORDERS
assert _module_level_assign("_MINTED_SESSION_KEY_RE") == MINTED_KEY_PATTERN
assert _assign_literal(_SESSION_IDS, "DEFAULT_HEX_LEN") == STORED_HEX_LEN
assert _new_runtime_hex_len() == RUNTIME_HEX_LEN
assert set(FACT_KEYS) == {
    "stamp", "stored_hex", "runtime_hex", "seed_messages", "idem_key", "idem_sid",
    "idem_stored_id", "idem_session_live", "idem_age", "idem_ttl", "target", "found",
    "lazy", "live_claims_target", "tip_id", "revision", "mutated",
    "copy_parent_history", "parent_session_id", "parent_history", "explicit_cwd",
    "remote_cwd", "row", "tip_row", "live_message_count", "before_messages",
    "history_version", "current_version", "user_text", "assistant_text",
    "user_display_kind", "assistant_display_kind", "seq", "events_emitted",
    "pivot_marker_only", "rows", "include_hidden", "limit", "order", "include_subagents",
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _is_server_minted(value: str) -> bool:
    """``session_registry._is_server_minted_key`` — fail-closed full match."""
    return bool(value and _MINTED_RE.fullmatch(value))


def _message(role: str, text: str, display_kind: str | None = None) -> dict:
    # Stored rows carry `content`; `text` is the wire projection, not a stored field.
    return {"role": role, "content": text, "text": None, "display_kind": display_kind}


def _coerce_seed(value: Any) -> list[dict]:
    """``session_history._coerce_seed_history`` over injected rows."""
    out: list[dict] = []
    for item in value if isinstance(value, list) else ():
        if not isinstance(item, dict) or item.get("role") not in SEED_ROLES:
            continue
        content = item.get("text") if item.get("content") is None else item.get("content")
        if not (isinstance(content, str) and content.strip()):
            continue
        row = _message(item["role"], content)
        row["text"] = None  # the seed shape only carries `content` (+ optional display_kind)
        if item.get("display_kind") == "hidden":
            row["display_kind"] = "hidden"
        out.append(row)
    return out


def _wire_messages(rows: list[dict]) -> list[dict]:
    """``session_history._history_to_messages`` (hidden rows never reach the wire)."""
    out: list[dict] = []
    for row in rows:
        if row.get("display_kind") == "hidden":
            continue
        out.append({"role": row["role"], "text": row.get("text") or row["content"]})
    return out


def _mint(f: dict) -> dict:
    """``_new_session_key`` + ``_new_runtime_ids`` + minted-key validation/materialization."""
    stored = f"{f['stamp']}_{f['stored_hex']}"[: 8 + 1 + 6 + 1 + STORED_HEX_LEN]
    runtime = f["runtime_hex"][:RUNTIME_HEX_LEN]
    minted_valid = _is_server_minted(stored)
    target_minted = _is_server_minted(f["target"])
    materialize = (
        not f["found"] and not f["lazy"] and target_minted
        and not f["live_claims_target"]
    )
    return {
        "kind": "mint", "session_id": runtime, "stored_session_id": stored,
        "minted_key_valid": minted_valid, "is_server_minted": target_minted,
        "materialize": materialize,
    }


def _idem(f: dict) -> dict:
    """``_create_session`` idempotency gate (TTL and live-record checks injected)."""
    expired = f["idem_age"] > f["idem_ttl"]
    reuse = (
        bool(f["idem_key"]) and not expired
        and bool(f["idem_sid"]) and f["idem_session_live"]
    )
    return {
        "kind": "idem", "reuse": reuse, "expired": expired,
        "session_id": f["idem_sid"] if reuse else "",
    }


def _create(f: dict) -> dict:
    idem, minted = _idem(f), _mint(f)
    if idem["reuse"]:
        sid, stored = idem["session_id"], f["idem_stored_id"]
        seeds = _coerce_seed(f["seed_messages"])
    else:
        sid, stored = minted["session_id"], minted["stored_session_id"]
        seeds = _coerce_seed(f["parent_history"] if f["copy_parent_history"] else f["seed_messages"])
    messages = _wire_messages(seeds)
    error = None
    if f["copy_parent_history"] and not f["parent_session_id"]:
        error = "4008: parent_session_id is required when copying parent history"
    return {
        "kind": "create", "session_id": sid, "stored_session_id": stored,
        "resolved_id": f["tip_id"] or stored,
        "revision": f["revision"] + 1 if f["mutated"] else f["revision"],
        "message_count": len(messages), "messages": messages,
        "idempotent_reuse": idem["reuse"],
        "persist_row": bool(seeds) or (f["explicit_cwd"] and bool(f["remote_cwd"])),
        "error": error,
    }


def _summary(row: dict, tip: dict | None = None, resolved_id: str | None = None,
             live: int | None = None) -> dict:
    """``methods_session._session_row_summary`` (the compact listing projection)."""
    tip = tip or row
    out: dict = {
        "id": row.get("id") or "",
        "title": row.get("title") or "",
        "preview": tip.get("preview") or "",
        "started_at": tip.get("started_at") or 0,
        "message_count": tip.get("message_count") or 0,
        "source": row.get("source") or "",
        "_lineage_root_id": row.get("_lineage_root_id"),
    }
    if resolved_id is not None:
        out = {"id": out.pop("id"), "resolved_id": resolved_id, **out}
    if live is not None:
        out["live_message_count"] = live
    return out


def _info(f: dict) -> dict:
    """``_session_row_summary`` projected from injected stored + tip rows."""
    rid = f["tip_id"] or None
    return {
        "kind": "info",
        **_summary(f["row"], f["tip_row"], rid, f["live_message_count"]),
    }


def _append(f: dict) -> dict:
    """``prompt_turn._commit_turn_history`` for one turn (user row then assistant row)."""
    before = list(f["before_messages"])
    user_row = _message("user", f["user_text"], f["user_display_kind"] or None)
    appended = [user_row]
    expected = f["history_version"] + 1  # the user row bumps history_version at submit
    committed = f["current_version"] == expected or f["pivot_marker_only"]
    warning = None
    if committed:
        if f["assistant_text"]:
            appended.append(_message("assistant", f["assistant_text"],
                                     f["assistant_display_kind"] or None))
        version_after = f["current_version"] + 1
    else:
        version_after = f["current_version"]
        warning = "History changed during this turn — the response above is visible but not written to session history"
    return {
        "kind": "append", "appended": appended,
        "history_version_after": version_after,
        "message_count_after": len(before) + len(appended),
        "seq_after": f["seq"] + f["events_emitted"],
        "committed": committed, "warning": warning,
    }


def _ordered(f: dict) -> list[dict]:
    """``_listing_rows`` ordering + ``session.list``/``most_recent`` filters."""
    kept: list[dict] = []
    for row in f["rows"]:
        source = (row.get("source") or "").strip().lower()
        if source in _DENIED and not f["include_subagents"]:
            continue
        if not f["include_hidden"] and (row.get("hidden") or row.get("archived")):
            continue
        if row.get("closed"):
            continue
        kept.append(dict(row))
    if f["order"] == "started_at":
        key = lambda r: r.get("started_at") or 0
    else:
        key = lambda r: r.get("last_active") or r.get("started_at") or 0
    kept.sort(key=key, reverse=True)  # Python's sort is stable; equal keys keep input order
    return kept[: max(0, int(f["limit"]))]


def _list(f: dict) -> dict:
    return {
        "kind": "list",
        "sessions": [
            _summary(r, r, r.get("resolved_id"), r.get("live_message_count"))
            for r in _ordered(f)
        ],
    }


def _recent(f: dict) -> dict:
    """``session.most_recent``: human-facing, plus the ``source='unknown'`` guard."""
    rows = [
        r for r in _ordered(f)
        if (r.get("source") or "").strip().lower() != "unknown"
    ]
    return {
        "kind": "recent",
        "session": _summary(rows[0], rows[0], rows[0].get("resolved_id"),
                            rows[0].get("live_message_count")) if rows else None,
    }


_RECOMPUTE = {
    "mint": _mint, "idem": _idem, "create": _create, "info": _info,
    "append": _append, "list": _list, "recent": _recent,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _row(sid: str, *, title: str = "", source: str = "tui", started: float = 1000.0,
         active: float = 0.0, count: int = 0, preview: str = "", hidden: bool = False,
         archived: bool = False, closed: bool = False, root: str | None = None,
         resolved: str | None = None, live: int | None = None) -> dict:
    return {
        "id": sid, "resolved_id": resolved, "title": title, "preview": preview,
        "started_at": started, "last_active": active, "message_count": count,
        "source": source, "_lineage_root_id": root, "live_message_count": live,
        "hidden": hidden, "archived": archived, "closed": closed,
        "_lineage_ids": [],
    }


def _facts(**overrides: Any) -> dict:
    """A complete injected-fact bundle; cases override only what they exercise."""
    base: dict[str, Any] = {
        # mint / validation
        "stamp": "20261126_120000",
        "stored_hex": "abc123",
        "runtime_hex": "deadbee7",
        "target": "20261126_120000_abc123",
        "found": False,
        "lazy": False,
        "live_claims_target": False,
        "tip_id": "",
        "revision": 3,
        "mutated": False,
        # idempotency
        "idem_key": "",
        "idem_sid": "",
        "idem_stored_id": "",
        "idem_session_live": False,
        "idem_age": 0.0,
        "idem_ttl": 300.0,
        # create / seed
        "seed_messages": [],
        "copy_parent_history": False,
        "parent_session_id": "",
        "parent_history": [],
        "explicit_cwd": False,
        "remote_cwd": "",
        # info projection
        "row": _row("20261126_120000_abc123"),
        "tip_row": _row("20261126_120000_abc123"),
        "live_message_count": None,
        # message append
        "before_messages": [],
        "history_version": 0,
        "current_version": 1,
        "user_text": "hello",
        "assistant_text": "hi there",
        "user_display_kind": "",
        "assistant_display_kind": "",
        "seq": 10,
        "events_emitted": 3,
        "pivot_marker_only": False,
        # list / recent
        "rows": [],
        "include_hidden": False,
        "limit": 200,
        "order": "last_active",
        "include_subagents": False,
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    base.update(overrides)
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert set(expected) <= set(VERDICT_KEYS[kind]), (name, set(expected) ^ set(VERDICT_KEYS[kind]))
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── mint / validation (6) ───────────────────────────────────────────────────
    add("mint", "mint_well_formed_key", _facts())
    add("mint", "mint_short_hex_rejected", _facts(stored_hex="abc12"))
    add("mint", "mint_uppercase_hex_rejected", _facts(stored_hex="ABC123"))
    add("mint", "resume_minted_unclaimed_materializes", _facts())
    add("mint", "resume_minted_live_claim_refuses", _facts(live_claims_target=True))
    add("mint", "resume_lazy_refuses_materialize", _facts(lazy=True))
    add("mint", "resume_arbitrary_target_refuses", _facts(target="not-a-minted-key", found=True))

    # ── idempotency (4) ─────────────────────────────────────────────────────────
    add("idem", "idem_fresh_hit_reuses", _facts(
        idem_key="retry-1", idem_sid="a1b2c3d4", idem_session_live=True))
    add("idem", "idem_expired_is_fresh", _facts(
        idem_key="retry-1", idem_sid="a1b2c3d4", idem_session_live=True, idem_age=301.0))
    add("idem", "idem_closed_session_is_fresh", _facts(
        idem_key="retry-1", idem_sid="a1b2c3d4", idem_session_live=False))
    add("idem", "idem_no_key_is_fresh", _facts())

    # ── create projection (6) ───────────────────────────────────────────────────
    add("create", "create_empty_draft_no_row", _facts())
    add("create", "create_seed_drops_hidden", _facts(seed_messages=[
        _message("user", "hello"),
        {**_message("assistant", "scaffolding"), "display_kind": "hidden"},
        {"role": "system", "content": "note", "text": None, "display_kind": None},
        {"role": "tool", "content": "ignored", "text": None, "display_kind": None},
        {"role": "user", "content": "   ", "text": None, "display_kind": None},
    ]))
    add("create", "create_idempotent_reuse", _facts(
        idem_key="retry-1", idem_sid="a1b2c3d4", idem_stored_id="20261125_090000_111111",
        idem_session_live=True))
    add("create", "create_tip_resolved_id_and_revision", _facts(
        tip_id="20261126_120000_999999", mutated=True))
    add("create", "create_branch_copies_parent_display", _facts(
        copy_parent_history=True, parent_session_id="parent-1",
        parent_history=[_message("user", "from parent")]))
    add("create", "create_branch_missing_parent_errors", _facts(
        copy_parent_history=True, parent_session_id="", parent_history=[_message("user", "x")]))
    add("create", "create_remote_project_persists_row", _facts(
        explicit_cwd=True, remote_cwd="D:\\work\\proj"))

    # ── info projection (4) ─────────────────────────────────────────────────────
    add("info", "info_full_lineage_and_live_count", _facts(
        row=_row("root-1", title="Chat", started=1000.0, source="desktop",
                 root="root-1", resolved="tip-1"),
        tip_row=_row("tip-1", title="Tip", count=12, preview="last words"),
        tip_id="tip-1", live_message_count=11))
    add("info", "info_older_store_omits_live_count", _facts(
        row=_row("s-1", title="Chat", count=4, source="tui"),
        tip_row=_row("s-1", count=4)))
    add("info", "info_defaults_missing_title_and_source", _facts(
        row=_row("s-2", title="", source=""), tip_row=_row("s-2")))
    add("info", "info_tip_supplies_count_and_preview", _facts(
        row=_row("s-3", title="Old", count=2),
        tip_row=_row("s-3", title="New", count=9, preview="tip preview")))

    # ── append / counters (5) ───────────────────────────────────────────────────
    add("append", "append_clean_turn", _facts())
    add("append", "append_empty_assistant", _facts(assistant_text=""))
    add("append", "append_version_desync_refuses_commit", _facts(current_version=7))
    add("append", "append_pivot_marker_merge", _facts(
        history_version=2, current_version=5, pivot_marker_only=True))
    add("append", "append_seq_numbering", _facts(seq=41, events_emitted=6))

    # ── list ordering / filtering (5) ───────────────────────────────────────────
    add("list", "list_last_active_desc", _facts(rows=[
        _row("s-old", started=100.0, active=100.0, title="old"),
        _row("s-new", started=200.0, active=300.0, title="new"),
        _row("s-mid", started=300.0, active=200.0, title="mid"),
    ]))
    add("list", "list_started_at_desc", _facts(order="started_at", rows=[
        _row("s-a", started=100.0, active=999.0),
        _row("s-b", started=300.0, active=1.0),
        _row("s-c", started=200.0, active=500.0),
    ]))
    add("list", "list_hidden_and_archived_excluded", _facts(rows=[
        _row("s-plain", started=100.0, active=400.0),
        _row("s-hidden", started=200.0, active=300.0, hidden=True),
        _row("s-archived", started=300.0, active=200.0, archived=True),
        _row("s-closed", started=400.0, active=100.0, closed=True),
    ]))
    add("list", "list_include_hidden_readmits", _facts(include_hidden=True, rows=[
        _row("s-plain", started=100.0, active=400.0),
        _row("s-hidden", started=200.0, active=300.0, hidden=True),
    ]))
    add("list", "list_denied_sources_and_subagents", _facts(rows=[
        _row("s-tui", started=100.0, active=500.0, source="tui"),
        _row("w-kanban", started=200.0, active=400.0, source="kanban"),
        _row("w-tool", started=300.0, active=300.0, source="tool"),
        _row("w-oneshot", started=400.0, active=200.0, source="oneshot"),
    ]))
    add("list", "list_limit_and_stable_ties", _facts(limit=2, rows=[
        _row("s-b", started=100.0, active=300.0),
        _row("s-a", started=200.0, active=300.0),
        _row("s-c", started=300.0, active=100.0),
    ]))

    # ── recent (3) ──────────────────────────────────────────────────────────────
    add("recent", "recent_newest_human_session", _facts(rows=[
        _row("s-1", started=100.0, active=100.0, title="old"),
        _row("s-2", started=200.0, active=300.0, title="new", resolved="tip-2"),
    ]))
    add("recent", "recent_skips_unknown_guard_placeholder", _facts(rows=[
        _row("guard", started=500.0, active=999.0, source="unknown"),
        _row("s-real", started=200.0, active=300.0, title="real"),
    ]))
    add("recent", "recent_empty", _facts(rows=[
        _row("w-kanban", started=100.0, active=100.0, source="kanban"),
    ]))

    # Sparse verdicts (info omits resolved_id / live_message_count when absent) must still
    # cover the whole allowlist across the recorded cases.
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
            "All facts injected (no clock/env/DB/fs/thread). Field lists read with ast "
            "from tui_gateway/methods_session.py, tui_gateway/session_history.py, "
            "tui_gateway/session_registry.py, persistence/conversation/sessions.py, "
            "session_rules/session_ids.py and tui_gateway/contracts/sessions.py."
        ),
        "kinds": list(KINDS),
        "session_row_fields": list(SESSION_ROW_FIELDS),
        "seed_message_fields": list(SEED_MESSAGE_FIELDS),
        "create_result_fields": list(CREATE_RESULT_FIELDS),
        "seed_roles": list(SEED_ROLES),
        "denied_sources": list(DENIED_SOURCES),
        "listing_orders": list(LISTING_ORDERS),
        "minted_key_pattern": MINTED_KEY_PATTERN,
        "stored_hex_len": STORED_HEX_LEN,
        "runtime_hex_len": RUNTIME_HEX_LEN,
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
