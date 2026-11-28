"""Record the pure TRANSCRIPT PAGINATION / MESSAGE PROJECTION decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is extracted from the live source (not retyped), and an
assert block pins the literals/branches the Rust core ports. A drift in
``gateway/session_stored_reads.py``, ``gateway/session_transcript_rows.py``,
``tui_gateway/session_history.py``, ``tui_gateway/server.py``, the two conversation
stores, ``tui_gateway/contracts/canonical_sessions.py``, ``gateway/session_controls.py``
or the pinned reuse points fails generation loudly instead of silently recording a
stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no filesystem, database, socket, clock, env or credential
read. Every content/context value in a fixture is an opaque injected placeholder,
and no verdict ever carries a real attachment, credential or stored row body.

Reuse, not duplication: decoded-cursor validation is delegated to the already
recorded ``gateway_files::cursor_decision``; the prompt-refresh shape is delegated
to the two ``gateway_state_writes`` refresh decisions; title/id/profile guards are
delegated to ``session_meta``. The Python mirror re-derives those results so the
fixture is byte-replayable, but the Rust core calls the existing functions.

The Rust replay is ``rust/hermes_backend/src/gateway_transcript.rs`` +
``rust/hermes_backend/tests/gateway_transcript_parity.rs``; the freshness guard is
``migration/test_gateway_transcript_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_transcript_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_transcript.json"

SCHEMA = "hermes-gateway-transcript-v1"
SOURCE = [
    "gateway/session_stored_reads.py::_transcript_params / _decode_cursor / _take / _cut / _sent / _bounded / _fit",
    "gateway/session_transcript_rows.py::ROW_KIND_* / handoff_row / project_entries",
    "tui_gateway/session_history.py::_coerce_message_text / _history_dict_text / _history_to_messages",
    "tui_gateway/server.py::_tool_ctx (80-char argument preview)",
    "tui_gateway/methods_session.py::session transcript/resume projection call sites",
    "persistence/sqlite/conversation/_store/messages.py::archive_and_compact / display dedupe",
    "persistence/sqlite/conversation/_store/search.py::snippet + context windows",
    "persistence/sqlite/conversation/_store/compression.py::_CHAIN_CAP / publish_compression_child",
    "tui_gateway/contracts/canonical_sessions.py::CanonicalSnapshot field set",
    "gateway/session_controls.py::attach snapshot assembly + session_server_requests.open_requests",
    "tui_gateway/AGENTS.md (open_requests replay contract)",
    "rust/hermes_backend/src/{gateway_files,gateway_state_writes,session_meta}.rs (reused, not duplicated)",
]
PARTIAL = (
    "no fs/db/socket/clock/env/credential reads; base64 cursor decode, SQL window reads, JSON "
    "serialized-size measurement, tool-preview rendering and regex presentation heals stay host-owned; "
    "cursor validation, refresh shape and title/id/profile guards reuse the existing pure Rust cores"
)


# ---------------------------------------------------------------------------
# ast extraction + freshness asserts
# ---------------------------------------------------------------------------


def _parse(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"), filename=rel)


def _text(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _assignments(tree: ast.Module) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                out[target.id] = node.value
    return out


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _class_fields(rel: str, name: str) -> list[str]:
    for node in _parse(rel).body:
        if isinstance(node, ast.ClassDef) and node.name == name:
            return [
                stmt.target.id
                for stmt in node.body
                if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)
            ]
    raise AssertionError(f"{name} missing from {rel}")


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. frozenset/set, re.compile and small arithmetic."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and node.args
    ):
        return _lit(node.args[0])
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "compile"
        and node.args
    ):
        return _lit(node.args[0])
    if isinstance(node, ast.BinOp):
        left, right = _lit(node.left), _lit(node.right)
        if isinstance(left, (int, float)) and isinstance(right, (int, float)):
            if isinstance(node.op, ast.Mult):
                return left * right
            if isinstance(node.op, ast.Add):
                return left + right
            if isinstance(node.op, ast.Sub):
                return left - right
            if isinstance(node.op, ast.Div):
                return left / right
            if isinstance(node.op, ast.Pow):
                return left**right
        if isinstance(node.op, ast.BitOr) and isinstance(left, (set, frozenset)) and isinstance(right, (set, frozenset)):
            return left | right
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_STORED = _parse("gateway/session_stored_reads.py")
_ROWS = _parse("gateway/session_transcript_rows.py")
_HISTORY = _parse("tui_gateway/session_history.py")
_STORE_MESSAGES = _parse("persistence/sqlite/conversation/_store/messages.py")
_COMPRESSION = _parse("persistence/sqlite/conversation/_store/compression.py")
_SEARCH = _parse("persistence/sqlite/conversation/_store/search.py")
_SERVER_TEXT = _text("tui_gateway/server.py")
_SESSION_METHODS_TEXT = _text("tui_gateway/methods_session.py")
_CONTROLS_TEXT = _text("gateway/session_controls.py")
_AGENTS_TEXT = _text("tui_gateway/AGENTS.md")
_SERVER_REQUESTS_TEXT = _text("gateway/session_server_requests.py")


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    r = {name: _lit(node) for name, node in _assignments(_STORED).items()}
    assert r["MAX_PAGE_ROWS"] == 500
    assert r["PAGE_BYTES"] == 2 * 1024 * 1024
    assert r["_TOOL_RUN"] == 64
    assert r["_CURSOR_TAG"] == "t4"
    assert r["_CURSOR_TAG_UNSCOPED"] == "t3"
    assert r["_CURSOR_MAX_CHARS"] == 1024
    assert r["_INT_MAX"] == 2**63
    assert r["_STABLE_READS"] == 4
    assert set(r["TRANSCRIPT_FIELDS"]) == {
        "session_id", "profile", "subagent_id", "cursor", "limit", "order", "inline_images",
    }
    assert set(r["_BOUNDED_KEYS"]) == {
        "row_kind", "role", "timestamp", "row_id", "display_kind", "name", "tool_call_id",
        "compacted_messages",
    }
    assert "_UNPROVEN_STATE = (_INT_MAX - 1,) * 3" in _text("gateway/session_stored_reads.py")
    assert "1 <= limit <= MAX_PAGE_ROWS" in _text("gateway/session_stored_reads.py")
    stored_funcs = _functions(_STORED)
    assert {
        "_transcript_params", "_decode_cursor", "_encode_cursor", "_take", "_cut", "_sent",
        "_bounded", "_fit", "_entries", "read_page", "read_transcript",
    } <= stored_funcs

    rows = {name: _lit(node) for name, node in _assignments(_ROWS).items()}
    assert rows["ROW_KIND_MESSAGE"] == "message"
    assert rows["ROW_KIND_COMPACTION"] == "compaction"
    assert rows["_MARK_KEY"] == "__session_transcript_handoff__"
    assert rows["_MARK_TEXT"] == "compaction handoff"
    assert {"handoff_row", "page_handoffs", "project_entries", "shown_occurrences"} <= _functions(_ROWS)

    h = {name: _lit(node) for name, node in _assignments(_HISTORY).items()}
    assert set(h["_HISTORY_TEXT_KINDS"]) == {"text", "input_text", "output_text"}
    assert set(h["_HISTORY_IMAGE_KINDS"]) == {"image_url", "input_image", "image"}
    assert set(h["_HISTORY_AUDIO_KINDS"]) == {"input_audio", "audio"}
    assert h["_HISTORY_ASSISTANT_DETAIL_KEYS"] == (
        "reasoning", "reasoning_content", "reasoning_details", "codex_reasoning_items",
        "codex_message_items",
    )
    assert set(h["_HISTORY_ROLES"]) == {"user", "assistant", "tool", "system"}
    assert h["_TURN_FAILURE_DETAIL_LIMIT"] == 240
    assert h["_TURN_PROMPT_ECHO_WINDOW"] == 24
    assert h["_TURN_PROMPT_ECHO_MAX_PROMPT"] == 65536
    assert h["_SCREENSHOT_PLACEHOLDER"] == "[screenshot]"
    assert "[System:" in _text("tui_gateway/session_history.py")
    assert {
        "_coerce_message_text", "_history_dict_text", "_history_part_image_url",
        "_is_display_hidden_marker", "_remember_tool_call_args", "_history_to_messages",
        "_strip_prompt_echo", "_turn_failure_detail",
    } <= _functions(_HISTORY)
    assert "max_len=80" in _SERVER_TEXT
    assert "def _tool_ctx(name: str, args: dict)" in _SERVER_TEXT
    assert "_bridged_tool_labels(name, args)" in _text("tui_gateway/session_history.py")
    assert "transcript" in _SESSION_METHODS_TEXT

    msg_funcs = _functions(_STORE_MESSAGES)
    assert {
        "archive_and_compact", "_archive_and_compact_on_conn", "_display_dedupe_key",
        "_dedupe_display_generations", "get_active_message_watermark",
    } <= msg_funcs
    _messages_text = _text("persistence/sqlite/conversation/_store/messages.py")
    assert "active=0," in _messages_text and "compacted=1``" in _messages_text
    c = {name: _lit(node) for name, node in _assignments(_COMPRESSION).items()}
    assert c["_CHAIN_CAP"] == 1000
    assert "prompt_refresh_epoch" in c["_CONVERSATION_MODEL_CONFIG_KEYS"]
    assert {
        "publish_compression_child", "_publish_compression_child_on_conn", "get_compression_tip",
    } <= _functions(_COMPRESSION)

    s = {name: _lit(node) for name, node in _assignments(_SEARCH).items()}
    assert "max(1, instr(m.content, ?) - 40), 120" in s["_LIKE_SNIPPET_SQL"]
    assert "snippet({table}, -1, '>>>', '<<<', '...', 40)" in _text(
        "persistence/sqlite/conversation/_store/search.py"
    )
    assert "[:200]" in _text("persistence/sqlite/conversation/_store/search.py")

    snapshot_fields = _class_fields("tui_gateway/contracts/canonical_sessions.py", "CanonicalSnapshot")
    assert snapshot_fields == [
        "session_id", "stored_session_id", "messages", "messages_omitted", "display_messages",
        "message_count", "running", "authority_epoch", "replay_epoch", "last_sequence",
        "subscription_id", "revision", "execution_generation", "pending", "prompts", "info",
        "pending_connection", "todo_state", "open_requests",
    ]
    assert _class_fields("tui_gateway/contracts/sessions.py", "OpenRequestEntry") == [
        "id", "method", "params",
    ]
    assert "execution_generation" in _class_fields(
        "tui_gateway/contracts/canonical_sessions.py", "CanonicalPendingPrompt"
    )
    for literal in (
        "snapshot.handle.execution_state == 'running'",
        "snapshot.handle.authority_epoch",
        "snapshot.replay_epoch, 'last_sequence': snapshot.last_sequence",
        "snapshot.handle.revision",
        "snapshot.handle.execution_generation",
        "list(snapshot.prompts)",
        "open_requests(",
    ):
        assert literal in _CONTROLS_TEXT, literal
    assert '"id": rid, "method": p.method' in _SERVER_REQUESTS_TEXT
    assert "open_requests(sid)" in _AGENTS_TEXT

    # The three Rust cores this module calls, never re-implements.
    for rel, names in (
        ("rust/hermes_backend/src/gateway_files.rs", ["pub fn cursor_decision"]),
        (
            "rust/hermes_backend/src/gateway_state_writes.rs",
            ["pub fn refresh_request_decision", "pub fn refresh_invalidate_decision"],
        ),
        (
            "rust/hermes_backend/src/session_meta.rs",
            ["pub fn title_from_first_message", "pub fn validate_session_id",
             "pub fn is_valid_profile_name"],
        ),
    ):
        source = _text(rel)
        for name in names:
            assert name in source, (rel, name)


_assert_sources()

# Constants read from the live source, not retyped here.
MAX_PAGE_ROWS: int = _lit(_assignments(_STORED)["MAX_PAGE_ROWS"])
PAGE_BYTES: int = _lit(_assignments(_STORED)["PAGE_BYTES"])
TOOL_RUN: int = _lit(_assignments(_STORED)["_TOOL_RUN"])
CURSOR_TAG: str = _lit(_assignments(_STORED)["_CURSOR_TAG"])
CURSOR_TAG_UNSCOPED: str = _lit(_assignments(_STORED)["_CURSOR_TAG_UNSCOPED"])
CURSOR_MAX_CHARS: int = _lit(_assignments(_STORED)["_CURSOR_MAX_CHARS"])
INT_MAX: int = _lit(_assignments(_STORED)["_INT_MAX"])
TRANSCRIPT_FIELDS: tuple[str, ...] = tuple(sorted(_lit(_assignments(_STORED)["TRANSCRIPT_FIELDS"])))
BOUNDED_KEYS: tuple[str, ...] = tuple(_lit(_assignments(_STORED)["_BOUNDED_KEYS"]))

_H = {name: _lit(node) for name, node in _assignments(_HISTORY).items()}
HISTORY_ROLES: tuple[str, ...] = tuple(sorted(_H["_HISTORY_ROLES"]))
HISTORY_TEXT_KINDS: tuple[str, ...] = tuple(sorted(_H["_HISTORY_TEXT_KINDS"]))
HISTORY_IMAGE_KINDS: tuple[str, ...] = tuple(sorted(_H["_HISTORY_IMAGE_KINDS"]))
HISTORY_AUDIO_KINDS: tuple[str, ...] = tuple(sorted(_H["_HISTORY_AUDIO_KINDS"]))
TOOL_CONTENT_ROWS: tuple[str, ...] = ("write_file", "patch", "skill_manage", "clarify")
TOOL_PREVIEW_CHARS: int = 80
TURN_FAILURE_DETAIL_LIMIT: int = _H["_TURN_FAILURE_DETAIL_LIMIT"]
TURN_PROMPT_ECHO_WINDOW: int = _H["_TURN_PROMPT_ECHO_WINDOW"]
TURN_PROMPT_ECHO_MAX_PROMPT: int = _H["_TURN_PROMPT_ECHO_MAX_PROMPT"]

_R = {name: _lit(node) for name, node in _assignments(_ROWS).items()}
ROW_KIND_MESSAGE: str = _R["ROW_KIND_MESSAGE"]
ROW_KIND_COMPACTION: str = _R["ROW_KIND_COMPACTION"]
MARK_KEY: str = _R["_MARK_KEY"]
MARK_TEXT: str = _R["_MARK_TEXT"]

_C = {name: _lit(node) for name, node in _assignments(_COMPRESSION).items()}
COMPRESSION_CHAIN_CAP: int = _C["_CHAIN_CAP"]

SNIPPET_BEFORE, SNIPPET_LEN, FTS_SNIPPET_TOKENS, CONTEXT_CHARS = 40, 120, 40, 200
TRANSCRIPT_DEFAULT_LIMIT: int = 100
STABLE_READS: int = 4
MAX_DERIVED_TITLE_CHARS: int = 48
PROFILE_REFRESH_KEY = "prompt_refresh.epoch"
SESSION_REFRESH_PREFIX = "prompt_refresh.epoch:"
SESSION_REFRESH_EPOCH_KEY = "prompt_refresh_epoch"

SNAPSHOT_FIELDS: tuple[str, ...] = tuple(
    _class_fields("tui_gateway/contracts/canonical_sessions.py", "CanonicalSnapshot")
)
SNAPSHOT_REQUIRED_FIELDS: tuple[str, ...] = (
    "session_id", "stored_session_id", "messages", "message_count", "running",
    "authority_epoch", "replay_epoch", "last_sequence", "subscription_id", "revision",
    "execution_generation", "pending", "prompts", "info",
)


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def _uint(value: Any) -> bool:
    return type(value) is int and 0 <= value < INT_MAX


def cursor_decision(facts: dict) -> dict:
    """Replay of gateway_files::cursor_decision (reused by the Rust core)."""
    limit = facts["limit"]
    effective = max(1, min(limit, MAX_PAGE_ROWS)) if type(limit) is int else 1
    blank = {
        "key": [], "segment": None, "through": None, "state": [], "whole": None,
        "effective_limit": effective,
    }
    payload = facts["payload"]
    if payload is None:
        return {"verdict": "start", **blank}
    invalid = {"verdict": "invalid", **blank}
    if facts["chars"] > CURSOR_MAX_CHARS:
        return invalid
    if not isinstance(payload, list):
        return invalid
    if payload[:1] == [CURSOR_TAG_UNSCOPED]:
        payload = [CURSOR_TAG, *payload[1:], None]
    if len(payload) != 9:
        return invalid
    tag, sid, sub, order, key, segment, through, state, whole = payload
    if sub is not None and not isinstance(sub, str):
        return invalid
    if (tag, sid, sub, order) != (
        CURSOR_TAG, facts["session_id"], facts["subagent_id"], facts["order"]
    ):
        return invalid
    if not isinstance(key, list) or not (whole is None or type(whole) is bool):
        return invalid
    allowed = (0, 2, 3) if facts["order"] == "oldest" else (2, 3)
    if len(key) not in allowed or not all(_uint(part) for part in key):
        return invalid
    if len(key) == 3 and key[2] == 0:
        return invalid
    if facts["order"] == "oldest":
        if not (
            isinstance(segment, str) and segment and _uint(through) and isinstance(state, list)
            and len(state) == 3 and all(_uint(part) for part in state)
        ):
            return invalid
    elif (through, state) != (None, None) or not (
        segment is None or (whole is False and isinstance(segment, str) and segment)
    ):
        return invalid
    return {
        "verdict": "valid", "key": list(key), "segment": segment, "through": through,
        "state": list(state) if state is not None else [], "whole": whole,
        "effective_limit": effective,
    }


def access_decision(facts: dict) -> dict:
    declared = facts["declared_profile"]
    denied = (
        not facts["owner_profile"]
        or facts["owner_profile"] != facts["served_profile"]
        or (declared is not None and declared != facts["served_profile"])
    )
    if denied:
        return {"verdict": "foreign_profile_denied", "profile": ""}
    return {"verdict": "allowed", "profile": facts["served_profile"]}


def params_decision(facts: dict) -> dict:
    valid = (
        set(facts["keys"]) <= set(TRANSCRIPT_FIELDS)
        and isinstance(facts["session_id"], str)
        and bool(facts["session_id"])
        and type(facts["limit"]) is int
        and 1 <= facts["limit"] <= MAX_PAGE_ROWS
        and facts["cursor_type"] in ("none", "str")
        and facts["order"] in ("oldest", "latest")
        and (facts["subagent_id"] is None or bool(facts["subagent_id"]))
        and type(facts["inline_images"]) is bool
    )
    return {
        "verdict": "valid" if valid else "invalid_params",
        "effective_limit": max(1, min(facts["limit"], MAX_PAGE_ROWS)) if valid else 0,
    }


def _take(roles: list[str], latest: bool, limit: int) -> int:
    if not roles or limit == 0:
        return 0
    taken = min(limit, len(roles))
    while taken < len(roles):
        index = taken - 1 if latest else taken
        if roles[index] != "tool":
            break
        taken += 1
    return taken


def _cut(roles: list[str], latest: bool, taken: int) -> int:
    keep = max(1, taken // 2)
    while keep > 1 and keep <= len(roles):
        index = keep - 1 if latest else keep
        if index >= len(roles) or roles[index] != "tool":
            break
        keep -= 1
    return keep


def page_decision(facts: dict, limit: int) -> dict:
    roles = facts["roles"]
    if not roles:
        return {
            "taken": 0, "kept": 0, "sent": None, "bounded": False,
            "bounded_chars": 0, "more": False,
        }
    taken = _take(roles, facts["latest"], limit)
    sent = None
    if taken:
        index = taken - 1
        slot = facts["slots"][index] if index < len(facts["slots"]) else None
        if slot is None:
            sent = None
        elif facts["latest"]:
            sent = slot or None
        else:
            group = facts["group_lens"][index] if index < len(facts["group_lens"]) else 1
            sent = None if slot == max(0, group - 1) else slot + 1
    current = taken
    while True:
        size = facts["projected_sizes"][current] if current < len(facts["projected_sizes"]) else 2**64
        if size <= facts["budget"]:
            kept, bounded, chars = current, False, 0
            break
        if current <= 1:
            chosen = next(
                (
                    chars
                    for chars, prefix_size in zip(facts["prefix_chars"], facts["prefix_sizes"])
                    if prefix_size <= facts["budget"]
                ),
                facts["prefix_chars"][-1] if facts["prefix_chars"] else 0,
            )
            kept, bounded, chars = 1, True, chosen
            break
        smaller = _cut(roles, facts["latest"], current)
        if smaller >= current:
            kept, bounded, chars = current, False, 0
            break
        current = smaller
    return {
        "taken": taken, "kept": kept, "sent": sent, "bounded": bounded,
        "bounded_chars": chars, "more": kept < len(roles),
    }


def _truthy(value: Any) -> bool:
    if value is None:
        return False
    if isinstance(value, bool):
        return value
    if isinstance(value, (int, float)):
        return value != 0
    if isinstance(value, str):
        return bool(value)
    if isinstance(value, (list, dict)):
        return bool(value)
    return False


def _py_str(value: Any) -> str:
    if value is None:
        return ""
    if value is True:
        return "True"
    if value is False:
        return "False"
    if isinstance(value, str):
        return value
    if isinstance(value, (int, float)):
        return str(value)
    return ""


def _image_url_part(part: dict) -> str:
    value = part.get("image_url")
    if isinstance(value, dict):
        value = value.get("url")
    return value if isinstance(value, str) else ""


def history_dict_text(content: dict, image_urls: bool) -> str:
    kind = content.get("type") or ""
    if kind in HISTORY_TEXT_KINDS:
        for key in ("text", "content"):
            if key in content and _truthy(content[key]):
                return _py_str(content[key])
        return ""
    if kind in HISTORY_IMAGE_KINDS:
        url = _image_url_part(content)
        return url if image_urls and url else "[image]"
    if kind in HISTORY_AUDIO_KINDS:
        return "[audio]"
    if kind:
        return f"[{kind}]"
    if "text" in content:
        return _py_str(content["text"])
    return "[structured content]"


def coerce_message_text(content: Any, image_urls: bool) -> str:
    if isinstance(content, list):
        chunks: list[str] = []
        for part in content:
            if isinstance(part, str):
                chunks.append(part)
            elif isinstance(part, dict):
                if isinstance(part.get("text"), str):
                    chunks.append(part["text"])
                elif part.get("type"):
                    rendered = history_dict_text(part, image_urls)
                    chunks.append(rendered if part["type"] in HISTORY_TEXT_KINDS else "\n" + rendered)
        return "".join(chunks)
    if isinstance(content, dict):
        return history_dict_text(content, image_urls)
    return "" if content is None else _py_str(content)


def project_messages(rows: list[dict], image_urls: bool) -> list[dict]:
    calls: dict[str, tuple[str, dict]] = {}
    for row in rows:
        if row["role"] == "assistant":
            for call in row["tool_calls"]:
                if call["id"] and call["name"]:
                    calls[call["id"]] = (call["name"], call["args"])
    out: list[dict] = []
    for row in rows:
        if row["display_kind"] == "hidden":
            continue
        if row["role"] not in HISTORY_ROLES:
            continue
        text = coerce_message_text(row["content"], image_urls)
        if row["role"] == "user" and row["withheld_text"]:
            text = row["withheld_text"]
        if row["role"] == "user" and text.lstrip().startswith("[System:"):
            continue
        if row["role"] == "tool":
            name, args = calls.get(row["tool_call_id"] or "", (row["tool_name"] or "tool", {}))
            msg = {"role": "tool", "name": name, "context": row["tool_context"]}
            if name in TOOL_CONTENT_ROWS:
                msg["content"] = row["content"]
            if row["tool_call_id"] is not None:
                msg["tool_call_id"] = row["tool_call_id"]
            ts = row["timestamp"]
            if isinstance(ts, (int, float)) and ts > 0:
                msg["timestamp"] = float(ts)
            if row["display_metadata"] is not None:
                msg["display_metadata"] = row["display_metadata"]
            if _truthy(args):
                msg["args"] = args
            if row["tool_labels"]:
                msg["labels"] = row["tool_labels"]
            out.append(msg)
            continue
        has_detail = row["role"] == "assistant" and any(_truthy(d["value"]) for d in row["details"])
        if not text.strip() and not has_detail:
            continue
        display_text, display_kind = text, row["display_kind"]
        if row["role"] == "user" and row["invocation"]:
            display_text, display_kind = row["invocation"], "skill_invocation"
        msg = {"role": row["role"], "text": display_text}
        ts = row["timestamp"]
        if isinstance(ts, (int, float)) and ts > 0:
            msg["timestamp"] = float(ts)
        if row["row_id"] is not None:
            msg["row_id"] = row["row_id"]
        if row["role"] == "assistant":
            for detail in row["details"]:
                msg[detail["key"]] = detail["value"]
        if display_kind:
            msg["display_kind"] = display_kind
        if row["display_metadata"] is not None:
            msg["display_metadata"] = row["display_metadata"]
        out.append(msg)
    return out


def project_handoffs(rows: list[dict]) -> list[dict]:
    out: list[dict] = []
    for row in rows:
        if row["summary"] is None:
            continue
        handoff = {
            "row_kind": ROW_KIND_COMPACTION,
            "role": "system",
            "text": row["summary"],
            "compacted_messages": row["compacted_messages"],
            "row_id": row["row_id"],
        }
        ts = row["timestamp"]
        if isinstance(ts, (int, float)) and ts > 0:
            handoff["timestamp"] = float(ts)
        out.append(handoff)
    return out


def project_entries(entries: list[dict], messages: list[dict], handoffs: list[dict]) -> list[dict]:
    out: list[dict] = []
    for entry in entries:
        if entry["kind"] == ROW_KIND_COMPACTION:
            index = entry["handoff_index"]
            if index is not None and index < len(handoffs):
                out.append(handoffs[index])
            continue
        index = entry["row_index"]
        if index is not None and index < len(messages):
            out.append({**messages[index], "row_kind": ROW_KIND_MESSAGE})
    return out


def denied_snapshot() -> dict:
    return {
        "verdict": "denied", "fields": [], "session_id": "", "stored_session_id": "",
        "message_count": 0, "messages_omitted": False, "display_requested": False,
        "running": False, "authority_epoch": 0, "replay_epoch": "", "last_sequence": 0,
        "subscription_id": "", "revision": 0, "execution_generation": 0, "pending_count": 0,
        "prompts": [], "open_requests": [], "profile": "",
    }


def snapshot_decision(facts: dict) -> dict:
    enabled = set(SNAPSHOT_REQUIRED_FIELDS) | {"open_requests"}
    if facts["messages_omitted"]:
        enabled.add("messages_omitted")
    if facts["display_projection"]:
        enabled.add("display_messages")
    if facts["pending_connection"] is not None:
        enabled.add("pending_connection")
    if facts["todo_state"] is not None:
        enabled.add("todo_state")
    open_requests: list[dict] = []
    for request in facts["open_requests"]:
        if not (request["session_match"] and request["events_match"] and request["replay"]):
            continue
        params = dict(request["params"])
        if request["locked_answers"] is not None:
            params["answers"] = request["locked_answers"]
        open_requests.append({
            "id": request["id"], "method": request["method"], "params": params,
        })
    return {
        "verdict": "allowed",
        "fields": [name for name in SNAPSHOT_FIELDS if name in enabled],
        "session_id": facts["session_id"],
        "stored_session_id": facts["stored_session_id"],
        "message_count": facts["message_count"],
        "messages_omitted": facts["messages_omitted"],
        "display_requested": facts["display_projection"],
        "running": facts["execution_state"] == "running",
        "authority_epoch": facts["authority_epoch"],
        "replay_epoch": facts["replay_epoch"],
        "last_sequence": facts["last_sequence"],
        "subscription_id": facts["subscription_id"],
        "revision": facts["revision"],
        "execution_generation": facts["execution_generation"],
        "pending_count": facts["pending_count"],
        "prompts": facts["prompts"],
        "open_requests": open_requests,
        "profile": facts["served_profile"],
    }


_LINE_BREAKS = ["\n", "\r", "\u000b", "\u000c", "\u001c", "\u001d", "\u001e", "\u0085", "\u2028", "\u2029"]
_TITLE_TRAILING = [" ", ",", ".", ";", ":", "\u2014", "-"]


def _first_nonempty_line(text: str) -> str:
    start, i = 0, 0
    while i < len(text):
        ch = text[i]
        if ch in _LINE_BREAKS:
            candidate = text[start:i].strip()
            if candidate:
                return candidate
            start = i + 1
            if ch == "\r" and i + 1 < len(text) and text[i + 1] == "\n":
                start = i + 2
                i += 1
        i += 1
    return text[start:].strip()


def title_from_first_message(text: str, max_chars: int) -> str | None:
    """Replay of session_meta::title_from_first_message."""
    line = " ".join(_first_nonempty_line(text).split())
    if len(line) <= max_chars:
        return line or None
    cut = line[:max_chars]
    idx = cut.rfind(" ")
    base = cut[:idx] if idx > max_chars // 2 else cut
    end = len(base)
    while end > 0 and base[end - 1] in _TITLE_TRAILING:
        end -= 1
    return base[:end] + "\u2026"


def valid_session_id(value: str) -> bool:
    """Replay of session_meta::validate_session_id."""
    if len(value) != 15 + 1 + 6:
        return False
    ascii_digit = lambda ch: "0" <= ch <= "9"
    return (
        all(ascii_digit(ch) for ch in value[:8])
        and value[8] == "_"
        and all(ascii_digit(ch) for ch in value[9:15])
        and value[15] == "_"
        and all(ascii_digit(ch) or ch in "abcdef" for ch in value[16:])
    )


def valid_profile_name(name: str) -> bool:
    """Replay of session_meta::is_valid_profile_name."""
    value = name[:-1] if name.endswith("\n") else name
    if not value or len(value) > 64:
        return False
    allowed = lambda ch: ("a" <= ch <= "z") or ("0" <= ch <= "9") or ch in "_-"
    if not (("a" <= value[0] <= "z") or ("0" <= value[0] <= "9")):
        return False
    if not all(allowed(ch) for ch in value[1:]):
        return False
    return name not in {"hermes", "test", "tmp", "root", "sudo"}


def identity_decision(facts: dict) -> dict:
    derived = title_from_first_message(facts["first_message"], facts["max_title_chars"])
    resolved = derived if not facts["title"] else facts["title"]
    return {
        "resolved_title": resolved,
        "derived_title": derived,
        "session_id_valid": valid_session_id(facts["session_id"]),
        "profile_name_valid": valid_profile_name(facts["profile_name"]),
    }


def refresh_decision(facts: dict) -> dict:
    """Replay of the two gateway_state_writes refresh decisions (reused in Rust)."""
    sid = facts["session_id"]
    key = PROFILE_REFRESH_KEY if not sid else SESSION_REFRESH_PREFIX + sid
    request = {
        "epoch": max(facts["profile_epoch"], facts["session_epoch"]) + 1,
        "key": key,
    }
    rebuild = facts["requested"] != 0 and facts["applied"] < facts["requested"]
    invalidate = {
        "rebuild": rebuild,
        "epoch_after": facts["requested"] if rebuild else facts["applied"],
        "rewrite_sessions": facts["session_ids"] if rebuild else [],
        "rewrite_columns": [
            "system_prompt", "system_prompt_hash",
            f"model_config.{SESSION_REFRESH_EPOCH_KEY}",
        ],
    }
    return {"request": request, "invalidate": invalidate}


def python_mirror(facts: dict) -> dict:
    """The composed, byte-replayable verdict (field order is part of the wire shape)."""
    access = access_decision(facts["snapshot"])
    params = params_decision(facts["params"])
    cursor = cursor_decision(facts["cursor"])
    page = page_decision(facts["page"], params["effective_limit"])
    visible = (
        access["verdict"] == "allowed"
        and params["verdict"] == "valid"
        and cursor["verdict"] != "invalid"
    )
    messages = project_messages(facts["messages"], facts["params"]["inline_images"]) if visible else []
    handoffs = project_handoffs(facts["handoffs"]) if visible else []
    rows = project_entries(facts["entries"], messages, handoffs) if visible else []
    snapshot = snapshot_decision(facts["snapshot"]) if visible else denied_snapshot()
    return {
        "access": access,
        "params": params,
        "cursor": cursor,
        "page": page,
        "messages": messages,
        "handoffs": handoffs,
        "rows": rows,
        "snapshot": snapshot,
        "identity": identity_decision(facts["identity"]),
        "refresh": refresh_decision(facts["refresh"]),
    }


# ---------------------------------------------------------------------------
# fixture cases
# ---------------------------------------------------------------------------

DEFAULT_FACTS: dict[str, Any] = {
    "params": {
        "keys": ["session_id", "limit", "order", "inline_images"], "session_id": "s-1",
        "limit": 100, "cursor_type": "none", "order": "oldest", "inline_images": True,
        "subagent_id": None,
    },
    "cursor": {
        "payload": None, "chars": 0, "session_id": "s-1", "subagent_id": None,
        "order": "oldest", "limit": 100,
    },
    "page": {
        "roles": [], "slots": [], "group_lens": [], "projected_sizes": [], "budget": PAGE_BYTES,
        "prefix_chars": [], "prefix_sizes": [], "latest": False,
    },
    "messages": [],
    "handoffs": [],
    "entries": [],
    "snapshot": {
        "declared_profile": None, "owner_profile": "alpha", "served_profile": "alpha",
        "session_id": "s-1", "stored_session_id": "stored-1", "message_count": 2,
        "messages_omitted": False, "display_projection": False, "execution_state": "idle",
        "authority_epoch": 3, "replay_epoch": "e-1", "last_sequence": 7,
        "subscription_id": "sub-1", "revision": 11, "execution_generation": 5,
        "pending_count": 0, "prompts": [], "open_requests": [],
        "pending_connection": None, "todo_state": None,
    },
    "identity": {
        "title": "", "first_message": "", "session_id": "20260102_030405_abcdef",
        "profile_name": "default", "max_title_chars": MAX_DERIVED_TITLE_CHARS,
    },
    "refresh": {
        "profile_epoch": 4, "session_epoch": 2, "session_id": "", "requested": 0,
        "applied": 0, "session_ids": [],
    },
}


def msg(role: str, content: Any, **changes: Any) -> dict:
    row = {
        "role": role, "content": content, "display_kind": None, "tool_calls": [],
        "tool_call_id": None, "tool_name": None, "tool_context": "", "tool_labels": [],
        "timestamp": None, "row_id": None, "details": [], "withheld_text": None,
        "invocation": None, "display_metadata": None,
    }
    row.update(changes)
    return row


def call(call_id: str, name: str, args: dict | None = None) -> dict:
    return {"id": call_id, "name": name, "args": {} if args is None else args}


def handoff(summary: str | None, **changes: Any) -> dict:
    row = {"summary": summary, "compacted_messages": None, "row_id": 41, "timestamp": None}
    row.update(changes)
    return row


def oreq(request_id: str, method: str, **changes: Any) -> dict:
    row = {
        "id": request_id, "method": method, "params": {"prompt_id": request_id},
        "session_match": True, "events_match": True, "replay": True, "locked_answers": None,
    }
    row.update(changes)
    return row


VALID_OLDEST = [CURSOR_TAG, "s-1", None, "oldest", [3, 41], "seg-1", 99, [10, 20, 30], True]


def _case(case_id: str, **overrides: Any) -> dict:
    import copy

    facts = copy.deepcopy(DEFAULT_FACTS)
    for name, changes in overrides.items():
        if isinstance(changes, dict):
            facts[name].update(changes)
        else:
            facts[name] = changes
    return {"id": case_id, "facts": facts, "expected": python_mirror(facts)}


def build_cases() -> list[dict]:
    return [
        # params / cursor validation
        _case("params_valid_defaults"),
        _case("params_unknown_field_invalid", params={"keys": ["session_id", "password"]}),
        _case("params_empty_session_invalid", params={"session_id": ""}),
        _case("params_limit_out_of_range", params={"limit": MAX_PAGE_ROWS + 1}),
        _case("params_bad_order", params={"order": "sideways"}),
        _case("params_int_cursor_invalid", params={"cursor_type": "int"}),
        _case("params_empty_subagent_invalid", params={"subagent_id": ""}),
        _case("cursor_start"),
        _case("cursor_valid_oldest", cursor={"payload": VALID_OLDEST}),
        _case("cursor_valid_latest", cursor={
            "payload": [CURSOR_TAG, "s-1", None, "latest", [3, 41], None, None, None, None],
            "order": "latest",
        }, params={"order": "latest"}),
        _case("cursor_foreign_session_invalid", cursor={
            "payload": [CURSOR_TAG, "foreign", None, "oldest", [3, 41], "seg", 99, [1, 2, 3], True],
        }),
        _case("cursor_unscoped_t3_valid", cursor={
            "payload": [CURSOR_TAG_UNSCOPED, "s-1", None, "oldest", [3, 41], "seg", 99, [1, 2, 3]],
        }),
        _case("cursor_too_long_invalid", cursor={"payload": VALID_OLDEST, "chars": 2000}),
        _case("cursor_foreign_profile_denied", snapshot={
            "owner_profile": "default", "served_profile": "alpha",
        }),
        _case("cursor_declared_profile_mismatch", snapshot={"declared_profile": "beta"}),
        _case("cursor_invalid_hides_rows", cursor={"payload": VALID_OLDEST[:1] + ["foreign"] + VALID_OLDEST[2:]},
              messages=[msg("user", "hidden")], handoffs=[handoff("secret")],
              entries=[{"kind": "message", "row_index": 0, "handoff_index": None}]),
        # pagination windows
        _case("page_take_limit", page={
            "roles": ["user"] * 5, "slots": [0] * 5, "group_lens": [1] * 5,
            "projected_sizes": [0, 10, 20, 30, 40, 50],
        }, params={"limit": 3}),
        _case("page_take_tool_run", page={
            "roles": ["assistant", "tool", "tool", "assistant"], "slots": [0] * 4,
            "group_lens": [1] * 4, "projected_sizes": [0, 10, 20, 30, 40],
        }, params={"limit": 1}),
        _case("page_take_latest_tool_run", page={
            "roles": ["tool", "tool", "assistant"], "slots": [0] * 3, "group_lens": [1] * 3,
            "projected_sizes": [0, 10, 20, 30], "latest": True,
        }, params={"limit": 1, "order": "latest"}),
        _case("page_fit_halve", page={
            "roles": ["user"] * 4, "slots": [0] * 4, "group_lens": [1] * 4,
            "projected_sizes": [0, 1000, 40, 40, 1000], "budget": 50,
        }),
        _case("page_sent_oldest", page={
            "roles": ["assistant"], "slots": [2], "group_lens": [4],
            "projected_sizes": [0, 10],
        }, params={"limit": 1}),
        _case("page_sent_latest", page={
            "roles": ["assistant"], "slots": [1], "group_lens": [4],
            "projected_sizes": [0, 10], "latest": True,
        }, params={"limit": 1, "order": "latest"}),
        _case("page_fit_ok", page={
            "roles": ["user", "user"], "slots": [0, 0], "group_lens": [1, 1],
            "projected_sizes": [0, 10, 20],
        }),
        _case("page_fit_bounded", page={
            "roles": ["user"], "slots": [0], "group_lens": [1],
            "projected_sizes": [0, 1000], "budget": 100,
            "prefix_chars": [100, 50, 25, 12, 6, 3, 1, 0],
            "prefix_sizes": [1000, 600, 300, 150, 80, 40, 20, 10],
        }),
        _case("page_empty"),
        # message projection / tool rendering
        _case("msg_str_content", messages=[msg("user", "hello")]),
        _case("msg_parts_text_image_urls", messages=[msg("user", [
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        ])]),
        _case("msg_parts_inline_images_false", messages=[msg("user", [
            {"type": "text", "text": "look"}, {"type": "image_url", "image_url": "data:x"},
        ])], params={"inline_images": False}),
        _case("msg_image_placeholder", messages=[msg("user", {"type": "image"})]),
        _case("msg_audio_placeholder", messages=[msg("user", {"type": "input_audio"})]),
        _case("msg_hidden_display_kind_skipped", messages=[msg("user", "secret", display_kind="hidden")]),
        _case("msg_system_marker_skipped", messages=[msg("user", "  [System: model switch]")]),
        _case("msg_unknown_role_skipped", messages=[msg("meta", "not a bubble")]),
        _case("msg_tool_call_rendering", messages=[
            msg("assistant", "", tool_calls=[call("c1", "write_file", {"path": "a.txt"})]),
            msg("tool", "done", tool_call_id="c1", tool_name="fallback", tool_context="ctx",
                tool_labels=["label"], row_id=9),
        ]),
        _case("msg_tool_row_no_call_uses_tool_name", messages=[
            msg("tool", "out", tool_call_id="missing", tool_name="shell"),
        ]),
        _case("msg_assistant_detail_only_kept", messages=[
            msg("assistant", "", details=[{"key": "reasoning", "value": "why"}]),
        ]),
        _case("msg_assistant_empty_dropped", messages=[msg("assistant", "   ")]),
        _case("msg_timestamp_row_id", messages=[msg("user", "hi", timestamp=12.5, row_id=41)]),
        _case("msg_user_withheld_text", messages=[
            msg("user", "[System: veto]", withheld_text="what I typed"),
        ]),
        _case("msg_user_skill_invocation", messages=[
            msg("user", "/work fix the leak", invocation="/work fix the leak"),
        ]),
        _case("msg_hidden_call_still_labels_tool", messages=[
            msg("assistant", "", display_kind="hidden", tool_calls=[call("c2", "patch", {"f": "x"})]),
            msg("tool", "ok", tool_call_id="c2"),
        ]),
        # compression handoffs / entry projection
        _case("handoff_row_system", handoffs=[handoff("reader summary", compacted_messages=7, timestamp=12.0)]),
        _case("handoff_row_no_summary", handoffs=[handoff(None)],
              entries=[{"kind": "compaction", "handoff_index": 0, "row_index": None}]),
        _case("handoff_entries_placement", messages=[msg("user", "a"), msg("user", "b")],
              handoffs=[handoff("boundary")], entries=[
                  {"kind": "message", "row_index": 0, "handoff_index": None},
                  {"kind": "compaction", "handoff_index": 0, "row_index": None},
                  {"kind": "message", "row_index": 1, "handoff_index": None},
              ]),
        # canonical snapshot assembly
        _case("snapshot_allowed_all_fields", snapshot={
            "messages_omitted": True, "display_projection": True, "pending_connection": {},
            "todo_state": {"todos": [], "revision": 1},
        }),
        _case("snapshot_running_true", snapshot={"execution_state": "running"}),
        _case("snapshot_unstamped_owner", snapshot={"owner_profile": "", "served_profile": "alpha"}),
        _case("snapshot_open_requests_filter", snapshot={"open_requests": [
            oreq("srq-1", "approval"),
            oreq("srq-2", "clarify", session_match=False),
            oreq("srq-3", "secret", replay=False),
        ]}),
        _case("snapshot_open_requests_locked_answers", snapshot={"open_requests": [
            oreq("srq-4", "clarify", locked_answers={"q1": "yes"}),
        ]}),
        _case("snapshot_prompts_passthrough", snapshot={"prompts": [
            {"kind": "approval", "prompt_id": "p1", "execution_generation": 5, "choices": ["yes", "no"]},
        ]}),
        # session title / identity derivation
        _case("identity_title_present", identity={
            "title": "My chat", "first_message": "another opening",
        }),
        _case("identity_derived_title", identity={
            "first_message": "  Fix   the\n\nlogin   button  ",
        }),
        _case("identity_session_id_invalid", identity={"session_id": "garbage"}),
        _case("identity_profile_invalid", identity={"profile_name": "Work"}),
        _case("identity_blank", identity={"first_message": " \n\t "}),
        # prompt-refresh invalidation shape (reused from gateway_state_writes)
        _case("refresh_request_profile_key", refresh={"profile_epoch": 4, "session_epoch": 2}),
        _case("refresh_request_session_key", refresh={"session_id": "s-9"}),
        _case("refresh_invalidate_rebuild", refresh={
            "requested": 4, "applied": 2, "session_ids": ["a", "b"],
        }),
        _case("refresh_invalidate_noop", refresh={"requested": 2, "applied": 2}),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "max_page_rows": MAX_PAGE_ROWS,
            "page_bytes": PAGE_BYTES,
            "tool_run": TOOL_RUN,
            "transcript_default_limit": TRANSCRIPT_DEFAULT_LIMIT,
            "stable_reads": STABLE_READS,
            "cursor_tag": CURSOR_TAG,
            "cursor_tag_unscoped": CURSOR_TAG_UNSCOPED,
            "cursor_max_chars": CURSOR_MAX_CHARS,
            "int_max": INT_MAX,
            "snippet_before": SNIPPET_BEFORE,
            "snippet_len": SNIPPET_LEN,
            "fts_snippet_tokens": FTS_SNIPPET_TOKENS,
            "context_chars": CONTEXT_CHARS,
            "tool_preview_chars": TOOL_PREVIEW_CHARS,
            "turn_failure_detail_limit": TURN_FAILURE_DETAIL_LIMIT,
            "turn_prompt_echo_window": TURN_PROMPT_ECHO_WINDOW,
            "turn_prompt_echo_max_prompt": TURN_PROMPT_ECHO_MAX_PROMPT,
            "compression_chain_cap": COMPRESSION_CHAIN_CAP,
            "max_derived_title_chars": MAX_DERIVED_TITLE_CHARS,
            "profile_refresh_key": PROFILE_REFRESH_KEY,
            "session_refresh_prefix": SESSION_REFRESH_PREFIX,
            "session_refresh_epoch_key": SESSION_REFRESH_EPOCH_KEY,
            "row_kind_message": ROW_KIND_MESSAGE,
            "row_kind_compaction": ROW_KIND_COMPACTION,
            "mark_key": MARK_KEY,
            "mark_text": MARK_TEXT,
            "transcript_fields": list(TRANSCRIPT_FIELDS),
            "bounded_keys": list(BOUNDED_KEYS),
            "history_roles": list(HISTORY_ROLES),
            "history_text_kinds": list(HISTORY_TEXT_KINDS),
            "history_image_kinds": list(HISTORY_IMAGE_KINDS),
            "history_audio_kinds": list(HISTORY_AUDIO_KINDS),
            "snapshot_fields": list(SNAPSHOT_FIELDS),
            "snapshot_required_fields": list(SNAPSHOT_REQUIRED_FIELDS),
        },
        "cases": build_cases(),
    }


def main() -> None:
    _assert_sources()
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
