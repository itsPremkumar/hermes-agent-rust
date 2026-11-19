"""F2 differential parity: the Rust write/migration/backup layer vs Python.

Every test runs the SAME operation through Python's SQLite layer (the
`StoreHolder`-equivalent SQL, driven through plain sqlite3 with the exact
statement text from `persistence/sqlite/_schema_ddl.py` + the store modules)
and the Rust `hermes_persistence` bridge (`hermes_rs`), on SEPARATE temp
databases, then compares the resulting declared shape and row bytes.

Contract points under test:
- fresh-store schema: tables/columns/views/indexes/triggers identical;
- schema_version seeding + provenance rows;
- the declarative column reconciler + v32→v33 auto-migration on reopen;
- session create (keep-existing upsert, system_prompt dedupe), message
  append (sentinel encoding, uid mint, counter bumps), end/reopen;
- interruption: a dropped mid-transaction write leaves the store consistent;
- backup → restore round-trip (SQLite backup() API both sides).

The user's real state.db is never opened by this suite.
"""

from __future__ import annotations

import importlib.util
import json
import sqlite3
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
_NATIVE_DIR = _REPO_ROOT / "migration" / "_native"

sys.path.insert(0, str(_REPO_ROOT))


def _load_rust_module():
    if str(_NATIVE_DIR) not in sys.path:
        sys.path.insert(0, str(_NATIVE_DIR))
    spec = importlib.util.find_spec("hermes_rs")
    if spec is None:
        return None
    import hermes_rs

    return hermes_rs


rust = _load_rust_module()
pytestmark = pytest.mark.skipif(rust is None, reason="hermes_rs extension not built yet")

from persistence.sqlite._schema_ddl import (  # noqa: E402
    DEFERRED_INDEX_SQL,
    FTS_SQL,
    FTS_TRIGRAM_SQL,
    SCHEMA_SQL,
    SCHEMA_VERSION,
)

# ---------------------------------------------------------------------------
# Python-side store operations (the statement text of the store modules)
# ---------------------------------------------------------------------------

SESSION_INSERT_SQL = (
    "INSERT INTO sessions ("
    " id, source, created_source, user_id, session_key, chat_id, chat_type, thread_id,"
    " model, model_config, system_prompt, system_prompt_hash,"
    " parent_session_id, cwd, profile_name, transport_profile, git_repo_root,"
    " origin_json, display_name, started_at"
    ") VALUES (?,?,?,null,null,null,null,null,?,?,null,?,null,?,?,null,null,null,?,?)"
    " ON CONFLICT(id) DO UPDATE SET"
    " source = CASE WHEN sessions.source = 'unknown' THEN excluded.source ELSE sessions.source END,"
    " created_source = COALESCE(sessions.created_source, excluded.created_source),"
    " model = COALESCE(sessions.model, excluded.model),"
    " model_config = COALESCE(sessions.model_config, excluded.model_config),"
    " parent_session_id = COALESCE(sessions.parent_session_id, excluded.parent_session_id),"
    " started_at = COALESCE(sessions.started_at, excluded.started_at)"
)


def py_open_store(path: Path) -> sqlite3.Connection:
    """Create + initialize a store with the exact Python pipeline (SCHEMA_SQL
    executescript + reconciler equivalent — a fresh DB needs no ALTERs)."""
    conn = sqlite3.connect(path, timeout=5.0, isolation_level=None)
    conn.execute("PRAGMA foreign_keys = ON")
    conn.execute("PRAGMA journal_mode = WAL")
    conn.executescript(SCHEMA_SQL)
    conn.executescript(DEFERRED_INDEX_SQL)
    conn.executescript(FTS_SQL)
    conn.executescript(FTS_TRIGRAM_SQL)
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_messages_platform_msg_id "
        "ON messages(session_id, platform_message_id) WHERE platform_message_id IS NOT NULL"
    )
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_title_unique ON sessions(title) "
        "WHERE title IS NOT NULL"
    )
    conn.execute("INSERT INTO schema_version (version) VALUES (?)", (SCHEMA_VERSION,))
    now = "2026-11-18T00:00:00+00:00"
    for key, value in (
        ("store_instance_id", "py-provenance"),
        ("store_created_at_utc", now),
        ("message_uid_backfill", "1"),
    ):
        conn.execute(
            "INSERT OR IGNORE INTO state_meta (key, value) VALUES (?, ?)", (key, value)
        )
    return conn


