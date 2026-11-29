"""Record deterministic Kanban store / dispatcher decisions from the pinned Python sources.

The Rust port (`rust/hermes_backend/src/gateway_kanban.rs`) is a pure decision layer over injected
facts. Every expected value below is produced by a REAL pinned Python helper, with all of its
I/O leaves patched to injected facts so no database, process, clock, filesystem, socket or send is
touched:

* CRUD preconditions — `hermes_cli/kanban_db.py::_validate_model_override` /
  `_normalize_task_skills` and `hermes_cli/kanban_db_graph.py::initial_task_state`.
* Column transitions — `hermes_cli/kanban_db.py::_route_block` / `_parents_satisfied` /
  `_landing_status_after_parents` / `_resume_status_from_events` / `_has_sticky_block`.
* Owner identity / worker-slot gating — `tools/kanban_tools.py::_worker_guard` /
  `_require_task_id` / `_default_task_id` / `_enforce_worker_task_ownership` /
  `_reject_inherited_task_mutation` / `_reject_delegated_child_mutation` / `_visible` /
  `_require_orchestrator_tool`, with `agent.delegation_context` predicates injected.
* Dispatch ordering — the real `VALID_SORT_ORDERS["priority"]` SQL fragment run against an
  in-memory SQLite table of injected candidate rows.
* Watcher subscriptions — `hermes_cli/kanban_db_notify.py::_notify_profile_filter` / `add_notify_sub`
  and `gateway/kanban_watchers_notifier.py::TERMINAL_KINDS` / `_WAKE_KINDS` / `diagnostic_event` /
  `MAX_SEND_FAILURES`.
* Lineage — `hermes_cli/kanban_db_graph.py::initial_task_state` / `inherit_creator_origin` and
  `hermes_cli/kanban_db.py::link_tasks` preconditions.
* Redaction — `hermes_cli/kanban_db.py::redact_review_value` and
  `gateway/kanban_watchers_notifier.py::_safe_review_reason`. The heavy regex redactor
  (`agent.redact.redact_sensitive_text`) is replaced by the deterministic pure `mask_secrets`
  seam below, which the Rust core implements verbatim; every other step is the real helper body.

The heavy, unrelated import-time machinery of those modules is bypassed by compiling the *real*
helper definitions out of their pinned source with `ast` into lightweight modules, exactly as
`gen_kanban_policy_fixtures.py` does. Run with the pinned test python:

    <test python> migration/gen_gateway_kanban_fixtures.py
"""

from __future__ import annotations

import ast
import contextlib
import json
import re
import sqlite3
import sys
import time
import types
from pathlib import Path
from typing import Any, Iterable, Optional
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))
NOW = 1_800_000_000


# --------------------------------------------------------------------------- redactor seam ------
def mask_secrets(text: str) -> str:
    """Deterministic pure stand-in for `agent.redact.redact_sensitive_text`.

    Byte-for-byte mirrored by `rust/hermes_backend/src/gateway_kanban.rs::mask_secrets`: `sk-` /
    `ghp_` long tokens, `Bearer <token>` and `NAME=value` env assignments with a secret-shaped
    name. Only the *decision* around this seam (recursion, clipping, path scrubbing, field sets) is
    what the fixture records from real Python.
    """
    out: list[str] = []
    i = 0
    while i < len(text):
        rest = text[i:]
        if rest.startswith("sk-") or rest.startswith("ghp_"):
            prefix = 3 if rest.startswith("sk-") else 4
            end = prefix
            while end < len(rest) and rest[end].isascii() and rest[end].isalnum():
                end += 1
            if end - prefix >= 8:
                out.append("[redacted]")
                i += end
                continue
        if rest.startswith("Bearer "):
            end = 7
            while end < len(rest) and not rest[end].isspace():
                end += 1
            if end > 7:
                out.append("Bearer [redacted]")
                i += end
                continue
        end = 0
        while end < len(rest) and rest[end].isascii() and rest[end].isalnum():
            end += 1
        if 0 < end < len(rest) and rest[end] == "=":
            name = rest[:end]
            upper = name.upper()
            if any(word in upper for word in ("KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL")):
                value_end = end + 1
                while value_end < len(rest) and not rest[value_end].isspace() and rest[value_end] != ",":
                    value_end += 1
                if value_end > end + 1:
                    out.append(name + "=[redacted]")
                    i += value_end
                    continue
        out.append(text[i])
        i += 1
    return "".join(out)


# --------------------------------------------------------------------------- import stubs -------
_STUBS: dict[str, types.ModuleType] = {}


def _module(name: str, **attrs: Any) -> types.ModuleType:
    mod = types.ModuleType(name)
    for key, value in attrs.items():
        setattr(mod, key, value)
    sys.modules[name] = mod
    _STUBS[name] = mod
    return mod


_module("agent")
_module("agent.redact", redact_sensitive_text=lambda value, **kw: mask_secrets(value))
_module("agent.delegation_context", owned_kanban_task=lambda: "")
_module("toolsets", get_toolset_names=lambda: ["web", "terminal"])
_module("utils", unlink_files_older_than=lambda *a, **k: None)
_module(
    "hermes_cli.kanban_workflow",
    DEFAULT_STATUSES=["ready", "running", "blocked", "completed"],
    DEFAULT_WORKFLOW=[],
    ARCHIVED="archived",
)
_module("hermes_cli.process_identity", worker_birth=lambda proc: None)
_module("hermes_cli.quiet_single_query", KANBAN_WORKER_EXIT_TRAILER="")
_module("hermes_cli._startup_fast", project_root_str=lambda: "")
_module("gateway")
_module("gateway.status", get_process_start_time=lambda pid: None)
_module("gateway.session_context", get_session_env=lambda name, default="": default)


