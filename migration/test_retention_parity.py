"""F2.4/F2.5 differential parity: retention verbs + write-side FTS sync.

Retention: prune (ended + stale + live-ledger guard + sweep tombstones +
batched deletes + tombstone reclaim), ghost sweep, orphan reap, auto-archive.
FTS write-side: a message appended by the Rust store is searchable through
the same FTS5 MATCH SQL the Python search layer uses — the triggers keep the
external-content index in sync without any explicit store-side insert.

All stores are temp copies; the real state.db is never touched.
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

from test_persistence_writes import py_open_store, py_create_session, py_append_message, _rows  # noqa: E402


def test_prune_removes_stale_ended_sessions_with_tombstone(tmp_path):
    rs_path = tmp_path / "rs.db"
    import time as _time

    now = _time.time()
    old = now - 200 * 86400.0
    fresh = now - 1 * 86400.0
    for sid, started, ended in (("old1", old, old + 60), ("fresh1", fresh, fresh + 60),
                                ("open1", old, None)):
        rust.persistence_create_session(
            str(rs_path),
            json.dumps({"id": sid, "source": "local", "started_at": started}),
        )
        if ended is not None:
            rust.persistence_end_session(str(rs_path), sid, "done", ended)
        rust.persistence_append_message(
            str(rs_path),
            json.dumps({"session_id": sid, "role": "user", "content": f"msg {sid}",
                        "timestamp": started, "message_uid": f"uid-{sid}"}),
        )
    deleted = json.loads(rust.persistence_prune_sessions(str(rs_path), 180, None))
    assert sorted(deleted) == ["old1"], deleted
    remaining = {r["id"] for r in
                 json.loads(rust.persistence_read_sql(str(rs_path), "SELECT id FROM sessions"))}
    assert remaining == {"fresh1", "open1"}, remaining
    # Sweep tombstone: expires marker present, then reclaimed past the horizon
    # is NOT testable without a clock — assert the marker exists.
    marker = json.loads(rust.persistence_retired_marker(str(rs_path), "old1"))
    assert marker.get("expires") is True, marker
    # Messages of the pruned session are gone; others intact.
    counts = {r["id"]: r["n"] for r in json.loads(rust.persistence_read_sql(
        str(rs_path), "SELECT s.id AS id, (SELECT COUNT(*) FROM messages m "
                      "WHERE m.session_id = s.id) AS n FROM sessions s"))}
    assert counts == {"fresh1": 1, "open1": 1}, counts
    # Pinned sessions survive: pin fresh1 and re-prune with a huge window.
    rust.persistence_raw_sql(str(rs_path), "UPDATE sessions SET pinned = 1 WHERE id = 'fresh1'")
    deleted = json.loads(rust.persistence_prune_sessions(str(rs_path), 100000, None))
    assert deleted == [], deleted


def test_prune_respects_live_ledger_guard(tmp_path):
    rs_path = tmp_path / "rs.db"
    import time as _time

    old = _time.time() - 200 * 86400.0
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "busy", "source": "local", "started_at": old}))
    rust.persistence_end_session(str(rs_path), "busy", "done", old + 10)
    # A queued admission guards the session from the sweep.
    rust.persistence_raw_sql(
        str(rs_path),
        "INSERT INTO session_admissions (admission_id, request_id, principal_id,"
        " target_session_id, lineage_json, payload_json, payload_digest, intent, status)"
        " VALUES ('adm1', 'req1', 'cron-owner', 'busy', '{}', '{}', 'd', 'queue', 'queued');",
    )
    deleted = json.loads(rust.persistence_prune_sessions(str(rs_path), 180, None))
    assert deleted == [], deleted
    remaining = {r["id"] for r in
                 json.loads(rust.persistence_read_sql(str(rs_path), "SELECT id FROM sessions"))}
    assert remaining == {"busy"}


def test_prune_reclaims_expired_tombstones(tmp_path):
    rs_path = tmp_path / "rs.db"
    # An expired sweep tombstone older than the 7-day horizon.
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "seed", "source": "local"}))
    ancient = 1.0  # epoch — far past any horizon
    rust.persistence_raw_sql(
        str(rs_path),
        "INSERT INTO state_meta (key, value) VALUES ('retired:ancient', ?)",
        # value bound below via raw SQL is awkward; use json text directly:
    )
    import sqlite3 as sq3

    conn = sq3.connect(str(rs_path))
    conn.execute(
        "INSERT OR REPLACE INTO state_meta (key, value) VALUES ('retired:ancient', ?)",
        (json.dumps({"retired_at": ancient, "expires": True}),),
    )
    conn.commit()
    conn.close()
    # The next prune pass reclaims it.
    rust.persistence_prune_sessions(str(rs_path), 90, None)
    marker = json.loads(rust.persistence_retired_marker(str(rs_path), "ancient"))
    assert marker is None, marker
    # A permanent (user-delete) tombstone never reclaims: no `expires` field.
    conn = sq3.connect(str(rs_path))
    conn.execute(
        "INSERT OR REPLACE INTO state_meta (key, value) VALUES ('retired:perm', ?)",
        (json.dumps({"retired_at": ancient}),),
    )
    conn.commit()
    conn.close()
    rust.persistence_prune_sessions(str(rs_path), 90, None)
    marker = json.loads(rust.persistence_retired_marker(str(rs_path), "perm"))
    assert marker is not None and marker.get("expires") is None, marker


def test_prune_ghost_sessions_parity(tmp_path):
    rs_path = tmp_path / "rs.db"
    import time as _time

    now = _time.time()
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "ghost", "source": "tui", "started_at": now - 200_000.0}))
    rust.persistence_end_session(str(rs_path), "ghost", "done", now - 100_000.0)
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "alive", "source": "tui", "started_at": now - 200_000.0}))
    rust.persistence_end_session(str(rs_path), "alive", "done", now - 100_000.0)
    rust.persistence_append_message(
        str(rs_path), json.dumps({"session_id": "alive", "role": "user", "content": "x",
                                  "timestamp": now}))
    removed = json.loads(rust.persistence_prune_ghost_sessions(str(rs_path)))
    assert removed == ["ghost"], removed
    remaining = {r["id"] for r in
                 json.loads(rust.persistence_read_sql(str(rs_path), "SELECT id FROM sessions"))}
    assert remaining == {"alive"}


def test_sweep_orphans_reap_stale_open_sessions(tmp_path):
    rs_path = tmp_path / "rs.db"
    import time as _time

    now = _time.time()
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "stale", "source": "subagent", "started_at": now - 500.0}))
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "lively", "source": "subagent", "started_at": now - 10.0}))
    reaped = json.loads(rust.persistence_sweep_orphans(str(rs_path), 60.0, json.dumps(["subagent"])))
    assert reaped == ["stale"], reaped
    rows = {r["id"]: r for r in json.loads(
        rust.persistence_read_sql(str(rs_path), "SELECT id, end_reason FROM sessions"))}
    assert rows["stale"]["end_reason"] == "startup_orphan_reap"
    assert rows["lively"]["end_reason"] is None


def test_auto_archive_lineage_provenance(tmp_path):
    rs_path = tmp_path / "rs.db"
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "parent", "source": "local", "started_at": 1.0}))
    rust.persistence_create_session(
        str(rs_path), json.dumps({"id": "child", "source": "local", "parent_session_id": "parent",
                                  "started_at": 2.0}))
    changed = rust.persistence_auto_archive(str(rs_path), "child")
    assert changed is True
    rows = {r["id"]: (r["archived"], r["auto_archived"]) for r in json.loads(
        rust.persistence_read_sql(str(rs_path), "SELECT id, archived, auto_archived FROM sessions"))}
    # Both lineage members archived by the sweep.
    assert rows["child"] == (1, 1)
    assert rows["parent"] == (1, 1)
    # Re-archiving an already-archived ancestor keeps its provenance.
    changed = rust.persistence_auto_archive(str(rs_path), "child")
    assert changed is False


def test_fts_sync_after_rust_writes(tmp_path):
    """The external-content FTS index reflects messages written by the Rust
    store (the triggers own the sync); the Python search SQL finds them."""
    rs_path = tmp_path / "rs.db"
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "s1", "source": "local"}))
    rust.persistence_append_message(
        str(rs_path), json.dumps({"session_id": "s1", "role": "user",
                                  "content": "the quick brown fox jumps", "timestamp": 1.0,
                                  "message_uid": "u1"}))
    rust.persistence_append_message(
        str(rs_path), json.dumps({"session_id": "s1", "role": "assistant",
                                  "content": "sleeping cat dog", "timestamp": 2.0,
                                  "message_uid": "u2"}))
    hits = json.loads(rust.persistence_read_sql(
        str(rs_path),
        "SELECT m.id, snippet(messages_fts, 0, '[', ']', '…', 8) AS snip "
        "FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid "
        "WHERE messages_fts MATCH ? ORDER BY m.id",
        # read_sql binds no params; inline the literal:
    ) ) if False else None
    conn = sqlite3.connect(f"file:{rs_path}?mode=ro", uri=True)
    try:
        hits = conn.execute(
            "SELECT m.id, m.role FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid "
            "WHERE messages_fts MATCH 'quick' ORDER BY m.id"
        ).fetchall()
        assert hits == [(1, "user")], hits
        hits = conn.execute(
            "SELECT m.id FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid "
            "WHERE messages_fts MATCH 'cat OR fox' ORDER BY m.id"
        ).fetchall()
        assert [h[0] for h in hits] == [1, 2], hits
        # Trigram index covers substring search for the same writes.
        hits = conn.execute(
            "SELECT m.id FROM messages_fts_trigram JOIN messages m ON m.id = messages_fts_trigram.rowid "
            "WHERE messages_fts_trigram MATCH 'brown'"
        ).fetchall()
        assert [h[0] for h in hits] == [1], hits
    finally:
        conn.close()
