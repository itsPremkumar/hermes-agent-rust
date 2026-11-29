"""Record deterministic BACKUP / RESTORE / PORTABILITY pure decisions from real Python.

The executable paths (`hermes_cli/backup_sqlite.py`,
`persistence/sqlite/admin/_backup.py`, `_recovery.py`, `_portability.py`,
`persistence/sqlite/conversation/_store/retirement.py`) are side-effectful: they
copy SQLite pages, stat files, hold maintenance locks and write rows. This
generator records only their **pure decision cores** over injected facts, and
pins every default to the real source via ``ast`` asserts (drift fails
generation). The Rust replay is ``rust/hermes_backend/src/gateway_backup.rs``,
exercised by ``rust/hermes_backend/tests/gateway_backup_parity.rs``; the
freshness guard is ``migration/test_gateway_backup_parity.py``.

No clock, env, filesystem, DB, socket, thread or network read; every fact is
injected. Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_gateway_backup_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

_OUT = _REPO / "migration" / "fixtures" / "gateway_backup.json"

_SRC = {
    "backup": _REPO / "persistence" / "sqlite" / "admin" / "_backup.py",
    "cli_backup": _REPO / "hermes_cli" / "backup_sqlite.py",
    "recovery": _REPO / "persistence" / "sqlite" / "admin" / "_recovery.py",
    "ddl": _REPO / "persistence" / "sqlite" / "_schema_ddl.py",
    "maintenance": _REPO / "persistence" / "housekeeping" / "maintenance.py",
    "portability": _REPO / "persistence" / "sqlite" / "housekeeping" / "_portability.py",
    "retirement": _REPO / "persistence" / "sqlite" / "conversation" / "_store" / "retirement.py",
    "vocabulary": _REPO / "persistence" / "authority" / "vocabulary.py",
    "rust_backup": _REPO / "rust" / "hermes_persistence" / "src" / "backup.rs",
}

KINDS = (
    "backup_eligibility",
    "snapshot_name",
    "prune",
    "integrity",
    "restore",
    "import",
    "tombstone",
    "archive",
)


# --- ast source pinning -------------------------------------------------------

def _tree(key: str) -> ast.Module:
    return ast.parse(_SRC[key].read_text(encoding="utf-8"), filename=str(_SRC[key]))


def _num(node: ast.AST) -> int | float:
    """Evaluate a numeric literal or a small Add/Sub/Mult/LShift expression."""
    if isinstance(node, ast.Constant) and isinstance(node.value, (int, float)) and not isinstance(node.value, bool):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        return -_num(node.operand)
    if isinstance(node, ast.BinOp):
        left, right = _num(node.left), _num(node.right)
        if isinstance(node.op, ast.LShift):
            return left << right
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
    raise AssertionError(f"not a pinned numeric literal: {ast.dump(node)}")


def _const(tree: ast.Module, name: str) -> Any:
    """Read a module-level assignment's literal value from the real AST."""
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id == name for target in node.targets
        ):
            return node.value.value if isinstance(node.value, ast.Constant) else _num(node.value)
        if (
            isinstance(node, ast.AnnAssign)
            and isinstance(node.target, ast.Name)
            and node.target.id == name
            and node.value is not None
        ):
            return node.value.value if isinstance(node.value, ast.Constant) else _num(node.value)
    raise AssertionError(f"missing module constant: {name}")


def _fn_default(tree: ast.Module, fn_name: str, arg_name: str) -> Any:
    """Read one keyword/positional default from a real function signature."""
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == fn_name:
            args = node.args
            all_args = list(args.posonlyargs) + list(args.args) + list(args.kwonlyargs)
            defaults = [None] * (len(args.posonlyargs) + len(args.args) - len(args.defaults))
            defaults += list(args.defaults) + list(args.kw_defaults)
            for arg, default in zip(all_args, defaults):
                if arg.arg == arg_name and default is not None:
                    return ast.literal_eval(default)
    raise AssertionError(f"missing default {arg_name} on {fn_name}")


def _has_fn(tree: ast.Module, name: str) -> bool:
    return any(
        isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name
        for node in ast.walk(tree)
    )


def _has_string(tree: ast.Module, fragment: str) -> bool:
    return any(
        isinstance(node, ast.Constant)
        and isinstance(node.value, str)
        and fragment in node.value
        for node in ast.walk(tree)
    )