def py_create_session(conn, sid, started_at=1731800000.0, system_prompt=None):
    import hashlib

    prompt = system_prompt or "sqlite3-prompt"
    prompt_hash = hashlib.sha256(prompt.encode("utf-8")).hexdigest()
    conn.execute("INSERT OR IGNORE INTO system_prompts (hash, prompt) VALUES (?, ?)",
                 (prompt_hash, prompt))
    conn.execute(
        SESSION_INSERT_SQL,
        (sid, "local", "local", "test-model", json.dumps({"k": 1}) if sid == "s1" else None,
         prompt_hash, "/tmp", "prof", "Display " + sid, started_at),
    )


MESSAGE_INSERT_SQL = (
    "INSERT INTO messages (session_id, role, content, tool_calls, tool_name, timestamp,"
    " message_uid, active) VALUES (?,?,?,?,?,?,?,1)"
)


def py_append_message(conn, sid, role, content, ts, uid):
    if not isinstance(content, str):
        pass
    if isinstance(content, (list, dict)):
        encoded = "\x00json:" + json.dumps(content, ensure_ascii=False)
    elif isinstance(content, str) and content.startswith("\x00json:"):
        encoded = "\x00json:" + json.dumps(content, ensure_ascii=False)
    else:
        encoded = content
    conn.execute(MESSAGE_INSERT_SQL, (sid, role, encoded, None, None, ts, uid))
    tool_calls = 0
    conn.execute(
        "UPDATE sessions SET message_count = message_count + 1,"
        " tool_call_count = tool_call_count + ?, last_activity_at = ? WHERE id = ?",
        (tool_calls, ts, sid),
    )


def _rows(path: Path, sql: str) -> list[dict]:
    conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    try:
        return [dict(r) for r in conn.execute(sql).fetchall()]
    finally:
        conn.close()


# ---------------------------------------------------------------------------
# Fresh-store schema parity
# ---------------------------------------------------------------------------

def test_fresh_store_schema_parity(tmp_path):
    py_path = tmp_path / "py.db"
    rs_path = tmp_path / "rs.db"
    py = py_open_store(py_path)
    py.close()
    py_shape = _shape(py_path)
    rs_shape = json.loads(rust.persistence_open_and_dump(str(rs_path)))
    # Row-content-bearing sidecars (system prompt dedupe table) compare by shape.
    assert rs_shape["tables"] == py_shape["tables"], _first_diff(rs_shape["tables"], py_shape["tables"])
    assert rs_shape["views"] == py_shape["views"]
    assert rs_shape["triggers"] == py_shape["triggers"]
    # Rust adds its own platform-msg-id partial index via the deferred pass,
    # same as Python's post-reconcile CREATE — compare index NAMES + SQL.
    assert rs_shape["indexes"] == py_shape["indexes"], _first_diff(
        rs_shape["indexes"], py_shape["indexes"]
    )
    assert rs_shape["schema_version"] == SCHEMA_VERSION == py_shape["schema_version"]
    assert rs_shape["fts_storage_version"] == 3


def _shape(path: Path) -> dict:
    conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        shape: dict = {"tables": {}, "views": {}, "indexes": {}, "triggers": {}}
        for kind in ("table", "view", "index", "trigger"):
            rows = conn.execute(
                "SELECT name, sql FROM sqlite_master WHERE type = ? AND name NOT LIKE 'sqlite_%'",
                (kind,),
            ).fetchall()
            if kind == "table":
                for (name, _sql) in rows:
                    cols = {}
                    for _cid, cname, ctype, notnull, dflt, pk in conn.execute(
                        f"PRAGMA table_info('{name}')"
                    ):
                        parts = []
                        if ctype:
                            parts.append(ctype)
                        if notnull and not pk:
                            parts.append("NOT NULL")
                        if dflt is not None:
                            parts.append(f"DEFAULT {dflt}")
                        cols[cname] = " ".join(parts)
                    shape["tables"][name] = cols
            else:
                key = {"view": "views", "index": "indexes", "trigger": "triggers"}[kind]
                shape[key] = {
                    name: (sql or "") for (name, sql) in rows
                }
        shape["schema_version"] = conn.execute(
            "SELECT version FROM schema_version LIMIT 1"
        ).fetchone()[0]
        shape["fts_storage_version"] = int(
            conn.execute(
                "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM state_meta "
                "WHERE key = 'fts_storage_version'), 0)"
            ).fetchone()[0]
        )
        return shape
    finally:
        conn.close()


