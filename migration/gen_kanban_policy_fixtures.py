"""Record deterministic Kanban policy decisions from the pinned Python helpers.

The Rust port (`rust/hermes_backend/src/kanban_policy.rs`) is a pure decision layer over injected
facts. Every expected value below is produced by a REAL pinned Python helper; all of its I/O leaves
(board DB, admission ledger, PID liveness, birth fingerprint, clock, env, i18n) are patched to
injected facts so no database, process, clock or filesystem is touched:

* board eligibility — `hermes_cli.kanban_boards._board_slug_arg` / `_cmd_boards_switch` and
  `hermes_cli.kanban_db._normalize_board_slug`.
* ownership/reclaim — `hermes_cli.kanban_owner_recovery.owner_reclaim_paused`,
  `owner_attempt_provably_over`, `bound_interpreter_gone`, `owner_reclaim_blocked`,
  `owner_reclaim_blocked_after_kill`, `owner_attempt_note`, `reclaim_error`,
  `managed_run_exit_code`, plus the real
  `hermes_cli.kanban_db_dispatch._worker_alive` leaf (its PID/fingerprint probes patched).
* resume — `hermes_cli.kanban_resume_guard.kanban_resume_refusal` and `_dispatcher_owned_run`.

The heavy, unrelated import-time machinery of `kanban_db.py` and `kanban_db_dispatch.py` (yaml,
toolsets, subprocess helpers, the late circular-import block) is bypassed by compiling the *real*
helper definitions out of their pinned source with `ast` into lightweight modules: the bodies under
test are the exact shipped code, while the generator runs under any pinned test interpreter. All
other I/O leaves are patched with `unittest.mock`. No network, threads or real board files are used.

Run with the pinned test python:
  <test python> migration/gen_kanban_policy_fixtures.py
"""

from __future__ import annotations

import ast
import contextlib
import json
import logging
import re
import sys
import types
from contextlib import ExitStack
from pathlib import Path
from typing import Any, Optional
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))
NOW = 1_800_000_000
HOST = "host-a"

# Import the genuine top-level packages BEFORE any stubbing. Later `_module(...)` calls for
# these names reuse the real package, so pytest whole-suite collection never sees a stub
# shadowing `agent`/`gateway`/`psutil`.



# --------------------------------------------------------------------------- import stubs ------
_STUBS: dict[str, types.ModuleType] = {}


def _module(name: str, **attrs: Any) -> types.ModuleType:
    mod = types.ModuleType(name)
    for key, value in attrs.items():
        setattr(mod, key, value)
    sys.modules[name] = mod
    _STUBS[name] = mod
    return mod


class _PsutilError(Exception):
    pass


class _NoSuchProcess(_PsutilError):
    pass


class _Process:
    """A pid holder that never queries the host: all birth/probe reads are injected."""

    def __init__(self, pid: int) -> None:
        self.pid = pid

    def create_time(self) -> float:
        return 0.0


_module("psutil", Error=_PsutilError, NoSuchProcess=_NoSuchProcess, Process=_Process)

_module(
    "hermes_cli.kanban_workflow",
    DEFAULT_STATUSES=["ready", "running", "blocked", "completed"],
    DEFAULT_WORKFLOW=[],
    ARCHIVED="archived",
)
_module("toolsets", get_toolset_names=lambda: [])
_module("utils", unlink_files_older_than=lambda *a, **k: None)
_process_identity = _module("hermes_cli.process_identity", worker_birth=lambda proc: None)
_module("hermes_cli.quiet_single_query", KANBAN_WORKER_EXIT_TRAILER="")
_module("hermes_cli._startup_fast", project_root_str=lambda: "")
_module(
    "hermes_cli.kanban_db_connect",
    connect_closing=lambda **k: contextlib.nullcontext(),
)
_module(
    "hermes_cli.kanban_output",
    _err=lambda msg, rc=1: rc,
    _fmt_counts=lambda counts, empty="": empty,
    _json_out=lambda args, obj: False,
)