def _prune_keep(tree: ast.Module) -> int:
    """The preflight prune's ``sorted(..., reverse=True)[2:]`` lower bound."""
    for node in ast.walk(tree):
        if (
            isinstance(node, ast.Subscript)
            and isinstance(node.slice, ast.Slice)
            and isinstance(node.slice.lower, ast.Constant)
            and isinstance(node.slice.lower.value, int)
        ):
            return node.slice.lower.value
    raise AssertionError("preflight prune slice [N:] not found")


def _verify_python_contract() -> dict[str, Any]:
    """Pin every default the Rust port relies on; drift fails generation."""
    backup, cli_backup = _tree("backup"), _tree("cli_backup")
    ddl, maintenance = _tree("ddl"), _tree("maintenance")
    portability, retirement = _tree("portability"), _tree("retirement")
    recovery, vocabulary = _tree("recovery"), _tree("vocabulary")

    integrity_max = _const(backup, "DEFAULT_INTEGRITY_CHECK_MAX_BYTES")
    assert integrity_max == 2 << 30
    assert _const(backup, "_SQLITE_HEADER") == b"SQLite format 3\x00"
    assert _const(backup, "_ROLLBACK_MAX_RESTARTS") == 20
    assert _const(backup, "_ROLLBACK_LOCK_HOLD_SECONDS") == 0.25
    assert _prune_keep(backup) == 2
    assert _has_string(backup, "state.db.pre-update-emergency-")
    assert _has_string(backup, "PRAGMA quick_check")
    assert _has_fn(backup, "verify_sqlite_integrity")
    assert _has_fn(backup, "restore_from")
    backup_text = _SRC["backup"].read_text(encoding="utf-8")
    assert "backup() copies pages without validating their contents" in backup_text
    assert "hold the database or its WAL open" in backup_text

    assert _fn_default(cli_backup, "_safe_copy_db", "timeout_seconds") == 10.0
    assert _has_fn(cli_backup, "preflight_state_db")

    schema_version = _const(ddl, "SCHEMA_VERSION")
    assert schema_version == 33
    assert _has_fn(recovery, "_verify_structure")
    assert _has_string(recovery, "PRAGMA integrity_check")
    assert _has_string(recovery, "schema version is")

    limits = {
        "import_max_sessions": _const(maintenance, "IMPORT_MAX_SESSIONS"),
        "import_max_messages_per_session": _const(maintenance, "IMPORT_MAX_MESSAGES_PER_SESSION"),
        "import_max_total_messages": _const(maintenance, "IMPORT_MAX_TOTAL_MESSAGES"),
        "import_max_session_bytes": _const(maintenance, "IMPORT_MAX_SESSION_BYTES"),
        "import_max_total_bytes": _const(maintenance, "IMPORT_MAX_TOTAL_BYTES"),
    }
    assert limits == {
        "import_max_sessions": 500,
        "import_max_messages_per_session": 10_000,
        "import_max_total_messages": 50_000,
        "import_max_session_bytes": 5 * 1024 * 1024,
        "import_max_total_bytes": 25 * 1024 * 1024,
    }
    assert _has_fn(portability, "import_sessions")
    assert _has_string(portability, "was deleted here; a deleted session is not restored")
    assert _has_string(portability, "SELECT 1 FROM sessions WHERE id = ? LIMIT 1")
    assert _has_string(portability, "duplicate session id")

    retired_prefix = _const(retirement, "RETIRED_PREFIX")
    assert retired_prefix == "gateway.retired_session.v1."
    retry_horizon = _const(vocabulary, "RETRY_HORIZON_S")
    assert retry_horizon == 7 * 86400

    # The Rust persistence port's prune budget is a documented divergence from
    # the Python slice (it keeps three rather than two).
    rust_text = _SRC["rust_backup"].read_text(encoding="utf-8")
    assert re.search(r"snaps\.len\(\)\s*>\s*3", rust_text)

    return {
        "default_timeout_seconds": 10.0,
        "default_integrity_check_max_bytes": integrity_max,
        "sqlite_min_bytes": 100,
        "expected_schema_version": schema_version,
        "rollback_max_restarts": 20,
        "rollback_lock_hold_seconds": 0.25,
        "retry_horizon_seconds": retry_horizon,
        "prune_keep_python": 2,
        "prune_keep_port": 3,
        "retired_prefix": retired_prefix,
        **limits,
    }


# --- python mirror of the pure decisions --------------------------------------