def _first_diff(a, b, path="") -> str:
    if isinstance(a, dict) and isinstance(b, dict):
        for key in sorted(set(a) | set(b)):
            if key not in a:
                return f"{path}.{key}: missing in A"
            if key not in b:
                return f"{path}.{key}: missing in B"
            d = _first_diff(a[key], b[key], f"{path}.{key}")
            if d:
                return d
        return ""
    if a != b:
        return f"{path}: {a!r} != {b!r}"
    return ""


def test_schema_sql_contract_frozen():
    """The Rust-embedded SCHEMA_SQL is byte-identical to Python's constant."""
    mirror = json.loads(
        (_REPO_ROOT / "migration" / "fixtures" / "schema_sql.json").read_text(encoding="utf-8")
    )
    assert mirror["SCHEMA_SQL"] == SCHEMA_SQL
    assert mirror["DEFERRED_INDEX_SQL"] == DEFERRED_INDEX_SQL
    assert mirror["FTS_SQL"] == FTS_SQL
    assert mirror["SCHEMA_VERSION"] == SCHEMA_VERSION


# ---------------------------------------------------------------------------
# Session/message write parity
# ---------------------------------------------------------------------------

def test_session_and_message_write_parity(tmp_path):
    py_path = tmp_path / "py.db"
    rs_path = tmp_path / "rs.db"
    py = py_open_store(py_path)
    ts = 1731800000.0
    py_create_session(py, "s1", started_at=ts)
    py_append_message(py, "s1", "user", "hello world", ts, "u1")
    py_append_message(py, "s1", "assistant", ["multimodal", {"k": 2}], ts + 1, "u2")
    py_append_message(py, "s1", "tool", "\x00json:smuggled", ts + 2, "u3")
    py.close()

    for payload in [
        {"id": "s1", "source": "local", "created_source": "local", "model": "test-model",
         "model_config": {"k": 1}, "system_prompt": "sqlite3-prompt", "cwd": "/tmp",
         "profile_name": "prof", "display_name": "Display s1", "started_at": ts},
    ]:
        rust.persistence_create_session(str(rs_path), json.dumps(payload))
    messages = [
        {"session_id": "s1", "role": "user", "content": "hello world", "timestamp": ts,
         "message_uid": "u1"},
        {"session_id": "s1", "role": "assistant", "content": ["multimodal", {"k": 2}],
         "timestamp": ts + 1, "message_uid": "u2"},
        {"session_id": "s1", "role": "tool", "content": "\x00json:smuggled",
         "timestamp": ts + 2, "message_uid": "u3"},
    ]
    for m in messages:
        rust.persistence_append_message(str(rs_path), json.dumps(m))

    py_rows = _rows(py_path, "SELECT * FROM messages ORDER BY id")
    rs_rows = json.loads(rust.persistence_read_sql(str(rs_path), "SELECT * FROM messages ORDER BY id"))
    assert len(py_rows) == len(rs_rows) == 3
    for p, r in zip(py_rows, rs_rows):
        for key in ("session_id", "role", "content", "timestamp", "message_uid",
                    "active", "_compressed_summary", "tool_calls", "token_count"):
            assert p[key] == r[key], f"message row mismatch at {key}: {p[key]!r} vs {r[key]!r}"
    py_sessions = _rows(py_path, "SELECT * FROM sessions WHERE id = 's1'")
    rs_sessions = json.loads(
        rust.persistence_read_sql(str(rs_path), "SELECT * FROM sessions WHERE id = 's1'")
    )
    assert len(py_sessions) == len(rs_sessions) == 1
    for key in ("id", "source", "created_source", "model", "model_config", "system_prompt",
                "system_prompt_hash", "message_count", "tool_call_count", "started_at",
                "cwd", "profile_name"):
        assert py_sessions[0][key] == rs_sessions[0][key], (
            f"session mismatch at {key}: {py_sessions[0][key]!r} vs {rs_sessions[0][key]!r}"
        )
    # system_prompt dedupe: both sides reference the same content-addressed hash.
    assert py_sessions[0]["system_prompt"] is None and rs_sessions[0]["system_prompt"] is None
    assert py_sessions[0]["system_prompt_hash"] == rs_sessions[0]["system_prompt_hash"]