def _compile(path: Path, names: set[str], extra: dict[str, Any]) -> dict[str, Any]:
    """Compile named top-level definitions from a pinned source file into a namespace."""
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    wanted: list[ast.stmt] = []
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.ClassDef)) and node.name in names:
            wanted.append(node)
        elif isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id in names for target in node.targets
        ):
            wanted.append(node)
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.target.id in names:
            wanted.append(node)
    module = ast.Module(body=wanted, type_ignores=[])
    ast.fix_missing_locations(module)
    namespace = dict(extra)
    exec(compile(module, str(path), "exec"), namespace)  # noqa: S102 - pinned repo source
    missing = names - namespace.keys()
    assert not missing, f"{path.name}: helpers not found: {sorted(missing)}"
    return namespace


# --- kanban_db.py leaves -----------------------------------------------------------------------
_KB_NAMES = {
    "_json_or", "_json_dict", "_row_get", "_to_epoch", "_validate_model_override",
    "_normalize_task_skills", "KNOWN_TOOLSET_NAMES", "VALID_BLOCK_KINDS",
    "BLOCK_RECURRENCE_LIMIT", "VALID_SORT_ORDERS", "_BOARD_SLUG_RE", "_normalize_board_slug",
    "_route_block", "_parents_satisfied", "_landing_status_after_parents",
    "_resume_status_from_events", "_has_sticky_block", "_inherit_notify_subs",
    "redact_review_value",
}
_kb = _compile(
    _REPO / "hermes_cli" / "kanban_db.py",
    _KB_NAMES,
    {
        "re": re, "json": json, "time": time, "Optional": Optional, "Any": Any,
        "Iterable": Iterable, "get_toolset_names": lambda: ["web", "terminal"],
        "Path": Path,
    },
)
_module("hermes_cli.kanban_db", _inherit_notify_subs=_kb["_inherit_notify_subs"])

# --- kanban_db_graph.py leaves -----------------------------------------------------------------
_kg = _compile(
    _REPO / "hermes_cli" / "kanban_db_graph.py",
    {"initial_task_state", "inherit_creator_origin"},
    {"Optional": Optional, "Any": Any},
)

# --- kanban_db_notify.py leaves ----------------------------------------------------------------
_kn = _compile(
    _REPO / "hermes_cli" / "kanban_db_notify.py",
    {
        "_NOTIFY_DELIVERY_MODES", "_SUB_KEY_WHERE", "_sub_key",
        "_decode_notify_delivery_metadata", "_encode_notify_delivery_metadata",
        "_notify_profile_filter", "add_notify_sub",
    },
    {
        "Optional": Optional, "Any": Any, "Mapping": dict, "Iterable": Iterable,
        "json": json, "_SCALAR_TYPES": (str, int, float, bool), "time": time,
        "_kb": types.SimpleNamespace(write_txn=lambda conn: contextlib.nullcontext()),
    },
)

# --- kanban_tools.py leaves --------------------------------------------------------------------
_kt = _compile(
    _REPO / "tools" / "kanban_tools.py",
    {
        "_RUN_LIFECYCLE_TOOLS", "_Reject", "_check", "_profile_has_kanban_toolset",
        "_delegation_ctx", "_is_delegated_child_context", "_is_dispatcher_owned_worker",
        "_visible", "_reject_delegated_child_mutation", "_default_task_id", "_require_task_id",
        "_own_task_env", "_worker_run_id", "_reject_inherited_task_mutation",
        "_enforce_worker_task_ownership", "_worker_guard", "_require_orchestrator_tool",
        "_TASK_FIELDS", "_TASK_SUMMARY_FIELDS",
    },
    {
        "Any": Any, "Optional": Optional, "Callable": Any, "os": types.SimpleNamespace(environ={}),
        "tool_error": lambda message: message, "logger": types.SimpleNamespace(exception=lambda *a: None),
    },
)

# --- kanban_watchers_notifier.py leaves ---------------------------------------------------------
_kw = _compile(
    _REPO / "gateway" / "kanban_watchers_notifier.py",
    {"TERMINAL_KINDS", "_WAKE_KINDS", "MAX_SEND_FAILURES", "diagnostic_event", "_LOCAL_PATH_RE",
     "_safe_review_reason"},
    {"re": re, "Any": Any},
)

OUT = _REPO / "migration" / "fixtures" / "gateway_kanban.json"


# --------------------------------------------------------------------------- fake seams ---------
class _Rows:
    def __init__(self, rows: list[dict[str, Any]]) -> None:
        self._rows = rows

    def fetchone(self) -> Any:
        return self._rows[0] if self._rows else None

    def fetchall(self) -> list[dict[str, Any]]:
        return list(self._rows)

    def __iter__(self) -> Any:
        return iter(self._rows)


class _GraphConn:
    """Answers `initial_task_state`'s parent lookup from injected parent rows."""

    def __init__(self, parents: list[dict[str, Any]]) -> None:
        self.parents = parents

    def execute(self, sql: str, params: Any = ()) -> _Rows:
        return _Rows([
            {"id": p["id"], "status": p["status"], "tenant": p["tenant"]} for p in self.parents
        ])