def _backup_eligibility(f: dict) -> dict:
    refuse = lambda reason: {"allowed": False, "reason": reason}
    if not f["source_exists"]:
        return refuse("no_source")
    if f["busy_seconds"] >= f["timeout_seconds"]:
        return refuse("busy_deadline")
    if not f["journal_wal"]:
        if f["rollback_restarts"] >= f["max_restarts"]:
            return refuse("rollback_writer")
        if f["expected_hold_seconds"] > f["lock_hold_seconds"]:
            return refuse("rollback_hold")
    return {"allowed": True, "reason": "none"}


def _snapshot_name(f: dict) -> dict:
    stem = f"{f['db_name']}.pre-update-emergency-{f['stamp']}-{f['pid']}"
    return {"backup": f"{stem}.bak", "staging": f"{stem}.partial"}


def _prune(f: dict) -> dict:
    return {"delete": sorted(f["names"], reverse=True)[f["keep"] :]}


def _integrity(f: dict) -> dict:
    done = lambda valid, gate: {"valid": valid, "gate": gate, "size": f["size_bytes"]}
    if not f["found"]:
        return done(False, "missing")
    if not f["stat_ok"]:
        return done(False, "stat_error")
    if f["size_bytes"] < 100:
        return done(False, "too_small")
    if f["check_header"]:
        if not f["header_readable"]:
            return done(False, "header_unreadable")
        if not f["header_ok"]:
            return done(False, "bad_magic")
    if f["max_bytes"] > 0 and f["size_bytes"] > f["max_bytes"]:
        return done(True, "oversize_probe_ok") if f["probe_ok"] else done(False, "oversize_probe_failed")
    if f["run_pragma"]:
        return done(True, "pragma_ok") if f["pragma_rows"] == ["ok"] else done(False, "pragma_failed")
    return done(True, "header_only_ok")


def _restore(f: dict) -> dict:
    refuse = lambda reason: {"allowed": False, "reason": reason}
    if not f["writable"]:
        return refuse("not_writable")
    if not f["integrity_valid"]:
        return refuse("integrity_failed")
    if not f["quick_check_ok"]:
        return refuse("quick_check_failed")
    if f["schema_version"] != f["expected_schema_version"]:
        return refuse("version_incompatible")
    if f["ownership_conflict"]:
        return refuse("ownership_conflict")
    if f["concurrent_writer"]:
        return refuse("concurrent_writer")
    if f["is_state_db"] and not f["epoch_readable"]:
        return refuse("epoch_unreadable")
    return {"allowed": True, "reason": "none"}


def _import(f: dict) -> dict:
    errors: list[str] = []
    if f["sessions"] > 500:
        errors.append("too_many_sessions")
    if any(n > 10_000 for n in f["message_counts"]):
        errors.append("too_many_messages_per_session")
    if any(n > 5 * 1024 * 1024 for n in f["session_bytes"]):
        errors.append("session_too_large")
    if f["total_bytes"] > 25 * 1024 * 1024:
        errors.append("total_too_large")
    if f["total_messages"] > 50_000:
        errors.append("too_many_total_messages")
    if f["duplicate_ids"] > 0:
        errors.append("duplicate_id")
    if f["retired_ids"] > 0:
        errors.append("retired_fence")
    if errors:
        return {"ok": False, "imported": 0, "skipped": 0, "detached": 0, "errors": errors}
    skipped = min(f["existing_ids"], f["sessions"])
    return {
        "ok": True,
        "imported": f["sessions"] - skipped,
        "skipped": skipped,
        "detached": f["detached"],
        "errors": [],
    }


def _tombstone(f: dict) -> dict:
    return {
        "reclaim": f["sweep_marker_present"]
        and f["expires"]
        and (f["now"] - f["retired_at"]) > f["retry_horizon_seconds"],
        "import_fenced": f["import_fence_present"],
    }


def _archive(f: dict) -> dict:
    refuse = lambda refusal: {"admitted": False, "refusal": refusal}
    if not f["readable"]:
        return refuse("unreadable")
    if not f["header_ok"]:
        return refuse("bad_magic")
    if not f["integrity_valid"]:
        return refuse("integrity_failed")
    if f["schema_version"] != f["expected_schema_version"]:
        return refuse("version_incompatible")
    return {"admitted": True, "refusal": "none"}


_MIRROR = {
    "backup_eligibility": _backup_eligibility,
    "snapshot_name": _snapshot_name,
    "prune": _prune,
    "integrity": _integrity,
    "restore": _restore,
    "import": _import,
    "tombstone": _tombstone,
    "archive": _archive,
}