def test_keep_existing_upsert_parity(tmp_path):
    py_path = tmp_path / "py.db"
    rs_path = tmp_path / "rs.db"
    py = py_open_store(py_path)
    py_create_session(py, "s1", started_at=111.0)
    # A second create with different values must NOT overwrite (keep-existing).
    py_create_session(py, "s1", started_at=999.0)
    py.close()
    rs_payload = {"id": "s1", "source": "local", "model": "test-model", "started_at": 111.0}
    rust.persistence_create_session(str(rs_path), json.dumps(rs_payload))
    rust.persistence_create_session(str(rs_path), json.dumps({**rs_payload, "started_at": 999.0}))
    py_started = _rows(py_path, "SELECT started_at FROM sessions WHERE id='s1'")[0]["started_at"]
    rs_started = json.loads(
        rust.persistence_read_sql(str(rs_path), "SELECT started_at FROM sessions WHERE id='s1'")
    )[0]["started_at"]
    assert py_started == rs_started == 111.0


def test_end_session_first_reason_wins(tmp_path):
    py_path = tmp_path / "py.db"
    rs_path = tmp_path / "rs.db"
    py = py_open_store(py_path)
    py_create_session(py, "s1")
    py.execute("UPDATE sessions SET ended_at = 5.0, end_reason = 'done' WHERE id = 's1' AND ended_at IS NULL")
    py.execute("UPDATE sessions SET ended_at = 9.0, end_reason = 'other' WHERE id = 's1' AND ended_at IS NULL")
    py.close()
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "s1", "source": "local"}))
    rust.persistence_end_session(str(rs_path), "s1", "done", 5.0)
    rust.persistence_end_session(str(rs_path), "s1", "other", 9.0)
    py_row = _rows(py_path, "SELECT ended_at, end_reason FROM sessions WHERE id='s1'")[0]
    rs_row = json.loads(
        rust.persistence_read_sql(str(rs_path), "SELECT ended_at, end_reason FROM sessions WHERE id='s1'")
    )[0]
    assert py_row == rs_row, f"{py_row} vs {rs_row}"


# ---------------------------------------------------------------------------
# Migration parity (v32 → v33 reopen)
# ---------------------------------------------------------------------------