class _ParentsConn:
    """Answers `_parents_satisfied` / `_landing_status_after_parents` from injected facts."""

    def __init__(self, satisfied: bool) -> None:
        self.satisfied = satisfied

    def execute(self, sql: str, params: Any = ()) -> _Rows:
        return _Rows([] if self.satisfied else [{"1": 1}])


class _ResumeConn:
    """Answers `_resume_status_from_events` from an injected `source_status`."""

    def __init__(self, resume_status: str) -> None:
        self.resume_status = resume_status

    def execute(self, sql: str, params: Any = ()) -> _Rows:
        return _Rows([{"payload": json.dumps({"source_status": self.resume_status})}])


class _NotifyConn:
    """Captures the INSERT so the real `add_notify_sub` mode/defaults can be read back."""

    def __init__(self) -> None:
        self.insert: tuple[Any, ...] | None = None

    def execute(self, sql: str, params: Any = ()) -> _Rows:
        if "INSERT OR IGNORE" in sql:
            self.insert = tuple(params)
        return _Rows([])


# --------------------------------------------------------------------------- case builders ------
def _facts(**overrides: Any) -> dict[str, Any]:
    return dict(overrides)


def _refusal_from_message(message: str) -> str:
    mapping = (
        ("delegate_task child agents are not Kanban run owners", "delegated_child"),
        ("delegate_task child contexts cannot mutate Kanban tasks or boards", "board_fenced"),
        ("does not own the inherited HERMES_KANBAN_TASK", "inherited_task_required"),
        ("no dispatcher-assigned task to default to", "task_required"),
        ("does not own it", "inherited_not_owned"),
        ("worker is scoped to task", "foreign_task"),
        ("HERMES_KANBAN_RUN_ID", "run_id_unproven"),
        ("orchestrator-only", "orchestrator_only"),
    )
    for needle, label in mapping:
        if needle in message:
            return label
    raise AssertionError(f"unmapped refusal: {message}")


def _create_case(name: str, **facts: Any) -> dict[str, Any]:
    f = _facts(**facts)
    f.setdefault("known_toolsets", ["web", "terminal"])
    status = "allowed"
    message = ""
    cleaned: list[str] = []
    if not str(f["title"]).strip():
        status, message = "missing_title", "title is required"
    else:
        try:
            _kb["_validate_model_override"](f.get("model_override"), f.get("provider_override"))
        except ValueError as exc:
            status, message = "provider_needs_model", str(exc)
        if status == "allowed":
            try:
                cleaned = list(_kb["_normalize_task_skills"](f.get("skills")))
            except ValueError as exc:
                text = str(exc)
                status = "skill_has_comma" if "comma" in text else "toolset_as_skill"
                message = text
    result_status, tenant = "", None
    if status == "allowed":
        parents = tuple(p["id"] for p in f["parents"])
        result_status, tenant = _kg["initial_task_state"](
            _GraphConn(f["parents"]), parents, f["initial_status"], f["triage"],
            f.get("explicit_tenant"),
        )
    return {
        "kind": "create", "name": name, "facts": f,
        "expected": {"outcome": status, "status": result_status, "tenant": tenant,
                     "skills": cleaned, "message": message},
    }


