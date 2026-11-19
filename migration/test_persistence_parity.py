"""Dual-run parity for F2: Rust `hermes_persistence` vs Python sqlite3.

Runs the native `inspect` binary against the REAL read-only `state.db` and
compares its JSON output with Python's sqlite3 results. Nothing writes to the
database — both sides open it read-only.
"""

from __future__ import annotations

import json
import os
import sqlite3
import subprocess
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
_DB = Path(os.environ.get("HERMES_TEST_DB", os.path.expanduser("~/AppData/Local/hermes/state.db")))
_BIN = (
    _REPO_ROOT
    / "rust"
    / "target-hermes"
    / "release"
    / ("inspect.exe" if os.name == "nt" else "inspect")
)

pytestmark = pytest.mark.skipif(
    not _DB.exists() or not _BIN.exists(),
    reason="real state.db or Rust inspect binary not available",
)


def _rust(*args: str):
    proc = subprocess.run(
        [str(_BIN), str(_DB), *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
    )
    return json.loads(proc.stdout)


@pytest.fixture(scope="module")
def py_conn():
    conn = sqlite3.connect(f"file:{_DB}?mode=ro", uri=True)
    try:
        yield conn
    finally:
        conn.close()


def test_schema_version(py_conn):
    expected = py_conn.execute("SELECT version FROM schema_version LIMIT 1").fetchone()[0]
    assert _rust("version") == expected


def test_journal_mode(py_conn):
    expected = py_conn.execute("PRAGMA journal_mode").fetchone()[0]
    assert _rust("journal") == expected


def test_table_list(py_conn):
    expected = [
        r[0]
        for r in py_conn.execute(
            "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
        ).fetchall()
    ]
    assert _rust("tables") == expected


def test_counts(py_conn):
    expected = {
        table: py_conn.execute(f"SELECT count(*) FROM {table}").fetchone()[0]
        for table in ("sessions", "messages", "state_meta")
    }
    assert _rust("counts") == expected


@pytest.mark.parametrize("limit", [1, 5, 25])
def test_session_rows(py_conn, limit):
    expected = [
        dict(zip(
            ("id", "source", "title", "started_at", "message_count", "model"),
            row,
        ))
        for row in py_conn.execute(
            "SELECT id, source, title, started_at, message_count, model "
            "FROM sessions ORDER BY started_at DESC LIMIT ?",
            (limit,),
        ).fetchall()
    ]
    assert _rust("sessions", str(limit)) == expected


def test_message_rows(py_conn):
    session_id = py_conn.execute(
        "SELECT id FROM sessions ORDER BY started_at DESC LIMIT 1"
    ).fetchone()[0]
    expected = [
        dict(zip(
            ("id", "session_id", "role", "content", "tool_name", "timestamp"),
            row,
        ))
        for row in py_conn.execute(
            "SELECT id, session_id, role, content, tool_name, timestamp "
            "FROM messages WHERE session_id=? ORDER BY timestamp DESC, id DESC LIMIT ?",
            (session_id, 5),
        ).fetchall()
    ]
    assert _rust("messages", session_id, "5") == expected


@pytest.mark.parametrize("query", ["hello", "P2.2", "TODO: fix", "", "世界"])
def test_fts_search(query):
    # Both sides use the same parity-verified sanitizer and SQL shape.
    from persistence.sqlite.conversation._store.search import _sanitize_fts5_query

    sanitized = _sanitize_fts5_query(query)
    if not sanitized:
        assert _rust("search", query, "5") == []
        return
    conn = sqlite3.connect(f"file:{_DB}?mode=ro", uri=True)
    try:
        rows = conn.execute(
            "SELECT m.id, m.session_id, "
            "snippet(messages_fts, -1, '>>>', '<<<', '...', 40) AS snippet "
            "FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid "
            "WHERE messages_fts MATCH ? ORDER BY m.timestamp DESC, rank LIMIT ?",
            (sanitized, 5),
        ).fetchall()
    except sqlite3.OperationalError:
        rows = []
    finally:
        conn.close()
    expected = [dict(zip(("id", "session_id", "snippet"), r)) for r in rows]
    assert _rust("search", query, "5") == expected


def test_state_meta(py_conn):
    key = py_conn.execute("SELECT key FROM state_meta ORDER BY key LIMIT 1").fetchone()[0]
    expected = py_conn.execute("SELECT value FROM state_meta WHERE key=?", (key,)).fetchone()[0]
    assert _rust("meta", key) == expected