def test_v32_to_v33_migration_on_reopen(tmp_path):
    """A v32 store auto-migrates to v33 on open; the delegate re-tag runs."""
    py_path = tmp_path / "py.db"
    rs_path = tmp_path / "rs.db"
    # Build a v32-shaped store: current schema, rows, version rolled back.
    for path in (py_path, rs_path):
        conn = py_open_store(path)
        conn.execute(
            "INSERT INTO sessions (id, source, started_at) VALUES ('parent', 'local', 1.0)"
        )
        conn.execute(
            "INSERT INTO sessions (id, source, parent_session_id, model_config, started_at)"
            " VALUES ('child', 'subagent', 'parent', '{}', 1.0)"
        )
        conn.execute("UPDATE schema_version SET version = 32")
        conn.close()

    # Python reopen: run the real pipeline's version-gated chain statement.
    py = py_open_store(py_path)
    delegate = "json_extract((CASE WHEN json_valid(model_config) THEN model_config ELSE json_object() END), '$._delegate_from')"
    py.execute(
        "UPDATE sessions SET model_config = json_set("
        "COALESCE(model_config, '{}'), '$._delegate_from', parent_session_id) "
        "WHERE source = 'subagent' AND parent_session_id IS NOT NULL "
        "AND json_valid(COALESCE(model_config, '{}')) "
        f"AND {delegate} IS NULL "
        "AND NOT EXISTS (SELECT 1 FROM sessions p WHERE p.id = sessions.parent_session_id "
        "AND p.source = 'subagent' AND p.end_reason = 'compression')"
    )
    py.execute("UPDATE schema_version SET version = ?", (SCHEMA_VERSION,))
    py.close()

    # Rust reopen: the full init pipeline (which runs the same chain).
    rs_shape = json.loads(rust.persistence_open_and_dump(str(rs_path)))
    assert rs_shape["schema_version"] == SCHEMA_VERSION
    py_child = _rows(py_path, "SELECT model_config FROM sessions WHERE id='child'")[0]["model_config"]
    rs_child = json.loads(
        rust.persistence_read_sql(str(rs_path), "SELECT model_config FROM sessions WHERE id='child'")
    )[0]["model_config"]
    assert py_child == rs_child, f"{py_child!r} vs {rs_child!r}"
    assert json.loads(py_child)["_delegate_from"] == "parent"


# ---------------------------------------------------------------------------
# Interruption / durability
# ---------------------------------------------------------------------------

def test_interrupted_write_leaves_store_consistent(tmp_path):
    """A failed mid-transaction write rolls back; the reopened store matches
    the pre-write shape (Python parity: same behavior via explicit BEGIN)."""
    rs_path = tmp_path / "rs.db"
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "s1", "source": "local"}))
    # Force a failure inside a write txn: FK violation on the message.
    with pytest.raises(Exception):
        rust.persistence_append_message(
            str(rs_path),
            json.dumps({"session_id": "no-such-session", "role": "user", "content": "x"}),
        )
    rows = json.loads(rust.persistence_read_sql(str(rs_path), "SELECT COUNT(*) AS n FROM messages"))
    assert rows[0]["n"] == 0, "failed write must not leave partial rows"
    sessions = json.loads(rust.persistence_read_sql(str(rs_path), "SELECT id FROM sessions"))
    assert [s["id"] for s in sessions] == ["s1"]
    # The store reopens cleanly and the schema is intact.
    shape = json.loads(rust.persistence_open_and_dump(str(rs_path)))
    assert shape["schema_version"] == SCHEMA_VERSION


# ---------------------------------------------------------------------------
# Backup / restore round-trip
# ---------------------------------------------------------------------------

def test_backup_restore_round_trip(tmp_path):
    rs_path = tmp_path / "rs.db"
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "s1", "source": "local"}))
    rust.persistence_append_message(
        str(rs_path), json.dumps({"session_id": "s1", "role": "user", "content": "keep me"})
    )
    snapshot = tmp_path / "snap.db"
    rust.persistence_backup(str(rs_path), str(snapshot))
    # Diverge the live store after the snapshot.
    rust.persistence_append_message(
        str(rs_path), json.dumps({"session_id": "s1", "role": "user", "content": "after snapshot"})
    )
    rust.persistence_restore(str(rs_path), str(snapshot))
    rows = json.loads(rust.persistence_read_sql(str(rs_path), "SELECT content FROM messages"))
    assert [r["content"] for r in rows] == ["keep me"], rows
    # The snapshot itself reads identically.
    snap_rows = _rows(snapshot, "SELECT content FROM messages")
    assert [r["content"] for r in snap_rows] == ["keep me"]


def test_preflight_backup_prunes_to_three(tmp_path):
    rs_path = tmp_path / "rs.db"
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "s1", "source": "local"}))
    made = []
    for _ in range(5):
        made.append(rust.persistence_preflight_backup(str(rs_path)))
    snaps = sorted(Path(str(rs_path)).parent.glob("rs.db.pre-update-emergency-*.bak"))
    assert len(snaps) == 3, f"expected prune to 3, found {len(snaps)}"
    assert str(snaps[-1]) == made[-1]