def _transition_case(name: str, **facts: Any) -> dict[str, Any]:
    f = _facts(**facts)
    action = f["action"]
    src = f["current_status"]
    proof = f["force"] or not f["live_claim"] or f["expected_run_id"] is not None

    def refuse(label: str) -> dict[str, Any]:
        return {"allowed": False, "target_status": "", "event_kind": "", "refusal": label,
                "rekind_reason": ""}

    def ok(status: str, event: str, rekind: str = "") -> dict[str, Any]:
        return {"allowed": True, "target_status": status, "event_kind": event, "refusal": "",
                "rekind_reason": rekind}

    if action == "complete":
        if not f["parents_satisfied"]:
            e = refuse("parents_not_satisfied")
        elif src not in ("running", "ready", "blocked", "review"):
            e = refuse("bad_status")
        elif not proof:
            e = refuse("live_claim")
        elif src != "review" and not f["has_evidence"]:
            e = refuse("empty_completion")
        else:
            e = ok("done", "completed")
    elif action == "block":
        kind = f.get("kind")
        if kind is not None and kind not in _kb["VALID_BLOCK_KINDS"]:
            e = refuse("invalid_kind")
        elif f["goal_mode"] and kind not in ("dependency", "needs_input"):
            e = refuse("goal_block_kind")
        elif src == "blocked":
            if kind is None or f["expected_run_id"] is not None or f["block_kind"] is not None:
                e = refuse("already_blocked")
            else:
                e = ok("blocked", "blocked")
        elif src not in ("running", "ready"):
            e = refuse("bad_status")
        else:
            rekind = ""
            if kind == "dependency" and f["parents_satisfied"]:
                kind, rekind = "needs_input", "no_open_parent"
            new_status, event, _, _, _ = _kb["_route_block"](
                kind, None, src, prev_kind=f["block_kind"], prev_recurrences=f["block_recurrences"],
            )
            e = ok(new_status, event, rekind)
    elif action == "schedule":
        if f["goal_mode"]:
            e = refuse("goal_schedule")
        elif src not in ("todo", "ready", "running", "blocked"):
            e = refuse("bad_status")
        elif not proof:
            e = refuse("live_claim")
        else:
            e = ok("scheduled", "scheduled")
    elif action == "request_review":
        if not f["parents_satisfied"]:
            e = refuse("parents_not_satisfied")
        elif src not in ("running", "ready"):
            e = refuse("bad_status")
        elif not proof:
            e = refuse("live_claim")
        elif not (f["reviewer_valid"] or f["prior_reviewer_available"]):
            e = refuse("reviewer")
        else:
            e = ok("review", "review_requested")
    elif action == "request_changes":
        landing = _kb["_landing_status_after_parents"](_ParentsConn(f["parents_satisfied"]), "t")
        if src != "running":
            e = refuse("not_review_run")
        elif f["claim_source_status"] != "review":
            e = refuse("not_review_claim")
        elif not f["run_id_matches"]:
            e = refuse("run_id_mismatch")
        elif not f["prior_reviewer_available"]:
            e = refuse("no_implementer")
        elif not f["has_evidence"]:
            e = refuse("reason_required")
        else:
            e = ok(landing, "changes_requested")
    elif action == "unblock":
        if src not in ("blocked", "scheduled"):
            e = refuse("bad_status")
        else:
            landing = _kb["_landing_status_after_parents"](_ParentsConn(f["parents_satisfied"]), "t")
            resume = _kb["_resume_status_from_events"](_ResumeConn(f["resume_status"]), "t")
            resume_ok = resume == "review"
            target = "review" if landing == "ready" and src == "blocked" and resume_ok else landing
            e = ok(target, "unblocked")
    elif action == "reopen":
        if src != "review":
            e = refuse("bad_status")
        else:
            landing = _kb["_landing_status_after_parents"](_ParentsConn(f["parents_satisfied"]), "t")
            e = ok(landing, "review_reopened")
    elif action == "claim":
        if src != "ready":
            e = refuse("bad_status")
        elif not f["parents_satisfied"]:
            e = refuse("parents_not_done")
        elif f["live_claim"] or not f["assignee_matches"]:
            e = refuse("claim_lost")
        else:
            e = ok("running", "claimed")
    elif action == "promote":
        if src not in ("todo", "blocked"):
            e = refuse("bad_status")
        elif not f["parents_satisfied"]:
            e = refuse("parents_not_satisfied")
        else:
            e = ok("ready", "promoted_manual")
    else:
        e = refuse("unknown_action")
    return {"kind": "transition", "name": name, "facts": f, "expected": e}


def _ownership_case(name: str, **facts: Any) -> dict[str, Any]:
    f = _facts(**facts)
    env = str(f.get("env_task_id") or "").strip()
    owned = str(f.get("owned_task_id") or "").strip()

    def delegation_ctx(predicate: str, default: bool) -> bool:
        if predicate == "is_delegated_child_context":
            return f["delegated_child_context"]
        if predicate == "is_delegated_child_process_context":
            return f["delegated_child_process"]
        if predicate == "is_dispatcher_owned_worker_context":
            return not (f["delegated_child_process"] or f["non_dispatcher_owned"])
        return default

    namespace = dict(_kt)
    namespace["os"] = types.SimpleNamespace(
        environ={
            "HERMES_KANBAN_TASK": env,
            "HERMES_KANBAN_RUN_ID": str(f.get("run_id") or ""),
        }
    )
    namespace["_delegation_ctx"] = delegation_ctx
    namespace["owned_kanban_task"] = lambda: owned if delegation_ctx("is_dispatcher_owned_worker_context", True) else ""
    namespace["_profile_has_kanban_toolset"] = lambda: f["toolset_enabled"]
    with patch.dict(_kt, namespace, clear=False):
        allowed, tid, refusal = True, "", ""
        try:
            tid = _kt["_worker_guard"](f["tool"], {"task_id": f.get("explicit_task_id")})
        except _kt["_Reject"] as exc:
            allowed, refusal = False, _refusal_from_message(exc.args[0])
        if f["board_fenced"] and allowed:
            # The durable fence lives in kanban_db._assert_not_delegated_child_mutation; this
            # core models its fail-closed verdict as a separate ownership refusal.
            allowed, refusal = False, "board_fenced"
        try:
            _kt["_require_orchestrator_tool"](f["tool"])
            orch_allowed = True
        except _kt["_Reject"] as exc:
            orch_allowed = False
            assert _refusal_from_message(exc.args[0]) == "orchestrator_only"
        visible_worker = _kt["_visible"](to_env_worker=True)
        visible_any = _kt["_visible"](to_env_worker=False)
    return {
        "kind": "ownership", "name": name, "facts": f,
        "expected": {
            "allowed": allowed, "task_id": tid, "refusal": refusal,
            "visible_env_worker": visible_worker, "visible_env_any": visible_any,
            "orchestrator_allowed": orch_allowed,
            "board_allowed": not (f["delegated_child_context"] or f["delegated_child_process"] or f["board_fenced"]),
        },
    }