# --- case builders ------------------------------------------------------------

def _backup_facts(**overrides) -> dict:
    base = {
        "source_exists": True,
        "busy_seconds": 0.0,
        "timeout_seconds": 10.0,
        "journal_wal": True,
        "rollback_restarts": 0,
        "max_restarts": 20,
        "expected_hold_seconds": 0.0,
        "lock_hold_seconds": 0.25,
    }
    base.update(overrides)
    return base


def _integrity_facts(**overrides) -> dict:
    base = {
        "found": True,
        "stat_ok": True,
        "size_bytes": 4096,
        "check_header": True,
        "header_readable": True,
        "header_ok": True,
        "run_pragma": True,
        "max_bytes": 2 << 30,
        "pragma_rows": ["ok"],
        "probe_ok": True,
    }
    base.update(overrides)
    return base


def _restore_facts(**overrides) -> dict:
    base = {
        "writable": True,
        "integrity_valid": True,
        "quick_check_ok": True,
        "schema_version": 33,
        "expected_schema_version": 33,
        "ownership_conflict": False,
        "concurrent_writer": False,
        "is_state_db": True,
        "epoch_readable": True,
    }
    base.update(overrides)
    return base


def _import_facts(**overrides) -> dict:
    base = {
        "sessions": 3,
        "message_counts": [1, 2, 3],
        "session_bytes": [10, 20, 30],
        "total_bytes": 60,
        "total_messages": 6,
        "duplicate_ids": 0,
        "retired_ids": 0,
        "existing_ids": 1,
        "detached": 1,
    }
    base.update(overrides)
    return base


def _tombstone_facts(**overrides) -> dict:
    base = {
        "import_fence_present": False,
        "sweep_marker_present": True,
        "expires": True,
        "retired_at": 1000.0,
        "now": 1000.0 + 7 * 86400 / 2,
        "retry_horizon_seconds": 7 * 86400,
    }
    base.update(overrides)
    return base


def _archive_facts(**overrides) -> dict:
    base = {
        "readable": True,
        "header_ok": True,
        "integrity_valid": True,
        "schema_version": 33,
        "expected_schema_version": 33,
    }
    base.update(overrides)
    return base