_gateway = _module("gateway")
_gateway_status = _module(
    "gateway.status",
    get_process_start_time=lambda pid: None,
    _start_times_agree=lambda current, recorded: current == recorded,
)
_gateway.status = _gateway_status
_module("gateway.session_context", get_session_env=lambda name, default="": default)

_agent = _module("agent")
_agent_i18n = _module("agent.i18n", t=lambda key, **kw: key)
_agent.i18n = _agent_i18n


def _compile_helpers(path: Path, names: set[str], extra_globals: dict[str, Any]) -> dict[str, Any]:
    """Compile the named top-level definitions from a pinned `.py` source into a namespace.

    The bodies are the real shipped helpers; only unrelated module-level imports are skipped, so a
    change to any helper is picked up by the freshness guard that re-runs this generator.
    """
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    wanted: list[ast.stmt] = []
    for node in tree.body:
        if isinstance(node, ast.FunctionDef) and node.name in names:
            wanted.append(node)
        elif isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id in names for target in node.targets
        ):
            wanted.append(node)
    module = ast.Module(body=wanted, type_ignores=[])
    ast.fix_missing_locations(module)
    namespace = dict(extra_globals)
    exec(compile(module, str(path), "exec"), namespace)  # noqa: S102 - pinned repo source
    missing = names - namespace.keys()
    assert not missing, f"{path.name}: helpers not found: {sorted(missing)}"
    return namespace


_kb_ns = _compile_helpers(
    _REPO / "hermes_cli" / "kanban_db.py",
    {"_BOARD_SLUG_RE", "_normalize_board_slug", "_to_epoch", "DEFAULT_BOARD",
     "DEFAULT_CLAIM_HEARTBEAT_MAX_STALE_SECONDS"},
    {"re": re, "Optional": Optional},
)
_kb = _module(
    "hermes_cli.kanban_db",
    _BOARD_SLUG_RE=_kb_ns["_BOARD_SLUG_RE"],
    _normalize_board_slug=_kb_ns["_normalize_board_slug"],
    _to_epoch=_kb_ns["_to_epoch"],
    DEFAULT_BOARD=_kb_ns["DEFAULT_BOARD"],
    DEFAULT_CLAIM_HEARTBEAT_MAX_STALE_SECONDS=_kb_ns["DEFAULT_CLAIM_HEARTBEAT_MAX_STALE_SECONDS"],
    board_exists=lambda slug: False,
    read_board_metadata=lambda slug: {},
    set_current_board=lambda slug: None,
    _host_prefix=lambda: f"{HOST}:",
    _pid_alive=lambda pid: False,
)

_kbd_ns = _compile_helpers(
    _REPO / "hermes_cli" / "kanban_db_dispatch.py",
    {"UNVERIFIED_WORKER_FINGERPRINT", "_pid_recycled", "_worker_alive"},
    {"Optional": Optional, "_kb": _kb, "_process_fingerprint": lambda pid: None},
)
_kbd = _module(
    "hermes_cli.kanban_db_dispatch",
    UNVERIFIED_WORKER_FINGERPRINT=_kbd_ns["UNVERIFIED_WORKER_FINGERPRINT"],
    _pid_recycled=_kbd_ns["_pid_recycled"],
    _worker_alive=_kbd_ns["_worker_alive"],
)

from hermes_cli import kanban_boards as _boards  # noqa: E402
from hermes_cli import kanban_owner_recovery as _kor  # noqa: E402
from hermes_cli import kanban_resume_guard as _krg  # noqa: E402

# The probe-error case intentionally makes the real guard log a traceback; keep the generator quiet.
logging.getLogger("hermes_cli.kanban_resume_guard").setLevel(logging.CRITICAL)