def _dispatch_case(name: str, *, tasks: list[dict[str, Any]], order_by: str, limit: int) -> dict[str, Any]:
    conn = sqlite3.connect(":memory:")
    conn.execute(
        "CREATE TABLE tasks (id TEXT, status TEXT, priority INTEGER, created_at INTEGER, "
        "parents_satisfied INTEGER, claim_lock_free INTEGER, assignee_matches INTEGER)"
    )
    for task in tasks:
        conn.execute(
            "INSERT INTO tasks VALUES (?,?,?,?,?,?,?)",
            (task["id"], task["status"], task["priority"], task["created_at"],
             int(task["parents_satisfied"]), int(task["claim_lock_free"]), int(task["assignee_matches"])),
        )
    order = _kb["VALID_SORT_ORDERS"][order_by]
    rows = conn.execute(
        "SELECT id FROM tasks WHERE status = 'ready' AND parents_satisfied = 1 "
        "AND claim_lock_free = 1 AND assignee_matches = 1 "
        f"ORDER BY {order}, id ASC LIMIT ?",
        (limit,),
    ).fetchall()
    ids = [row[0] for row in rows]
    return {
        "kind": "dispatch", "name": name,
        "facts": {"tasks": tasks, "order_by": order_by, "limit": limit},
        "expected": {"ids": ids},
    }


def _subscription_case(name: str, **facts: Any) -> dict[str, Any]:
    f = _facts(**facts)
    stamp = str(f.get("notifier_profile") or "").strip()
    clause, params = _kn["_notify_profile_filter"](
        f["owned_profiles"], include_unowned=f["include_unowned"],
    )
    selected = clause != "0" and (stamp in params or (f["include_unowned"] and not stamp))
    conn = _NotifyConn()
    _kn["add_notify_sub"](
        conn,
        task_id=f["task_id"], platform=f["platform"], chat_id=f["chat_id"],
        thread_id=f.get("thread_id"), chat_type=f.get("chat_type"),
        notifier_profile=f.get("notifier_profile"), delivery_mode=f.get("delivery_mode"),
    )
    assert conn.insert is not None
    mode, chat_type = conn.insert[8], conn.insert[6]
    ev = types.SimpleNamespace(kind=f["event_kind"], payload={"kind": f.get("event_block_kind")})
    return {
        "kind": "subscription", "name": name, "facts": f,
        "expected": {
            "selected": selected, "delivery_mode": mode, "chat_type": chat_type,
            "terminal": f["event_kind"] in _kw["TERMINAL_KINDS"],
            "wake": f["event_kind"] in _kw["_WAKE_KINDS"],
            "diagnostic": _kw["diagnostic_event"](ev),
            "drop_sub": f["consecutive_send_failures"] >= _kw["MAX_SEND_FAILURES"],
            "remove_on_archive": f["archived"],
            "refusal": "" if selected else "notifier_profile outside this gateway's ownership",
        },
    }


def _lineage_case(name: str, **facts: Any) -> dict[str, Any]:
    f = _facts(**facts)
    parents = f["parents"]
    status, tenant = _kg["initial_task_state"](
        _GraphConn(parents), tuple(p["id"] for p in parents), f["initial_status"], f["triage"],
        f.get("explicit_tenant"),
    )
    child_session = str(f.get("child_session_id") or "").strip()
    creator_session = str(f.get("creator_session_id") or "").strip()
    inherited = child_session or creator_session
    # link_tasks preconditions, mirrored from the pinned source.
    link_allowed = True
    gated = False
    link_refusal = ""
    if not f.get("parent_present", True) or not f.get("child_present", True):
        link_allowed, link_refusal = False, "unknown task(s)"
    elif f["parent_id"] == f["child_id"]:
        link_allowed, link_refusal = False, "a task cannot depend on itself"
    elif f["child_status"] == "running" and (
        f.get("expected_child_run_id") is None
        or f.get("child_current_run_id") != f.get("expected_child_run_id")
    ):
        link_allowed, link_refusal = False, "child is already running"
    elif f.get("would_cycle"):
        link_allowed, link_refusal = False, "linking would create a cycle"
    else:
        parent_terminal = any(
            p["id"] == f["parent_id"] and p["status"] in ("done", "archived") for p in parents
        )
        gated = not parent_terminal and f["child_status"] == "ready"
    return {
        "kind": "lineage", "name": name, "facts": f,
        "expected": {
            "status": status, "tenant": tenant, "inherited_session_id": inherited,
            "subscription_cursor": max(0, f["child_max_event_id"]), "refusal": "",
            "link_allowed": link_allowed,
            "link_refusal": "unknown_task" if link_refusal == "unknown task(s)" else (
                "self_link" if link_refusal.startswith("a task") else (
                    "running_child" if link_refusal.startswith("child") else (
                        "cycle" if "cycle" in link_refusal else ""
                    )
                )
            ),
            "gated": gated,
            "link_target_status": "todo" if gated else f["child_status"],
        },
    }


def _redaction_case(name: str, **facts: Any) -> dict[str, Any]:
    f = _facts(**facts)
    redacted_text = _kw["_safe_review_reason"](f["text"], f["limit"])
    redacted_metadata = _kb["redact_review_value"](f["metadata"])
    fields = list(_kt["_TASK_SUMMARY_FIELDS"] if not f["full_fields"] else _kt["_TASK_FIELDS"])
    return {
        "kind": "redaction", "name": name, "facts": f,
        "expected": {"redacted_text": redacted_text, "redacted_metadata": redacted_metadata,
                     "fields": fields},
    }