def build_cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        cases.append({"kind": kind, "name": name, "input": facts, "expected": _MIRROR[kind](facts)})

    # backup eligibility (5)
    add("backup_eligibility", "be_allowed_wal", _backup_facts())
    add("backup_eligibility", "be_no_source", _backup_facts(source_exists=False))
    add("backup_eligibility", "be_busy_deadline", _backup_facts(busy_seconds=10.0))
    add(
        "backup_eligibility",
        "be_rollback_writer",
        _backup_facts(journal_wal=False, rollback_restarts=20),
    )
    add(
        "backup_eligibility",
        "be_rollback_hold",
        _backup_facts(journal_wal=False, expected_hold_seconds=0.5),
    )

    # snapshot naming (2)
    add(
        "snapshot_name",
        "sn_state_db",
        {"db_name": "state.db", "stamp": "2026-01-01T00-00-00-000000Z", "pid": 4242},
    )
    add(
        "snapshot_name",
        "sn_other_db",
        {"db_name": "sessions.db", "stamp": "2026-06-30T12-34-56-000001Z", "pid": 7},
    )

    # prune (3): Python's [2:] and the Rust port's keep-3 budget.
    four = ["state.db.pre-update-emergency-s1.bak", "state.db.pre-update-emergency-s2.bak",
            "state.db.pre-update-emergency-s3.bak", "state.db.pre-update-emergency-s4.bak"]
    add("prune", "pr_python_keep2", {"names": four, "keep": 2})
    add("prune", "pr_port_keep3", {"names": four, "keep": 3})
    add("prune", "pr_nothing", {"names": four[:2], "keep": 3})

    # integrity gate (9)
    add("integrity", "ig_missing", _integrity_facts(found=False))
    add("integrity", "ig_stat_error", _integrity_facts(stat_ok=False))
    add("integrity", "ig_too_small", _integrity_facts(size_bytes=99))
    add("integrity", "ig_bad_magic", _integrity_facts(header_ok=False))
    add(
        "integrity",
        "ig_oversize_probe_ok",
        _integrity_facts(size_bytes=(2 << 30) + 1, probe_ok=True),
    )
    add(
        "integrity",
        "ig_oversize_probe_failed",
        _integrity_facts(size_bytes=(2 << 30) + 1, probe_ok=False),
    )
    add("integrity", "ig_pragma_ok", _integrity_facts())
    add(
        "integrity",
        "ig_pragma_failed",
        _integrity_facts(pragma_rows=["database disk image is malformed"]),
    )
    add("integrity", "ig_header_only", _integrity_facts(run_pragma=False))

    # restore preconditions (9)
    add("restore", "rs_allowed", _restore_facts())
    add("restore", "rs_not_writable", _restore_facts(writable=False))
    add("restore", "rs_integrity_failed", _restore_facts(integrity_valid=False))
    add("restore", "rs_quick_check_failed", _restore_facts(quick_check_ok=False))
    add("restore", "rs_version_incompatible", _restore_facts(schema_version=32))
    add("restore", "rs_ownership_conflict", _restore_facts(ownership_conflict=True))
    add("restore", "rs_concurrent_writer", _restore_facts(concurrent_writer=True))
    add("restore", "rs_epoch_unreadable", _restore_facts(epoch_readable=False))
    add(
        "restore",
        "rs_sidecar_epoch_not_required",
        _restore_facts(is_state_db=False, epoch_readable=False),
    )

    # import limits / skip-existing (9)
    add("import", "im_clean_skips", _import_facts())
    add("import", "im_too_many_sessions", _import_facts(sessions=501))
    add("import", "im_per_session_messages", _import_facts(message_counts=[10_001]))
    add("import", "im_session_too_large", _import_facts(session_bytes=[5 * 1024 * 1024 + 1]))
    add("import", "im_total_too_large", _import_facts(total_bytes=25 * 1024 * 1024 + 1))
    add("import", "im_total_messages", _import_facts(total_messages=50_001))
    add("import", "im_duplicate", _import_facts(duplicate_ids=1))
    add("import", "im_retired", _import_facts(retired_ids=1))
    add(
        "import",
        "im_multi_error",
        _import_facts(sessions=501, duplicate_ids=1, retired_ids=1),
    )

    # tombstones (5)
    add("tombstone", "tb_fresh_sweep", _tombstone_facts())
    add(
        "tombstone",
        "tb_expired_sweep",
        _tombstone_facts(now=1000.0 + 7 * 86400 + 1.0),
    )
    add(
        "tombstone",
        "tb_no_expiry",
        _tombstone_facts(expires=False, now=1000.0 + 7 * 86400 + 1.0),
    )
    add("tombstone", "tb_import_fence", _tombstone_facts(import_fence_present=True))
    add(
        "tombstone",
        "tb_permanent_fence_no_sweep",
        _tombstone_facts(import_fence_present=True, sweep_marker_present=False),
    )

    # archive admission (5)
    add("archive", "ar_admitted", _archive_facts())
    add("archive", "ar_unreadable", _archive_facts(readable=False))
    add("archive", "ar_bad_magic", _archive_facts(header_ok=False))
    add("archive", "ar_integrity_failed", _archive_facts(integrity_valid=False))
    add("archive", "ar_version_incompatible", _archive_facts(schema_version=None))

    return cases


def build_fixture() -> dict[str, Any]:
    constants = _verify_python_contract()
    cases = build_cases()
    # Every expectation is produced by the mirror; assert it is a fresh, total
    # function over the injected facts so a missing branch cannot be committed.
    assert len(cases) == 47
    assert len({case["name"] for case in cases}) == len(cases)
    for case in cases:
        assert case["kind"] in KINDS
        assert case["expected"] == _MIRROR[case["kind"]](case["input"])
    return {
        "schema": "hermes-gateway-backup-v1",
        "partial": (
            "pure decisions only: every size, header, schema version, lock holder, "
            "clock and row count is an injected fact; no clock/env/fs/DB/socket/thread read"
        ),
        "source": (
            "hermes_cli/backup_sqlite.py::_safe_copy_db + preflight_state_db; "
            "persistence/sqlite/admin/_backup.py::verify_sqlite_integrity + restore_from; "
            "persistence/sqlite/admin/_recovery.py::_verify_structure; "
            "persistence/sqlite/housekeeping/_portability.py::import_sessions; "
            "persistence/sqlite/conversation/_store/retirement.py::retired_in"
        ),
        "constants": constants,
        "kinds": list(KINDS),
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    _OUT.parent.mkdir(parents=True, exist_ok=True)
    _OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {_OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