OUT = _REPO / "migration" / "fixtures" / "kanban_policy.json"
RESUME_MESSAGE = (
    "⛔ Session {session_id} is a Kanban worker transcript. Resuming it here would create a "
    "writer the Kanban board cannot observe or supervise — retry or unblock the card on the "
    "board instead, so the dispatcher owns the next run."
)

# Every Rust `KanbanFacts` field, with a neutral default. A case overrides only what it exercises.
BASE: dict[str, Any] = {
    "slug": None,
    "must_exist": True,
    "board_exists": False,
    "board_archived": False,
    "has_owner_receipt": False,
    "admission_status": None,
    "admission_outcome": None,
    "receipt_pid": None,
    "receipt_birth": None,
    "receipt_current_birth": None,
    "receipt_pid_alive": False,
    "worker_lost_reason": None,
    "has_worker_bound": False,
    "bound_pid": None,
    "bound_started_at": None,
    "bound_pid_alive": False,
    "bound_current_fingerprint": None,
    "bound_claim_lock": None,
    "claim_lock": None,
    "claim_expires": None,
    "worker_pid": None,
    "worker_started_at": None,
    "worker_pid_alive": False,
    "worker_current_fingerprint": None,
    "spawned_pid": None,
    "spawned_started_at": None,
    "spawned_pid_alive": False,
    "spawned_current_fingerprint": None,
    "last_heartbeat_at": None,
    "now": NOW,
    "claim_heartbeat_max_stale_s": 3600,
    "host_local_lock": False,
    "crash_sweep": False,
    "signalled": False,
    "worker_result_exit_code": None,
    "worker_result_pid": None,
    "worker_result_claim_lock": None,
    "session_id": "",
    "dispatcher_task_env": None,
    "probe_available": False,
    "probe_raises": False,
    "session_kanban_owned": None,
}


# --------------------------------------------------------------------------- fake seams ---------
class _Cursor:
    def __init__(self, facts: dict[str, Any], sql: str, params: Any) -> None:
        self._facts = facts
        self._sql = sql
        self._params = params

    def fetchone(self) -> Any:
        if "FROM tasks" in self._sql:
            f = self._facts
            return {
                "claim_lock": f["claim_lock"],
                "claim_expires": f["claim_expires"],
                "worker_pid": f["worker_pid"],
                "worker_started_at": f["worker_started_at"],
                "last_heartbeat_at": f["last_heartbeat_at"],
            }
        if "FROM task_events" in self._sql:
            kind = self._params[1] if len(self._params) > 1 else ""
            return {"payload": json.dumps(_event(self._facts, kind))}
        return None


class _Conn:
    def __init__(self, facts: dict[str, Any]) -> None:
        self._facts = facts

    def execute(self, sql: str, params: Any = ()) -> _Cursor:
        return _Cursor(self._facts, sql, params)


class _ResumeDb:
    """A store adaptor with (or without) the provenance classifier."""

    def __init__(self, facts: dict[str, Any]) -> None:
        if facts["probe_available"]:

            def is_kanban_owned_session(_sid: str) -> bool:
                if facts["probe_raises"]:
                    raise RuntimeError("database is locked")
                return facts["session_kanban_owned"]

            self.is_kanban_owned_session = is_kanban_owned_session  # type: ignore[attr-defined]


def _event(facts: dict[str, Any], kind: str) -> dict[str, Any]:
    if kind == "spawned" and facts["spawned_pid"]:
        return {"pid": facts["spawned_pid"], "started_at": facts["spawned_started_at"]}
    if kind == "worker_bound" and facts["has_worker_bound"]:
        return {
            "pid": facts["bound_pid"],
            "started_at": facts["bound_started_at"],
            "claim_lock": facts["bound_claim_lock"],
        }
    if kind == "worker_lost" and facts["worker_lost_reason"]:
        return {"reason": facts["worker_lost_reason"]}
    if kind == "worker_result" and (
        facts["worker_result_exit_code"] is not None
        or facts["worker_result_pid"] is not None
        or facts["worker_result_claim_lock"] is not None
    ):
        return {
            "exit_code": facts["worker_result_exit_code"],
            "pid": facts["worker_result_pid"],
            "claim_lock": facts["worker_result_claim_lock"],
        }
    return {}