# --------------------------------------------------------------------------- cases -------------
def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # create (7).
    cases.append(_create_case(
        "create_clean_no_parents", title="Ship the feature", model_override=None,
        provider_override=None, skills=["alpha", "beta", "alpha", "  "], initial_status="running",
        triage=False, parents=[], explicit_tenant=None,
    ))
    cases.append(_create_case(
        "create_todo_on_open_parent", title="Child", model_override=None, provider_override=None,
        skills=[], initial_status="running", triage=False,
        parents=[{"id": "t_parent", "status": "running", "tenant": "acme"},
                 {"id": "t_other", "status": "done", "tenant": None}],
        explicit_tenant=None,
    ))
    cases.append(_create_case(
        "create_triage_overrides_parent", title="Triage me", model_override=None,
        provider_override=None, skills=[], initial_status="running", triage=True,
        parents=[{"id": "t_parent", "status": "running", "tenant": None}], explicit_tenant=None,
    ))
    cases.append(_create_case(
        "create_blocked_initial_status_wins", title="Parked", model_override=None,
        provider_override=None, skills=[], initial_status="blocked", triage=True, parents=[],
        explicit_tenant="internal",
    ))
    cases.append(_create_case(
        "create_provider_needs_model", title="Bad override", model_override=None,
        provider_override="openrouter", skills=[], initial_status="running", triage=False,
        parents=[], explicit_tenant=None,
    ))
    cases.append(_create_case(
        "create_comma_skill_refused", title="Comma", model_override=None, provider_override=None,
        skills=["web,browser"], initial_status="running", triage=False, parents=[],
        explicit_tenant=None,
    ))
    cases.append(_create_case(
        "create_toolset_as_skill_refused", title="Toolset", model_override=None,
        provider_override=None, skills=["web"], initial_status="running", triage=False,
        parents=[], explicit_tenant=None,
    ))

    # transition (16).
    cases.append(_transition_case(
        "complete_running_with_evidence", action="complete", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=7, force=False, goal_mode=False,
        has_evidence=True, resume_status="ready",
    ))
    cases.append(_transition_case(
        "complete_live_claim_without_proof", action="complete", current_status="running",
        parents_satisfied=True, live_claim=True, expected_run_id=None, force=False, goal_mode=False,
        has_evidence=True, resume_status="ready",
    ))
    cases.append(_transition_case(
        "complete_live_claim_with_proof", action="complete", current_status="running",
        parents_satisfied=True, live_claim=True, expected_run_id=7, force=False, goal_mode=False,
        has_evidence=True, resume_status="ready",
    ))
    cases.append(_transition_case(
        "complete_open_parent", action="complete", current_status="ready", parents_satisfied=False,
        live_claim=False, expected_run_id=None, force=False, goal_mode=False, has_evidence=True,
        resume_status="ready",
    ))
    cases.append(_transition_case(
        "complete_empty_evidence", action="complete", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=None, force=False, goal_mode=False,
        has_evidence=False, resume_status="ready",
    ))
    cases.append(_transition_case(
        "block_dependency_no_open_parent_rekinds", action="block", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=None, force=False,
        block_kind=None, block_recurrences=0, goal_mode=False, kind="dependency",
        resume_status="ready",
    ))
    cases.append(_transition_case(
        "block_dependency_waits_in_todo", action="block", current_status="ready",
        parents_satisfied=False, live_claim=False, expected_run_id=None, force=False,
        block_kind=None, block_recurrences=0, goal_mode=False, kind="dependency",
        resume_status="ready",
    ))
    cases.append(_transition_case(
        "block_same_kind_loop_routes_triage", action="block", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=None, force=False,
        block_kind="needs_input", block_recurrences=1, goal_mode=False, kind="needs_input",
        resume_status="ready",
    ))
    cases.append(_transition_case(
        "block_goal_mode_capability_refused", action="block", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=None, force=False,
        block_kind=None, block_recurrences=0, goal_mode=True, kind="capability",
        resume_status="ready",
    ))
    cases.append(_transition_case(
        "schedule_goal_mode_refused", action="schedule", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=None, force=False,
        goal_mode=True, resume_status="ready",
    ))
    cases.append(_transition_case(
        "request_review_ok", action="request_review", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=9, force=False, goal_mode=False,
        reviewer_valid=True, prior_reviewer_available=False, resume_status="ready",
    ))
    cases.append(_transition_case(
        "request_review_unknown_reviewer", action="request_review", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=9, force=False, goal_mode=False,
        reviewer_valid=False, prior_reviewer_available=False, resume_status="ready",
    ))
    cases.append(_transition_case(
        "request_changes_routes_to_implementer", action="request_changes", current_status="running",
        parents_satisfied=True, live_claim=False, expected_run_id=11, current_run_id=11,
        force=False, goal_mode=False, claim_source_status="review", run_id_matches=True,
        prior_reviewer_available=True, has_evidence=True, resume_status="ready",
    ))
    cases.append(_transition_case(
        "unblock_restores_review", action="unblock", current_status="blocked",
        parents_satisfied=True, live_claim=False, expected_run_id=None, force=False,
        goal_mode=False, resume_status="review",
    ))
    cases.append(_transition_case(
        "claim_refuses_open_parent", action="claim", current_status="ready",
        parents_satisfied=False, live_claim=False, expected_run_id=None, force=False,
        goal_mode=False, assignee_matches=True, resume_status="ready",
    ))
    cases.append(_transition_case(
        "promote_from_todo", action="promote", current_status="todo", parents_satisfied=True,
        live_claim=False, expected_run_id=None, force=False, goal_mode=False, resume_status="ready",
    ))

    # ownership (10).
    cases.append(_ownership_case(
        "worker_owns_own_task", tool="kanban_complete", explicit_task_id=None, env_task_id="t_1",
        owned_task_id="t_1", delegated_child_context=False, delegated_child_process=False,
        dispatcher_owned=True, non_dispatcher_owned=False, toolset_enabled=True,
        run_id=12, run_id_resolvable=True, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "worker_foreign_task_refused", tool="kanban_complete", explicit_task_id="t_2",
        env_task_id="t_1", owned_task_id="t_1", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=True, non_dispatcher_owned=False,
        toolset_enabled=True, run_id=12, run_id_resolvable=True, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "inherited_task_not_owned", tool="kanban_complete", explicit_task_id="t_1",
        env_task_id="t_1", owned_task_id="", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=False, non_dispatcher_owned=True,
        toolset_enabled=True, run_id=12, run_id_resolvable=True, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "delegate_child_mutation_refused", tool="kanban_complete", explicit_task_id="t_3",
        env_task_id="t_1", owned_task_id="", delegated_child_context=True,
        delegated_child_process=True, dispatcher_owned=False, non_dispatcher_owned=False,
        toolset_enabled=False, run_id=12, run_id_resolvable=False, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "fenced_board_mutation_refused", tool="kanban_create", explicit_task_id="t_4",
        env_task_id=None, owned_task_id="", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=False, non_dispatcher_owned=False,
        toolset_enabled=True, run_id=None, run_id_resolvable=False, board_fenced=True,
    ))
    cases.append(_ownership_case(
        "inherited_task_id_required", tool="kanban_block", explicit_task_id=None,
        env_task_id="t_1", owned_task_id="", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=False, non_dispatcher_owned=True,
        toolset_enabled=True, run_id=12, run_id_resolvable=True, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "plain_task_id_required", tool="kanban_block", explicit_task_id=None, env_task_id=None,
        owned_task_id="", delegated_child_context=False, delegated_child_process=False,
        dispatcher_owned=False, non_dispatcher_owned=False, toolset_enabled=True,
        run_id=None, run_id_resolvable=False, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "unbound_run_id_lifecycle_refused", tool="kanban_complete", explicit_task_id=None,
        env_task_id="t_1", owned_task_id="t_1", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=True, non_dispatcher_owned=False,
        toolset_enabled=True, run_id=None, run_id_resolvable=False, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "heartbeat_not_gated_by_run_id", tool="kanban_heartbeat", explicit_task_id=None,
        env_task_id="t_1", owned_task_id="t_1", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=True, non_dispatcher_owned=False,
        toolset_enabled=True, run_id=None, run_id_resolvable=False, board_fenced=False,
    ))
    cases.append(_ownership_case(
        "orchestrator_tool_with_env_refused", tool="kanban_list", explicit_task_id=None,
        env_task_id="t_1", owned_task_id="t_1", delegated_child_context=False,
        delegated_child_process=False, dispatcher_owned=True, non_dispatcher_owned=False,
        toolset_enabled=True, run_id=12, run_id_resolvable=True, board_fenced=False,
    ))

    # dispatch (5).
    def cand(tid: str, status: str = "ready", priority: int = 0, created: int = 0,
             parents: bool = True, lock: bool = True, assignee: bool = True) -> dict[str, Any]:
        return {"id": tid, "status": status, "priority": priority, "created_at": created,
                "parents_satisfied": parents, "claim_lock_free": lock, "assignee_matches": assignee}

    cases.append(_dispatch_case(
        "dispatch_priority_then_created", order_by="priority", limit=10,
        tasks=[cand("t_low", priority=1, created=1), cand("t_high_old", priority=9, created=1),
               cand("t_high_new", priority=9, created=5)],
    ))
    cases.append(_dispatch_case(
        "dispatch_skips_unready_and_open_parents", order_by="priority", limit=10,
        tasks=[cand("t_done", status="done", priority=99), cand("t_blocked", status="blocked", priority=98),
               cand("t_open_parent", priority=50, parents=False), cand("t_ok", priority=1)],
    ))
    cases.append(_dispatch_case(
        "dispatch_skips_claim_and_assignee", order_by="priority", limit=10,
        tasks=[cand("t_claimed", priority=9, lock=False), cand("t_other", priority=8, assignee=False),
               cand("t_ok", priority=1)],
    ))
    cases.append(_dispatch_case(
        "dispatch_created_order", order_by="created", limit=10,
        tasks=[cand("t_b", priority=9, created=20), cand("t_a", priority=1, created=10)],
    ))
    cases.append(_dispatch_case(
        "dispatch_limit_caps", order_by="priority", limit=2,
        tasks=[cand("t_1", priority=3, created=1), cand("t_2", priority=2, created=2),
               cand("t_3", priority=1, created=3)],
    ))

    # subscription (9).
    cases.append(_subscription_case(
        "sub_api_server_defaults_notify_wake", task_id="t_1", platform="api_server", chat_id="s1",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="completed", event_status="done", event_block_kind=None,
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_explicit_mode_wins", task_id="t_2", platform="api_server", chat_id="s2",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode="notify", chat_type="channel", thread_id=None,
        event_kind="review_requested", event_status="review", event_block_kind=None,
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_chat_type_defaults_dm", task_id="t_3", platform="telegram", chat_id="42",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="blocked", event_status="blocked", event_block_kind="needs_input",
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_foreign_profile_not_selected", task_id="t_4", platform="telegram", chat_id="43",
        notifier_profile="other", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="completed", event_status="done", event_block_kind=None,
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_unowned_included_for_dispatch_owner", task_id="t_5", platform="telegram", chat_id="44",
        notifier_profile=None, owned_profiles=["default"], profile_filter_active=True,
        include_unowned=True, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="completed", event_status="done", event_block_kind=None,
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_completed_is_terminal_and_wake", task_id="t_6", platform="telegram", chat_id="45",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="completed", event_status="done", event_block_kind=None,
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_needs_input_block_not_diagnostic", task_id="t_7", platform="telegram", chat_id="46",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="blocked", event_status="blocked", event_block_kind="needs_input",
        consecutive_send_failures=0, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_twelve_failures_drops", task_id="t_8", platform="telegram", chat_id="47",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="crashed", event_status="ready", event_block_kind=None,
        consecutive_send_failures=12, archived=False,
    ))
    cases.append(_subscription_case(
        "sub_archive_removes", task_id="t_9", platform="telegram", chat_id="48",
        notifier_profile="default", owned_profiles=["default"], profile_filter_active=True,
        include_unowned=False, delivery_mode=None, chat_type=None, thread_id=None,
        event_kind="archived", event_status="archived", event_block_kind=None,
        consecutive_send_failures=0, archived=True,
    ))

    # lineage (7).
    cases.append(_lineage_case(
        "lineage_ready_with_done_parents", parents=[{"id": "t_p", "status": "done", "tenant": None}],
        explicit_tenant=None, initial_status="running", triage=False, creator_session_id="",
        child_session_id="", child_max_event_id=0, parent_id="t_p", child_id="t_c",
        child_status="ready", parent_present=True, child_present=True,
    ))
    cases.append(_lineage_case(
        "lineage_tenant_from_first_parent",
        parents=[{"id": "t_1", "status": "done", "tenant": None},
                 {"id": "t_2", "status": "done", "tenant": "acme"}],
        explicit_tenant=None, initial_status="running", triage=False, creator_session_id="",
        child_session_id="", child_max_event_id=0, parent_id="t_1", child_id="t_c",
        child_status="ready", parent_present=True, child_present=True,
    ))
    cases.append(_lineage_case(
        "lineage_inherits_creator_session", parents=[], explicit_tenant=None,
        initial_status="running", triage=False, creator_session_id="sess-99", child_session_id="",
        child_max_event_id=14, parent_id="t_p", child_id="t_c", child_status="ready",
        parent_present=True, child_present=True,
    ))
    cases.append(_lineage_case(
        "lineage_explicit_session_wins", parents=[], explicit_tenant=None, initial_status="running",
        triage=False, creator_session_id="sess-99", child_session_id="sess-explicit",
        child_max_event_id=14, parent_id="t_p", child_id="t_c", child_status="ready",
        parent_present=True, child_present=True,
    ))
    cases.append(_lineage_case(
        "link_self_refused", parents=[], explicit_tenant=None, initial_status="running",
        triage=False, creator_session_id="", child_session_id="", child_max_event_id=0,
        parent_id="t_x", child_id="t_x", child_status="ready", parent_present=True,
        child_present=True,
    ))
    cases.append(_lineage_case(
        "link_running_child_without_proof", parents=[], explicit_tenant=None,
        initial_status="running", triage=False, creator_session_id="", child_session_id="",
        child_max_event_id=0, parent_id="t_p", child_id="t_c", child_status="running",
        child_current_run_id=7, expected_child_run_id=None, parent_present=True, child_present=True,
    ))
    cases.append(_lineage_case(
        "link_ready_child_demoted", parents=[{"id": "t_p", "status": "running", "tenant": None}],
        explicit_tenant=None, initial_status="running", triage=False, creator_session_id="",
        child_session_id="", child_max_event_id=0, parent_id="t_p", child_id="t_c",
        child_status="ready", parent_present=True, child_present=True,
    ))

    # redaction (6).
    cases.append(_redaction_case(
        "redact_review_masks_token", text="reviewed with sk-abcdefgh1234 and ghp_1234567890",
        limit=160, metadata={}, full_fields=False,
    ))
    cases.append(_redaction_case(
        "redact_review_masks_nested_metadata", text="done", limit=160,
        metadata={"token": "ghp_9876543210", "nested": [{"apikey": "sk-12345678"}, 3, None]},
        full_fields=False,
    ))
    cases.append(_redaction_case(
        "redact_review_preserves_numbers", text="plain reason", limit=160,
        metadata={"count": 7, "flag": True, "empty": None}, full_fields=True,
    ))
    cases.append(_redaction_case(
        "safe_reason_scrubs_local_path", text="see /home/alice/notes.txt for details", limit=160,
        metadata={}, full_fields=False,
    ))
    cases.append(_redaction_case(
        "safe_reason_clips", text="word " * 60, limit=40, metadata={}, full_fields=False,
    ))
    cases.append(_redaction_case(
        "redact_field_sets", text="done", limit=160, metadata={}, full_fields=True,
    ))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 60, len(cases)
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {
        "create": 7, "transition": 16, "ownership": 10, "dispatch": 5,
        "subscription": 9, "lineage": 7, "redaction": 6,
    }, counts
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")
    print(counts)


if __name__ == "__main__":
    main()
