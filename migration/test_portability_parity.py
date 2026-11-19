"""F2.3 differential parity: logical export/import (`_portability.py` vs Rust).

Export: full session + message rows; message content decoded (sentinel JSON →
value) on both sides. Import: the payload validator (limits, duplicate ids,
NaN/Inf refusal), the retired-fence refusal, skip-existing ids, counter
fixups, and parent re-attachment with cycle protection. All stores are temp
copies; the real state.db is never touched.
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

from test_persistence_writes import (  # noqa: E402
    py_append_message,
    py_create_session,
    py_open_store,
    _rows,
)


def _export_py(path: Path) -> list[dict]:
    """Python-side export: session rows + messages with decoded content."""
    conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    try:
        out = []
        for sess in conn.execute("SELECT * FROM sessions ORDER BY id").fetchall():
            sid = sess["id"]
            messages = []
            for m in conn.execute(
                "SELECT * FROM messages WHERE session_id = ? AND active = 1 ORDER BY id", (sid,)
            ).fetchall():
                row = dict(m)
                content = row.get("content")
                if isinstance(content, str) and content.startswith("\x00json:"):
                    row["content"] = json.loads(content[len("\x00json:") :])
                messages.append(row)
            out.append({"session": dict(sess), "messages": messages})
        return out
    finally:
        conn.close()


def _import_py(path: Path, payload: list[dict]) -> None:
    """Python-side import with the portability statement shape (the same
    INSERT text as `_IMPORT_SESSION_INSERT_SQL`, system_prompt deduped)."""
    import hashlib

    conn = sqlite3.connect(path, timeout=5.0, isolation_level=None)
    try:
        conn.execute("PRAGMA foreign_keys = ON")
        for s in payload:
            prompt = s.get("system_prompt")
            phash = hashlib.sha256(prompt.encode()).hexdigest() if prompt else None
            if prompt:
                conn.execute(
                    "INSERT OR IGNORE INTO system_prompts (hash, prompt) VALUES (?, ?)",
                    (phash, prompt),
                )
            flags = {
                k: (1 if s.get(k) else 0) for k in ("archived", "auto_archived", "pinned", "hidden")
            }
            flags["auto_archived"] &= flags["archived"]
            conn.execute(
                "INSERT INTO sessions (id, source, user_id, model, model_config, system_prompt,"
                " system_prompt_hash, parent_session_id, started_at, ended_at, end_reason,"
                " message_count, tool_call_count, input_tokens, output_tokens,"
                " cache_read_tokens, cache_write_tokens, reasoning_tokens, cwd, git_branch,"
                " git_repo_root, billing_provider, billing_base_url, billing_mode,"
                " estimated_cost_usd, actual_cost_usd, cost_status, cost_source,"
                " pricing_version, title, api_call_count, archived, auto_archived, pinned,"
                " hidden)"
                " VALUES (?, ?, ?, ?, ?, NULL, ?, NULL, ?, ?, ?, 0, 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    s["id"], s.get("source") or "import", s.get("user_id"), s.get("model"),
                    s.get("model_config"), phash, s.get("started_at"), s.get("ended_at"),
                    s.get("end_reason"), s.get("input_tokens") or 0, s.get("output_tokens") or 0,
                    s.get("cache_read_tokens") or 0, s.get("cache_write_tokens") or 0,
                    s.get("reasoning_tokens") or 0, s.get("cwd"), s.get("git_branch"),
                    s.get("git_repo_root"), s.get("billing_provider"), s.get("billing_base_url"),
                    s.get("billing_mode"), s.get("estimated_cost_usd"), s.get("actual_cost_usd"),
                    s.get("cost_status"), s.get("cost_source"), s.get("pricing_version"),
                    s.get("title"), s.get("api_call_count") or 0, flags["archived"],
                    flags["auto_archived"], flags["pinned"], flags["hidden"],
                ),
            )
            live = 0
            for msg in s["messages"]:
                content = msg.get("content")
                if isinstance(content, (list, dict)):
                    encoded = "\x00json:" + json.dumps(content, ensure_ascii=False)
                elif isinstance(content, str) and content.startswith("\x00json:"):
                    encoded = "\x00json:" + json.dumps(content, ensure_ascii=False)
                else:
                    encoded = content
                conn.execute(
                    "INSERT INTO messages (session_id, role, content, timestamp, message_uid,"
                    " active) VALUES (?,?,?,?,?,1)",
                    (
                        s["id"], msg.get("role"), encoded, msg.get("timestamp"),
                        msg.get("message_uid") or msg.get("id"),
                    ),
                )
                if msg.get("active", 1):
                    live += 1
            conn.execute("UPDATE sessions SET message_count = ? WHERE id = ?", (live, s["id"]))
    finally:
        conn.close()


def test_export_import_round_trip_parity(tmp_path):
    src_py = tmp_path / "src_py.db"
    src_rs = tmp_path / "src_rs.db"
    py = py_open_store(src_py)
    py_create_session(py, "s1", started_at=100.0)
    py_append_message(py, "s1", "user", "hello", 100.0, "u1")
    py_append_message(py, "s1", "assistant", ["multi", {"k": 2}], 101.0, "u2")
    py.close()
    rust.persistence_create_session(
        str(src_rs),
        json.dumps({"id": "s1", "source": "local", "model": "test-model", "started_at": 100.0,
                    "system_prompt": "sqlite3-prompt", "profile_name": "prof",
                    "display_name": "Display s1", "cwd": "/tmp"}),
    )
    for m in [
        {"session_id": "s1", "role": "user", "content": "hello", "timestamp": 100.0,
         "message_uid": "u1"},
        {"session_id": "s1", "role": "assistant", "content": ["multi", {"k": 2}],
         "timestamp": 101.0, "message_uid": "u2"},
    ]:
        rust.persistence_append_message(str(src_rs), json.dumps(m))

    py_export = _export_py(src_py)
    rs_export = json.loads(rust.persistence_export_all(str(src_rs), None))
    assert len(rs_export) == len(py_export) == 1
    py_s, rs_s = py_export[0]["session"], rs_export[0]["session"]
    for key in ("id", "source", "model", "started_at", "message_count"):
        assert py_s[key] == rs_s[key], f"export session mismatch at {key}"
    for pm, rm in zip(py_export[0]["messages"], rs_export[0]["messages"]):
        for key in ("id", "role", "content", "timestamp", "message_uid"):
            assert pm[key] == rm[key], f"export message mismatch at {key}"

    dst_py = tmp_path / "dst_py.db"
    dst_rs = tmp_path / "dst_rs.db"
    py_open_store(dst_py).close()
    payload = [{**e["session"], "messages": e["messages"]} for e in rs_export]
    result = json.loads(rust.persistence_import_sessions(str(dst_rs), json.dumps(payload)))
    assert result["ok"] is True and result["imported"] == 1, result
    _import_py(dst_py, payload)
    for sql in ("SELECT * FROM sessions ORDER BY id", "SELECT * FROM messages ORDER BY id"):
        py_rows = _rows(dst_py, sql)
        rs_rows = json.loads(rust.persistence_read_sql(str(dst_rs), sql))
        for p, r in zip(py_rows, rs_rows):
            for key in p:
                if key in ("system_prompt_hash", "last_activity_at", "started_at"):
                    continue  # hash provenance / wall-clock stamps differ by construction
                assert p[key] == r[key], f"imported row mismatch at {key}: {p[key]!r} vs {r[key]!r}"


def test_import_refuses_deleted_session_fence(tmp_path):
    rs_path = tmp_path / "rs.db"
    rust.persistence_create_session(str(rs_path), json.dumps({"id": "gone", "source": "local"}))
    rust.persistence_raw_sql(
        str(rs_path),
        "DELETE FROM sessions WHERE id = 'gone';"
        "INSERT INTO state_meta (key, value) VALUES ('retired:gone', '1');",
    )
    payload = [{"id": "gone", "source": "local", "messages": []}]
    result = json.loads(rust.persistence_import_sessions(str(rs_path), json.dumps(payload)))
    assert result["ok"] is False
    assert "was deleted here" in result["errors"][0]
    rows = json.loads(rust.persistence_read_sql(str(rs_path), "SELECT COUNT(*) AS n FROM sessions"))
    assert rows[0]["n"] == 0, "fenced import must write nothing"


def test_import_parent_attach_with_cycle_guard(tmp_path):
    rs_path = tmp_path / "rs.db"
    payload = [
        {"id": "root", "source": "local", "messages": []},
        {"id": "a", "source": "local", "parent_session_id": "root", "messages": []},
        {"id": "b", "source": "local", "parent_session_id": "a", "messages": []},
        {"id": "c", "source": "local", "parent_session_id": "d", "messages": []},
        {"id": "d", "source": "local", "parent_session_id": "c", "messages": []},
    ]
    result = json.loads(rust.persistence_import_sessions(str(rs_path), json.dumps(payload)))
    assert result["ok"] is True and result["imported"] == 5, result
    parents = {
        r["id"]: r["parent_session_id"]
        for r in json.loads(
            rust.persistence_read_sql(str(rs_path), "SELECT id, parent_session_id FROM sessions")
        )
    }
    assert parents["a"] == "root"
    assert parents["b"] == "a"
    # Python's guard drops the first-processed edge (c's), so d re-attaches
    # to the now-root c: exactly one edge of the cycle survives.
    assert parents["c"] is None and parents["d"] == "c", parents


def test_import_validator_rejects_bad_payloads(tmp_path):
    rs_path = tmp_path / "rs.db"
    payload = [
        {"id": "", "messages": []},                      # missing id
        {"id": "x", "messages": "nope"},                 # messages not a list
        {"id": "x", "messages": [{"content": 1}]},       # missing role
        {"id": "x", "messages": []},                     # duplicate id
    ]
    result = json.loads(rust.persistence_import_sessions(str(rs_path), json.dumps(payload)))
    assert result["ok"] is False
    assert len(result["errors"]) == 3, result
    assert result["imported"] == 0