def _receipt(facts: dict[str, Any]) -> dict[str, Any] | None:
    if not facts["has_owner_receipt"]:
        return None
    return {
        "db": "<injected-ledger>",
        "session_id": "sess-1",
        "request_id": "kanban:request-1",
        "pid": facts["receipt_pid"],
        "birth": facts["receipt_birth"],
    }


def _admission(facts: dict[str, Any]) -> tuple[str, Any] | None:
    if facts["admission_status"] is None:
        return None
    return facts["admission_status"], facts["admission_outcome"]


def _alive_of(facts: dict[str, Any], pid: Any) -> bool:
    if pid is None:
        return False
    for key, flag in (
        ("receipt_pid", "receipt_pid_alive"),
        ("worker_pid", "worker_pid_alive"),
        ("spawned_pid", "spawned_pid_alive"),
        ("bound_pid", "bound_pid_alive"),
    ):
        if facts[key] == pid:
            return facts[flag]
    return False


def _fingerprint_of(facts: dict[str, Any], pid: Any) -> Any:
    if pid is None:
        return None
    for key, flag in (
        ("worker_pid", "worker_current_fingerprint"),
        ("spawned_pid", "spawned_current_fingerprint"),
        ("bound_pid", "bound_current_fingerprint"),
    ):
        if facts[key] == pid:
            return facts[flag]
    return None


@contextlib.contextmanager
def _patches(facts: dict[str, Any], *, session_env: str, session_key: str):
    """Patch every I/O leaf of the three real decision families to injected facts."""
    with ExitStack() as stack:
        stack.enter_context(patch("time.time", return_value=facts["now"]))
        stack.enter_context(
            patch.object(_kb, "_host_prefix", return_value=f"{HOST}:")
        )
        stack.enter_context(
            patch.object(_kb, "_pid_alive", side_effect=lambda pid: _alive_of(facts, pid))
        )
        stack.enter_context(
            patch.object(
                _gateway_status,
                "get_process_start_time",
                side_effect=lambda pid: _fingerprint_of(facts, pid),
            )
        )
        stack.enter_context(
            patch.object(
                _gateway_status,
                "_start_times_agree",
                side_effect=lambda current, recorded: current == recorded,
            )
        )
        stack.enter_context(
            patch.object(
                _kor, "_owner_receipt", side_effect=lambda conn, tid: _receipt(facts)
            )
        )
        stack.enter_context(
            patch.object(_kor, "_admission_row", side_effect=lambda receipt: _admission(facts))
        )
        stack.enter_context(
            patch.object(
                _kor, "_latest_run_event", side_effect=lambda conn, tid, kind: _event(facts, kind)
            )
        )
        stack.enter_context(
            patch.object(
                _process_identity,
                "worker_birth",
                side_effect=lambda proc: facts["receipt_current_birth"],
            )
        )
        stack.enter_context(
            patch.object(
                sys.modules["gateway.session_context"],
                "get_session_env",
                side_effect=lambda name, default="": session_env if name == "HERMES_KANBAN_TASK" else default,
            )
        )
        stack.enter_context(
            patch.object(
                _agent_i18n,
                "t",
                side_effect=lambda key, **kw: (
                    RESUME_MESSAGE.format(**kw)
                    if key == "cli.resume.kanban_owned"
                    else key
                ),
            )
        )
        del session_key  # documented by the case name only
        yield


# --------------------------------------------------------------------------- case builders ------
def _facts(**overrides: Any) -> dict[str, Any]:
    facts = dict(BASE)
    facts.update(overrides)
    return facts


def _board_arg_case(
    name: str,
    *,
    slug: str | None,
    must_exist: bool = True,
    board_exists: bool = False,
    slug_verdict: str,
    arg_verdict: str,
    rc: int,
) -> dict[str, Any]:
    facts = _facts(slug=slug, must_exist=must_exist, board_exists=board_exists)
    with patch.object(_kb, "board_exists", side_effect=lambda s: board_exists):
        normed, actual_rc = _boards._board_slug_arg(
            types.SimpleNamespace(slug=slug), "case", must_exist=must_exist
        )
    assert actual_rc == rc, (name, actual_rc, rc)
    assert (normed is not None) == (arg_verdict == "use"), name
    return {
        "kind": "board_arg",
        "name": name,
        "facts": {k: facts[k] for k in BASE if k in ("slug", "must_exist", "board_exists")},
        "expected": {"verdict": arg_verdict, "rc": rc, "slug_verdict": slug_verdict},
    }


def _board_switch_case(
    name: str,
    *,
    slug: str,
    board_exists: bool,
    board_archived: bool,
    verdict: str,
    rc: int,
) -> dict[str, Any]:
    facts = _facts(slug=slug, must_exist=False, board_exists=board_exists, board_archived=board_archived)
    switched: list[str] = []
    with (
        patch.object(_kb, "board_exists", side_effect=lambda s: board_exists),
        patch.object(
            _kb, "read_board_metadata", side_effect=lambda s: {"archived": board_archived}
        ),
        patch.object(_kb, "set_current_board", side_effect=switched.append),
        patch("builtins.print", lambda *a, **k: None),
    ):
        actual_rc = _boards._cmd_boards_switch(types.SimpleNamespace(slug=slug))
    assert actual_rc == rc, (name, actual_rc, rc)
    assert bool(switched) == (verdict == "allowed"), name
    return {
        "kind": "board_switch",
        "name": name,
        "facts": {
            k: facts[k]
            for k in BASE
            if k in ("slug", "must_exist", "board_exists", "board_archived")
        },
        "expected": {"verdict": verdict, "rc": rc},
    }


def _reclaim_case(name: str, **overrides: Any) -> dict[str, Any]:
    facts = _facts(**overrides)
    conn = _Conn(facts)
    with _patches(facts, session_env="", session_key=name):
        paused = _kor.owner_reclaim_paused(conn, "t-1")
        bound_gone = _kor.bound_interpreter_gone(conn, "t-1")
        provably_over = _kor.owner_attempt_provably_over(conn, "t-1")
        blocked = _kor.owner_reclaim_blocked(conn, "t-1", crash_sweep=facts["crash_sweep"])
        blocked_after_kill = _kor.owner_reclaim_blocked_after_kill(
            conn, "t-1", signalled=facts["signalled"]
        )
        note = _kor.owner_attempt_note(conn, "t-1")
        error = _kor.reclaim_error(conn, "t-1", facts["claim_lock"] or "None")
        exit_code = _kor.managed_run_exit_code(
            conn, "t-1", facts["worker_pid"], facts["claim_lock"]
        )
    return {
        "kind": "reclaim",
        "name": name,
        "facts": facts,
        "expected": {
            "verdict": "blocked" if blocked else "allowed",
            "paused": paused,
            "bound_gone": bound_gone,
            "provably_over": provably_over,
            "blocked_after_kill": blocked_after_kill,
            "note": note,
            "error": error,
            "exit_code": exit_code,
        },
    }


def _resume_case(name: str, *, allow_reason: str | None, **overrides: Any) -> dict[str, Any]:
    facts = _facts(**overrides)
    message = None
    with _patches(
        facts,
        session_env=facts["dispatcher_task_env"] or "",
        session_key=name,
    ):
        message = _krg.kanban_resume_refusal(_ResumeDb(facts), facts["session_id"])
    verdict = "refuse" if message else "allow"
    assert (allow_reason is None) == (verdict == "refuse"), name
    return {
        "kind": "resume",
        "name": name,
        "facts": facts,
        "expected": {
            "verdict": verdict,
            "allow_reason": allow_reason or "",
            "message": message or "",
        },
    }


# --------------------------------------------------------------------------- cases --------------
def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # board (6): slug grammar + the two argument/switch decisions.
    cases.append(_board_arg_case(
        "board_arg_accepts_normalized_slug",
        slug="  My-Board_2 ", must_exist=True, board_exists=True,
        slug_verdict="valid", arg_verdict="use", rc=0,
    ))
    cases.append(_board_arg_case(
        "board_arg_empty_slug_required",
        slug="   ", must_exist=True, board_exists=False,
        slug_verdict="empty", arg_verdict="missing", rc=1,
    ))
    cases.append(_board_arg_case(
        "board_arg_empty_slug_optional",
        slug=None, must_exist=False, board_exists=False,
        slug_verdict="empty", arg_verdict="required", rc=2,
    ))
    cases.append(_board_arg_case(
        "board_arg_invalid_slug",
        slug="-bad", must_exist=False, board_exists=False,
        slug_verdict="invalid", arg_verdict="invalid", rc=2,
    ))
    cases.append(_board_switch_case(
        "board_switch_rejects_archived",
        slug="frozen", board_exists=True, board_archived=True, verdict="archived", rc=1,
    ))
    cases.append(_board_switch_case(
        "board_switch_accepts_live_board",
        slug="live", board_exists=True, board_archived=False, verdict="allowed", rc=0,
    ))

    # reclaim (13).
    cases.append(_reclaim_case(
        "reclaim_no_receipt_is_unambiguous",
    ))
    cases.append(_reclaim_case(
        "reclaim_queued_admission_pauses",
        has_owner_receipt=True, admission_status="queued", admission_outcome=None,
        claim_lock=f"{HOST}:9001", claim_expires=NOW - 1, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_unknown_admission_pauses",
        has_owner_receipt=True, admission_status="unknown", admission_outcome=None,
        claim_lock=f"{HOST}:9002", claim_expires=NOW - 1, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_terminal_completed_does_not_pause",
        has_owner_receipt=True, admission_status="terminal", admission_outcome="completed",
        claim_lock=f"{HOST}:9003", claim_expires=NOW - 1, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_terminal_interrupted_settled_is_over",
        has_owner_receipt=True, admission_status="terminal", admission_outcome="interrupted",
        claim_lock=f"{HOST}:9004", claim_expires=NOW - 1, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_recycled_owner_pauses",
        has_owner_receipt=True, admission_status="started", admission_outcome=None,
        receipt_pid=9005, receipt_birth=100.0, receipt_current_birth=200.0,
        receipt_pid_alive=True, claim_lock=f"{HOST}:9005", claim_expires=NOW - 1,
        host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_settled_dead_worker_is_provably_over",
        has_owner_receipt=True, admission_status="terminal", admission_outcome="interrupted",
        receipt_pid=9010, receipt_birth=100.0, receipt_current_birth=999.0,
        receipt_pid_alive=True, worker_pid=8010, worker_started_at="fp-8010",
        worker_pid_alive=False, claim_lock=f"{HOST}:9010", claim_expires=NOW - 7200,
        host_local_lock=True, worker_lost_reason="model gone",
        worker_result_exit_code=78, worker_result_pid=8010,
        worker_result_claim_lock=f"{HOST}:9010", bound_claim_lock=f"{HOST}:9010",
    ))
    cases.append(_reclaim_case(
        "reclaim_live_worker_still_blocks",
        has_owner_receipt=True, admission_status="terminal", admission_outcome="interrupted",
        worker_pid=8011, worker_started_at="fp-8011", worker_pid_alive=True,
        worker_current_fingerprint="fp-8011", claim_lock=f"{HOST}:9011",
        claim_expires=NOW - 7200, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_recycled_worker_still_blocks",
        has_owner_receipt=True, admission_status="queued", admission_outcome=None,
        receipt_pid=9012, receipt_birth=100.0, receipt_current_birth=100.0,
        receipt_pid_alive=True, worker_pid=8012, worker_started_at="fp-8012",
        worker_pid_alive=True, worker_current_fingerprint="other-fp",
        claim_lock=f"{HOST}:9012", claim_expires=NOW - 7200, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_fresh_heartbeat_still_blocks",
        has_owner_receipt=True, admission_status="queued", admission_outcome=None,
        receipt_pid=9013, receipt_birth=100.0, receipt_current_birth=100.0,
        receipt_pid_alive=True, worker_pid=8013, worker_started_at="fp-8013",
        worker_pid_alive=False, claim_lock=f"{HOST}:9013", claim_expires=NOW - 7200,
        last_heartbeat_at=NOW - 300, host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_live_claim_still_blocks",
        has_owner_receipt=True, admission_status="queued", admission_outcome=None,
        receipt_pid=9014, receipt_birth=100.0, receipt_current_birth=100.0,
        receipt_pid_alive=True, worker_pid=8014, worker_started_at="fp-8014",
        worker_pid_alive=False, claim_lock=f"{HOST}:9014", claim_expires=NOW + 3600,
        host_local_lock=True,
    ))
    cases.append(_reclaim_case(
        "reclaim_foreign_host_never_judged",
        has_owner_receipt=True, admission_status="terminal", admission_outcome="interrupted",
        worker_pid=8015, worker_started_at="fp-8015", worker_pid_alive=False,
        claim_lock="other-host:9015", claim_expires=NOW - 7200, host_local_lock=False,
    ))
    cases.append(_reclaim_case(
        "reclaim_bound_interpreter_belongs_to_crash_sweep",
        has_owner_receipt=True, admission_status="terminal", admission_outcome="interrupted",
        receipt_pid=9016, receipt_birth=100.0, receipt_current_birth=100.0,
        receipt_pid_alive=True, has_worker_bound=True, bound_pid=7016,
        bound_started_at="fp-7016", bound_pid_alive=False,
        worker_pid=8016, worker_started_at="fp-8016", worker_pid_alive=False,
        claim_lock=f"{HOST}:9016", claim_expires=NOW - 7200, host_local_lock=True,
        crash_sweep=True, signalled=False,
    ))

    # resume (6): every fail-open branch plus the strict refusal.
    cases.append(_resume_case(
        "resume_empty_session_is_not_applicable",
        allow_reason="no_session", session_id="", probe_available=False,
    ))
    cases.append(_resume_case(
        "resume_dispatcher_owned_run_is_exempt",
        allow_reason="dispatcher_owned", session_id="worker-1",
        dispatcher_task_env=" task-42 ", probe_available=True, session_kanban_owned=True,
    ))
    cases.append(_resume_case(
        "resume_store_without_classifier_fails_open",
        allow_reason="no_classifier", session_id="chat-1", probe_available=False,
    ))
    cases.append(_resume_case(
        "resume_probe_error_fails_open",
        allow_reason="probe_error", session_id="chat-2", probe_available=True,
        probe_raises=True,
    ))
    cases.append(_resume_case(
        "resume_non_true_answer_is_unclassified",
        allow_reason="not_kanban_owned", session_id="chat-3", probe_available=True,
        session_kanban_owned=1,
    ))
    cases.append(_resume_case(
        "resume_kanban_provenance_refuses",
        allow_reason=None, session_id="worker-9", probe_available=True,
        session_kanban_owned=True,
    ))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 25, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")
    print({kind: sum(c["kind"] == kind for c in cases) for kind in
           ("board_arg", "board_switch", "reclaim", "resume")})


if __name__ == "__main__":
    main()
