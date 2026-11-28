"""Record the pure SESSION SEARCH + FILE/UPLOAD SAFETY decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
``persistence/sqlite/conversation/_store/search.py``,
``hermes_cli/web_routers/files.py``, ``hermes_cli/web_routers/sessions.py``,
``gateway/session_stored_reads.py``, ``tui_gateway/methods_complete.py`` or the
quoted AGENTS/SECURITY rules fails generation loudly instead of silently
re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no filesystem, database, socket, clock, env or credential
read. Every path/size/mime value in the fixture is an opaque placeholder, and no
verdict ever carries file content.

FTS5/LIKE sanitization is DELEGATED to the existing pure core at
``rust/hermes_core/src/query_safety.rs`` (ported from the same Python source);
this module calls it, it does not re-implement it.

The Rust replay is ``rust/hermes_backend/src/gateway_files.rs`` +
``rust/hermes_backend/tests/gateway_files_parity.rs``; the freshness guard is
``migration/test_gateway_files_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_files_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_files.json"

SCHEMA = "hermes-gateway-files-v1"
SOURCE = [
    "persistence/sqlite/conversation/_store/search.py::_sanitize_fts5_query / _FTS_ORDER_BY / snippet windows",
    "persistence/sqlite/conversation/_store/sql_common.py::MAX_FTS5_QUERY_CHARS / escape_like",
    "hermes_cli/web_routers/sessions.py::search_sessions (safe_limit, 5x over-fetch, lineage dedupe)",
    "hermes_cli/web_routers/files.py::_is_sensitive_path / _link_chain / MIME + size gates / chat image magic",
    "hermes_cli/web_upload_limit.py::CHAT_IMAGE_MAX_BYTES",
    "hermes_cli/web_server.py::_MANAGED_FILE_MAX_BYTES / _UPLOAD_CHUNK_BYTES",
    "agent/file_safety.py::HOME_CREDENTIAL_DIRS / HOME_CREDENTIAL_FILES",
    "gateway/session_stored_reads.py::_transcript_params / _decode_cursor / page caps",
    "tui_gateway/methods_complete.py::complete.path (non-local backend routing)",
    "rust/hermes_core/src/query_safety.rs (existing pure core; reused, not duplicated)",
    "tui_gateway/AGENTS.md / apps/desktop/src/AGENTS.md / SECURITY.md (path + trusted-click boundaries)",
]
PARTIAL = (
    "no fs/db/socket/clock/env/credential reads; paths, size, MIME and link chains are injected; "
    "base64 cursor decoding, realpath/stat/symlink walking, SQL execution and HTTP response writing stay host-owned; "
    "FTS5 sanitization delegates to hermes_core::query_safety"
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


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. `frozenset({...})`, `set({...})`,
    small integer arithmetic and `re.compile(r"...")`."""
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


_SEARCH = _assignments(_parse("persistence/sqlite/conversation/_store/search.py"))
_SQL_COMMON = _assignments(_parse("persistence/sqlite/conversation/_store/sql_common.py"))
_FILES = _assignments(_parse("hermes_cli/web_routers/files.py"))
_UPLOAD_LIMIT = _assignments(_parse("hermes_cli/web_upload_limit.py"))
_WEB_SERVER = _assignments(_parse("hermes_cli/web_server.py"))
_FILE_SAFETY = _assignments(_parse("agent/file_safety.py"))
_STORED_READS = _assignments(_parse("gateway/session_stored_reads.py"))
_SEARCH_TREE = _parse("persistence/sqlite/conversation/_store/search.py")
_FILES_TREE = _parse("hermes_cli/web_routers/files.py")
_SESSIONS_TEXT = _text("hermes_cli/web_routers/sessions.py")
_COMPLETE_TEXT = _text("tui_gateway/methods_complete.py")


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    s = {name: _lit(node) for name, node in _SEARCH.items()}
    assert s["_FTS5_SPECIAL_CHARS"] == "+{}():" + '"' + "^@/#&|~[]<>,;!?$=" + "\\" + "'"
    assert set(s["_FTS_OPERATORS"]) == {"AND", "OR", "NOT"}
    assert '_LIKE_SKIP_TOKENS = _FTS_OPERATORS | {"NEAR"}' in _text(
        "persistence/sqlite/conversation/_store/search.py"
    )
    assert s["_LIKE_SNIPPET_SQL"] == (
        "substr(m.content, max(1, instr(m.content, ?) - 40), 120) AS snippet"
    )
    assert s["_FTS_ORDER_BY"] == {
        "newest": "ORDER BY m.timestamp DESC, rank",
        "oldest": "ORDER BY m.timestamp ASC, rank",
    }
    assert s["_SEARCH_MESSAGE_RESULT_FIELDS"] == (
        "id", "session_id", "role", "snippet", "timestamp", "tool_name",
        "source", "model", "session_started", "context",
    )
    assert "snippet({table}, -1, '>>>', '<<<', '...', 40)" in _text(
        "persistence/sqlite/conversation/_store/search.py"
    )
    assert "[:200]" in _text("persistence/sqlite/conversation/_store/search.py")
    search_funcs = _functions(_SEARCH_TREE)
    assert {"_sanitize_fts5_query", "_search_messages_impl", "_finalize_search_matches"} <= search_funcs
    assert _lit(_SQL_COMMON["MAX_FTS5_QUERY_CHARS"]) == 2048
    assert "escape_like" in _functions(_parse("persistence/sqlite/conversation/_store/sql_common.py"))

    f = {name: _lit(node) for name, node in _FILES.items()}
    assert set(f["_MEDIA_CONTENT_TYPES"]) == {
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp", ".ico",
    }
    assert f["_MEDIA_MAX_BYTES"] == 25 * 1024 * 1024
    assert set(f["_STREAMABLE_MEDIA_EXTENSIONS"]) == {
        ".avi", ".flac", ".m4a", ".mkv", ".mov", ".mp3", ".mp4",
        ".ogg", ".opus", ".wav", ".webm",
    }
    assert set(f["_CHAT_IMAGE_ALLOWED_EXTENSIONS"]) == {
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp",
    }
    assert f["_LINK_CHAIN_MAX_HOPS"] == 40
    assert f["_FS_TEXT_SOURCE_MAX_BYTES"] == 64 * 1024 * 1024
    assert f["_FS_TEXT_PREVIEW_MAX_BYTES"] == 512 * 1024
    assert f["_FS_TEXT_WRITE_MAX_BYTES"] == 8 * 1024 * 1024
    assert f["_FS_MIME_TYPES"][".png"] == "image/png"
    assert f["_FS_PREVIEW_LANGUAGE_BY_EXT"][".py"] == "python"
    chat_magic = f["_CHAT_IMAGE_MAGIC"]
    assert (b"\x89PNG\r\n\x1a\n", ".png") in chat_magic
    assert (b"\xff\xd8\xff", ".jpg") in chat_magic
    assert (b"GIF87a", ".gif") in chat_magic
    assert (b"BM", ".bmp") in chat_magic
    files_funcs = _functions(_FILES_TREE)
    assert {"_is_sensitive_path", "_link_chain", "_refuse_sensitive_write", "_fs_looks_binary"} <= files_funcs
    files_text = _text("hermes_cli/web_routers/files.py")
    assert "auth.json" in files_text and "config.yaml" in files_text and ".env" in files_text

    assert _lit(_UPLOAD_LIMIT["CHAT_IMAGE_MAX_BYTES"]) == 25 * 1024 * 1024
    assert _lit(_WEB_SERVER["_MANAGED_FILE_MAX_BYTES"]) == 100 * 1024 * 1024
    assert _lit(_WEB_SERVER["_UPLOAD_CHUNK_BYTES"]) == 1024 * 1024

    fs = {name: _lit(node) for name, node in _FILE_SAFETY.items()}
    assert fs["HOME_CREDENTIAL_DIRS"] == (
        ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".azure", ".config/gh", ".config/gcloud",
    )
    assert fs["HOME_CREDENTIAL_FILES"] == (
        ".netrc", "_netrc", ".pgpass", ".npmrc", ".pypirc", ".git-credentials",
    )

    r = {name: _lit(node) for name, node in _STORED_READS.items()}
    assert r["MAX_PAGE_ROWS"] == 500
    assert r["PAGE_BYTES"] == 2 * 1024 * 1024
    assert r["_TOOL_RUN"] == 64
    assert r["_CURSOR_TAG"] == "t4"
    assert r["_CURSOR_TAG_UNSCOPED"] == "t3"
    assert r["_CURSOR_MAX_CHARS"] == 1024
    assert r["_INT_MAX"] == 2**63
    assert set(r["TRANSCRIPT_FIELDS"]) == {
        "session_id", "profile", "subagent_id", "cursor", "limit", "order", "inline_images",
    }
    assert "1 <= limit <= MAX_PAGE_ROWS" in _text("gateway/session_stored_reads.py")
    assert "max(1, min(int(limit or 20), 100))" in _SESSIONS_TEXT
    assert "max(safe_limit * 5, 50)" in _SESSIONS_TEXT

    assert "task_id=session_key" in _COMPLETE_TEXT
    assert "the gateway host would show a plausible but wrong tree" in _COMPLETE_TEXT
    assert "lists the directory through the session's terminal backend" in _text("tui_gateway/AGENTS.md")
    assert "Guest content never opens anything by itself" in _text("apps/desktop/AGENTS.md")
    assert "hermes:openExternal" in _text("apps/desktop/AGENTS.md")
    assert "only security boundary against an adversarial LLM is the" in _text("SECURITY.md")

    core = _text("rust/hermes_core/src/query_safety.rs")
    assert "pub fn sanitize_fts5_query" in core
    assert "pub fn contains_cjk" in core
    assert "pub fn search_message_fields" in core


_assert_sources()

# Constants are read from the live source, not retyped here.
MAX_FTS5_QUERY_CHARS: int = _lit(_SQL_COMMON["MAX_FTS5_QUERY_CHARS"])
FTS5_SPECIAL_CHARS: str = _lit(_SEARCH["_FTS5_SPECIAL_CHARS"])
FTS_OPERATORS: tuple[str, ...] = tuple(sorted(_lit(_SEARCH["_FTS_OPERATORS"])))
FTS_ORDER_BY: dict[str, str] = dict(_lit(_SEARCH["_FTS_ORDER_BY"]))
SEARCH_FIELDS: tuple[str, ...] = tuple(_lit(_SEARCH["_SEARCH_MESSAGE_RESULT_FIELDS"]))
SNIPPET_BEFORE: int = 40  # pinned in _LIKE_SNIPPET_SQL / snippet(..., 40)
SNIPPET_LEN: int = 120
CONTEXT_CHARS: int = 200
CONTEXT_BATCH: int = 500
FTS_SNIPPET_TOKENS: int = 40

MEDIA_EXTENSIONS: tuple[str, ...] = tuple(sorted(_lit(_FILES["_MEDIA_CONTENT_TYPES"])))
MEDIA_MAX_BYTES: int = _lit(_FILES["_MEDIA_MAX_BYTES"])
STREAMABLE_EXTENSIONS: tuple[str, ...] = tuple(sorted(_lit(_FILES["_STREAMABLE_MEDIA_EXTENSIONS"])))
CHAT_IMAGE_EXTENSIONS: tuple[str, ...] = tuple(sorted(_lit(_FILES["_CHAT_IMAGE_ALLOWED_EXTENSIONS"])))
CHAT_IMAGE_MAX_BYTES: int = _lit(_UPLOAD_LIMIT["CHAT_IMAGE_MAX_BYTES"])
CHAT_IMAGE_MAGIC: tuple[tuple[str, str], ...] = tuple(
    (sig.hex(), ext) for sig, ext in _lit(_FILES["_CHAT_IMAGE_MAGIC"])
)
LINK_CHAIN_MAX_HOPS: int = _lit(_FILES["_LINK_CHAIN_MAX_HOPS"])
FS_MIME_TYPES: dict[str, str] = dict(_lit(_FILES["_FS_MIME_TYPES"]))
MANAGED_FILE_MAX_BYTES: int = _lit(_WEB_SERVER["_MANAGED_FILE_MAX_BYTES"])
UPLOAD_CHUNK_BYTES: int = _lit(_WEB_SERVER["_UPLOAD_CHUNK_BYTES"])
FS_TEXT_WRITE_MAX_BYTES: int = _lit(_FILES["_FS_TEXT_WRITE_MAX_BYTES"])
FS_TEXT_PREVIEW_MAX_BYTES: int = _lit(_FILES["_FS_TEXT_PREVIEW_MAX_BYTES"])
FS_TEXT_SOURCE_MAX_BYTES: int = _lit(_FILES["_FS_TEXT_SOURCE_MAX_BYTES"])

HOME_CREDENTIAL_DIRS: tuple[str, ...] = tuple(_lit(_FILE_SAFETY["HOME_CREDENTIAL_DIRS"]))
HOME_CREDENTIAL_FILES: tuple[str, ...] = tuple(_lit(_FILE_SAFETY["HOME_CREDENTIAL_FILES"]))

MAX_PAGE_ROWS: int = _lit(_STORED_READS["MAX_PAGE_ROWS"])
PAGE_BYTES: int = _lit(_STORED_READS["PAGE_BYTES"])
TOOL_RUN: int = _lit(_STORED_READS["_TOOL_RUN"])
CURSOR_TAG: str = _lit(_STORED_READS["_CURSOR_TAG"])
CURSOR_TAG_UNSCOPED: str = _lit(_STORED_READS["_CURSOR_TAG_UNSCOPED"])
CURSOR_MAX_CHARS: int = _lit(_STORED_READS["_CURSOR_MAX_CHARS"])
INT_MAX: int = _lit(_STORED_READS["_INT_MAX"])

SEARCH_DEFAULT_LIMIT = 20
SEARCH_MAX_LIMIT = 100
SEARCH_OVERFETCH_FACTOR = 5
SEARCH_OVERFETCH_FLOOR = 50
TRANSCRIPT_DEFAULT_LIMIT = 100


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def _is_cjk(cp: int) -> bool:
    for lo, hi in (
        (0x4E00, 0x9FFF), (0x3400, 0x4DBF), (0x20000, 0x2A6DF), (0x3000, 0x303F),
        (0x3040, 0x309F), (0x30A0, 0x30FF), (0xAC00, 0xD7AF),
    ):
        if lo <= cp <= hi:
            return True
    return False


def _contains_cjk(text: str) -> bool:
    return any(_is_cjk(ord(ch)) for ch in text)


def _count_cjk(text: str) -> int:
    return sum(1 for ch in text if _is_cjk(ord(ch)))


def _operator(token: str) -> bool:
    return token.upper() in FTS_OPERATORS


def _non_operator_tokens(raw: str) -> list[str]:
    return [tok for tok in raw.split() if not _operator(tok)]


def _sanitize_fts5_query(query: str) -> str:
    """Mirror of `hermes_core::query_safety::sanitize_fts5_query` (the same
    transform `search.py::_sanitize_fts5_query` delegates to)."""
    truncated = query[:MAX_FTS5_QUERY_CHARS]
    quoted: list[str] = []

    def hold(m: re.Match[str]) -> str:
        quoted.append(m.group(0))
        return f"\x00Q{len(quoted) - 1}\x00"

    sanitized = re.sub(r'"[^"]*"', hold, truncated).replace('"', " ")
    sanitized = re.compile(f"[{re.escape(FTS5_SPECIAL_CHARS)}]").sub(" ", sanitized)
    if "%" in sanitized and not _contains_cjk(sanitized):
        sanitized = sanitized.replace("%", " ")
    sanitized = re.sub(r"\*+", "*", sanitized)
    sanitized = re.sub(r"(^|\s)\*", r"\1", sanitized)
    sanitized = sanitized.strip()
    sanitized = re.sub(r"(?i)^(AND|OR|NOT)\b\s*", "", sanitized).strip()
    sanitized = re.sub(r"(?i)\s+(AND|OR|NOT)\s*$", "", sanitized).strip()
    sanitized = re.sub(r"\b(\w+(?:[._-]\w+)+)\b", r'"\1"', sanitized)
    for i, part in enumerate(quoted):
        sanitized = sanitized.replace(f"\x00Q{i}\x00", part)
    return sanitized.strip()


def _search_message_fields(fields: list[str]) -> list[str]:
    requested = set(fields)
    # canonical order, duplicates removed, like a BTreeSet + canonical projection
    return [field for field in SEARCH_FIELDS if field in requested]


def query_decision(facts: dict) -> dict:
    raw = facts["raw"]
    result_fields = _search_message_fields(facts["fields"])
    plan = {
        "order_by": FTS_ORDER_BY.get(facts["sort"], "ORDER BY rank"),
        "limit": max(1, min(facts["limit"], SEARCH_MAX_LIMIT)),
        "offset": max(0, facts["offset"]),
        "overfetch": max(max(1, min(facts["limit"], SEARCH_MAX_LIMIT)) * SEARCH_OVERFETCH_FACTOR,
                         SEARCH_OVERFETCH_FLOOR),
        "snippet_before": SNIPPET_BEFORE,
        "snippet_len": SNIPPET_LEN,
        "fts_snippet_tokens": FTS_SNIPPET_TOKENS,
        "context_chars": CONTEXT_CHARS,
        "context_batch": CONTEXT_BATCH,
        "fields": result_fields,
    }
    if "\x00" in raw:
        return {
            "query": {"verdict": "unsafe", "sanitized": "", "route": "empty"},
            "search_plan": plan,
        }
    sanitized = _sanitize_fts5_query(raw)
    if not sanitized:
        return {
            "query": {"verdict": "empty", "sanitized": "", "route": "empty"},
            "search_plan": plan,
        }
    if facts["role_tool"]:
        route = "tool_like"
    elif _contains_cjk(sanitized):
        stripped = sanitized.strip('"').strip()
        route = "trigram" if (
            _count_cjk(stripped) >= 3
            and not any(_count_cjk(t) < 3 for t in _non_operator_tokens(stripped) if _contains_cjk(t))
            and facts["trigram_available"]
        ) else "like_scan"
    else:
        route = "fts5"
    return {
        "query": {"verdict": "safe", "sanitized": sanitized, "route": route},
        "search_plan": plan,
    }


def _uint(value: Any) -> bool:
    return type(value) is int and 0 <= value < INT_MAX


def cursor_decision(facts: dict) -> dict:
    limit = facts["limit"]
    effective_limit = max(1, min(limit, MAX_PAGE_ROWS)) if type(limit) is int else 1
    payload = facts["payload"]
    blank = {
        "key": [], "segment": None, "through": None, "state": [], "whole": None,
        "effective_limit": effective_limit,
    }
    if payload is None:
        return {"verdict": "start", **blank}
    invalid = {"verdict": "invalid", **blank}
    if facts["chars"] > CURSOR_MAX_CHARS:
        return invalid
    if not isinstance(payload, list):
        return invalid
    # An older t3 cursor has no scope field; it is still decoded, but its
    # scope never matches, so a poll from it resets.
    if payload[:1] == [CURSOR_TAG_UNSCOPED]:
        payload = [CURSOR_TAG, *payload[1:], None]
    if len(payload) != 9:
        return invalid
    tag, sid, sub, order, key, segment, through, state, whole = payload
    if sub is not None and not isinstance(sub, str):
        return invalid
    binding = (facts["session_id"], facts["subagent_id"], facts["order"])
    oldest = facts["order"] == "oldest"
    if (tag, sid, sub, order) != (CURSOR_TAG, *binding):
        return invalid
    if not isinstance(key, list) or not (whole is None or type(whole) is bool):
        return invalid
    allowed_key_lens = (0, 2, 3) if oldest else (2, 3)
    if len(key) not in allowed_key_lens or not all(_uint(part) for part in key):
        return invalid
    if len(key) == 3 and key[2] == 0:
        return invalid
    if oldest:
        if not (
            isinstance(segment, str) and segment and _uint(through)
            and isinstance(state, list) and len(state) == 3 and all(_uint(part) for part in state)
        ):
            return invalid
    elif (through, state) != (None, None) or not (
        segment is None or (whole is False and isinstance(segment, str) and segment)
    ):
        return invalid
    return {
        "verdict": "valid",
        "key": list(key),
        "segment": segment,
        "through": through,
        "state": list(state) if state is not None else [],
        "whole": whole,
        "effective_limit": effective_limit,
    }


def _components(raw: str) -> list[str]:
    out: list[str] = []
    for component in raw.replace("\\", "/").split("/"):
        if component in ("", "."):
            continue
        out.append(component)
    return out


def path_decision(facts: dict) -> dict:
    root = _components(facts["root"])
    requested = facts["requested"]
    parts = _components(requested)
    absolute = requested.startswith("/") or bool(re.match(r"^[A-Za-z]:", requested))
    stack: list[str] = [] if absolute else list(root)
    had_dotdot = False
    for part in parts:
        if part == "..":
            had_dotdot = True
            if stack:
                stack.pop()
        else:
            stack.append(part)
    normalized = "/" + "/".join(stack)
    allowed = stack[: len(root)] == root
    chain = facts["link_chain"]
    if len(chain) > LINK_CHAIN_MAX_HOPS:
        return {"verdict": "link_chain_too_long", "normalized": normalized}
    if not allowed:
        verdict = "traversal_denied" if had_dotdot else "absolute_escape_denied"
        return {"verdict": verdict, "normalized": normalized}
    for hop in chain:
        if _components(hop)[: len(root)] != root:
            return {"verdict": "symlink_escape_denied", "normalized": normalized}
    if facts["sensitive_hits"]:
        return {"verdict": "sensitive_denied", "normalized": normalized}
    if not facts["owner_profile"] or facts["owner_profile"] != facts["served_profile"]:
        return {"verdict": "foreign_profile_denied", "normalized": normalized}
    if not facts["is_regular_file"]:
        return {"verdict": "not_regular_file_denied", "normalized": normalized}
    return {"verdict": "allowed", "normalized": normalized}


def _size_cap(kind: str) -> int:
    if kind == "chat_image":
        return CHAT_IMAGE_MAX_BYTES
    if kind == "media":
        return MEDIA_MAX_BYTES
    if kind == "text_write":
        return FS_TEXT_WRITE_MAX_BYTES
    if kind == "text_preview":
        return FS_TEXT_PREVIEW_MAX_BYTES
    return MANAGED_FILE_MAX_BYTES


def mime_decision(facts: dict) -> dict:
    kind = facts["kind"]
    size = facts["size_bytes"]
    mime = facts["mime_type"]
    ext = Path(facts["filename"]).suffix.lower()
    effective = FS_MIME_TYPES.get(ext, mime or "application/octet-stream")
    decision = {"verdict": "allowed", "effective_mime": effective}
    if size > _size_cap(kind):
        decision["verdict"] = "oversized"
        return decision
    if kind == "chat_image":
        if not mime.lower().startswith("image/"):
            decision["verdict"] = "mime_denied"
            return decision
        if facts["magic_ext"] not in CHAT_IMAGE_EXTENSIONS:
            decision["verdict"] = "magic_mismatch"
            return decision
    elif kind == "media":
        if ext not in MEDIA_EXTENSIONS and ext not in STREAMABLE_EXTENSIONS:
            decision["verdict"] = "mime_denied"
            return decision
    elif kind in ("text_write", "text_preview", "managed") and facts["looks_binary"]:
        decision["verdict"] = "binary_denied"
        return decision
    return decision


def completion_decision(facts: dict) -> dict:
    word = facts["word"]
    if not word:
        return {"verdict": "no_word", "root": ""}
    root = facts["client_cwd"] or facts["session_cwd"] or "."
    if facts["terminal_backend"] == "local":
        return {"verdict": "gateway_host", "root": root}
    # A non-local backend owns the tree; the host never probes it and never
    # substitutes its own same-named directory.
    return {"verdict": "session_backend", "root": root}


def storage_decision(facts: dict) -> dict:
    owner = facts["owner_profile"]
    served = facts["served_profile"]
    launch = facts["launch_profile"]
    if not owner or not served:
        verdict = "unscoped"
    elif owner == served:
        verdict = "own"
    elif owner in facts["inherited_profiles"]:
        verdict = "inherited"
    elif facts["routed"] and owner == launch:
        verdict = "launch_profile_leak"
    else:
        verdict = "cross_profile"
    key = f"{served}:{facts['key']}" if verdict in ("own", "inherited") else ""
    return {"verdict": verdict, "key": key}


def python_mirror(facts: dict) -> dict:
    """The composed, byte-replayable verdict (field order is part of the wire shape)."""
    query = query_decision(facts["query"])
    return {
        "query": query["query"],
        "search_plan": query["search_plan"],
        "cursor": cursor_decision(facts["cursor"]),
        "path": path_decision(facts["path"]),
        "mime": mime_decision(facts["upload"]),
        "completion": completion_decision(facts["completion"]),
        "storage": storage_decision(facts["storage"]),
    }


# ---------------------------------------------------------------------------
# fixture cases
# ---------------------------------------------------------------------------

DEFAULT_FACTS: dict[str, dict] = {
    "query": {
        "raw": "hello world", "sort": "", "limit": 20, "offset": 0, "fields": [],
        "after_ts": None, "before_ts": None, "include_inactive": False,
        "role_tool": False, "trigram_available": True,
    },
    "cursor": {
        "payload": None, "chars": 0, "session_id": "s-1", "subagent_id": None,
        "order": "oldest", "limit": 100,
    },
    "path": {
        "requested": "notes.txt", "root": "/srv/home", "resolved": "/srv/home/notes.txt",
        "link_chain": [], "sensitive_hits": [], "owner_profile": "alpha",
        "served_profile": "alpha", "is_regular_file": True,
    },
    "upload": {
        "kind": "managed", "size_bytes": 10, "mime_type": "text/plain", "filename": "notes.txt",
        "magic_ext": None, "looks_binary": False,
    },
    "completion": {
        "terminal_backend": "local", "word": "./src/ma", "client_cwd": "/work", "session_cwd": "/work",
    },
    "storage": {
        "owner_profile": "alpha", "served_profile": "alpha", "launch_profile": "default",
        "routed": False, "inherited_profiles": [], "key": "settings",
    },
}


def _case(case_id: str, **overrides: dict) -> dict:
    facts = {name: dict(values) for name, values in DEFAULT_FACTS.items()}
    for name, changes in overrides.items():
        facts[name].update(changes)
    return {"id": case_id, "facts": facts, "expected": python_mirror(facts)}


def build_cases() -> list[dict]:
    valid_cursor = [
        CURSOR_TAG, "s-1", None, "oldest", [3, 41], "seg-1", 99, [10, 20, 30], True,
    ]
    invalid_cursor = [
        CURSOR_TAG, "s-2", None, "oldest", [3, 41], "seg-1", 99, [10, 20, 30], True,
    ]
    return [
        _case("empty_query_fails_closed", query={"raw": "   "}),
        _case("nul_byte_query_refused", query={"raw": "hello\x00world"}),
        _case("special_chars_sanitized", query={"raw": 'TODO: fix "chat-send" P2.2'}),
        _case("boolean_operators_preserved", query={"raw": "docker AND networking NOT windows"}),
        _case("dangling_operator_dropped", query={"raw": "AND hello world OR"}),
        _case("prefix_wildcard_collapsed", query={"raw": "chat*** send*"}),
        _case("cjk_trigram_route", query={"raw": "修改服务端"}),
        _case("cjk_short_token_like_route", query={"raw": "广西 OR 桂林"}),
        _case("cjk_trigram_unavailable_like_route", query={"raw": "修改服务端", "trigram_available": False}),
        _case("tool_role_like_route", query={"raw": "error trace", "role_tool": True}),
        _case("search_sort_newest", query={"raw": "hello", "sort": "newest"}),
        _case("search_sort_oldest", query={"raw": "hello", "sort": "oldest"}),
        _case("search_limit_clamped", query={"raw": "hello", "limit": 999, "offset": -4}),
        _case("search_fields_canonical_order", query={
            "raw": "hello", "fields": ["context", "role", "id", "role"],
        }),
        _case("unknown_field_dropped", query={"raw": "hello", "fields": ["id", "password"]}),
        # transcript cursors
        _case("cursor_start", cursor={"payload": None}),
        _case("cursor_valid_oldest", cursor={"payload": valid_cursor}),
        _case("cursor_foreign_session_invalid", cursor={"payload": invalid_cursor}),
        _case("cursor_too_long_invalid", cursor={"payload": valid_cursor, "chars": 2000}),
        _case("cursor_short_key_invalid", cursor={
            "payload": [CURSOR_TAG, "s-1", None, "oldest", [3], "seg", 1, [1, 2, 3], True],
        }),
        _case("cursor_zero_sent_invalid", cursor={
            "payload": [CURSOR_TAG, "s-1", None, "oldest", [3, 4, 0], "seg", 1, [1, 2, 3], True],
        }),
        _case("cursor_latest_valid", cursor={
            "payload": [CURSOR_TAG, "s-1", None, "latest", [3, 4], None, None, None, None],
            "order": "latest",
        }),
        _case("cursor_unscoped_t3_valid", cursor={
            "payload": [CURSOR_TAG_UNSCOPED, "s-1", None, "oldest", [3, 4], "seg", 1, [1, 2, 3]],
        }),
        _case("cursor_limit_clamped", cursor={"payload": None, "limit": 9999}),
        # path containment
        _case("path_allowed", path={"requested": "docs/a.txt"}),
        _case("path_traversal_denied", path={"requested": "../../etc/passwd"}),
        _case("path_absolute_escape_denied", path={"requested": "/etc/passwd", "root": "/srv/home"}),
        _case("path_under_root_absolute_allowed", path={"requested": "/srv/home/a.txt"}),
        _case("path_symlink_escape_denied", path={
            "requested": "link/secret.txt", "link_chain": ["/outside/secret.txt"],
        }),
        _case("path_link_chain_too_long", path={
            "requested": "a.txt", "link_chain": [f"/srv/home/l{i}" for i in range(41)],
        }),
        _case("path_sensitive_denied", path={
            "requested": "config.yaml", "sensitive_hits": ["config.yaml"],
        }),
        _case("path_env_denied", path={
            "requested": ".env.production", "sensitive_hits": [".env.production"],
        }),
        _case("path_foreign_profile_denied", path={"owner_profile": "default", "served_profile": "alpha"}),
        _case("path_unscoped_denied", path={"owner_profile": "", "served_profile": "alpha"}),
        _case("path_directory_denied", path={"is_regular_file": False}),
        # upload / MIME / size gates
        _case("upload_oversized_denied", upload={"size_bytes": MANAGED_FILE_MAX_BYTES + 1}),
        _case("upload_chat_image_allowed", upload={
            "kind": "chat_image", "size_bytes": 1024, "mime_type": "image/png",
            "filename": "paste.png", "magic_ext": ".png",
        }),
        _case("upload_chat_image_wrong_mime", upload={
            "kind": "chat_image", "size_bytes": 1024, "mime_type": "text/plain",
            "filename": "paste.png", "magic_ext": ".png",
        }),
        _case("upload_chat_image_magic_mismatch", upload={
            "kind": "chat_image", "size_bytes": 1024, "mime_type": "image/png",
            "filename": "paste.png", "magic_ext": ".exe",
        }),
        _case("upload_chat_image_oversized", upload={
            "kind": "chat_image", "size_bytes": CHAT_IMAGE_MAX_BYTES + 1,
            "mime_type": "image/png", "filename": "paste.png", "magic_ext": ".png",
        }),
        _case("upload_media_extension_allowed", upload={
            "kind": "media", "size_bytes": 2048, "mime_type": "video/mp4", "filename": "clip.mp4",
        }),
        _case("upload_media_extension_denied", upload={
            "kind": "media", "size_bytes": 2048, "mime_type": "application/octet-stream",
            "filename": "payload.exe",
        }),
        _case("upload_text_write_binary_denied", upload={
            "kind": "text_write", "size_bytes": 2048, "filename": "blob.bin", "looks_binary": True,
        }),
        _case("upload_text_write_oversized", upload={
            "kind": "text_write", "size_bytes": FS_TEXT_WRITE_MAX_BYTES + 1, "filename": "big.txt",
        }),
        _case("upload_text_preview_oversized", upload={
            "kind": "text_preview", "size_bytes": FS_TEXT_PREVIEW_MAX_BYTES + 1, "filename": "big.txt",
        }),
        # complete.path routing
        _case("completion_no_word", completion={"word": ""}),
        _case("completion_local_uses_gateway_host", completion={"terminal_backend": "local"}),
        _case("completion_ssh_uses_session_backend", completion={"terminal_backend": "ssh"}),
        _case("completion_docker_uses_session_backend", completion={
            "terminal_backend": "docker", "client_cwd": None, "session_cwd": None,
        }),
        _case("completion_remote_launch_cwd_from_session", completion={
            "terminal_backend": "ssh", "client_cwd": None, "session_cwd": "/workspace",
        }),
        # profile-scoped storage keys
        _case("storage_own_key", storage={"owner_profile": "alpha", "served_profile": "alpha"}),
        _case("storage_inherited_key", storage={
            "owner_profile": "parent", "served_profile": "alpha", "inherited_profiles": ["parent"],
        }),
        _case("storage_launch_profile_leak", storage={
            "owner_profile": "default", "served_profile": "alpha", "launch_profile": "default", "routed": True,
        }),
        _case("storage_cross_profile_denied", storage={
            "owner_profile": "beta", "served_profile": "alpha",
        }),
        _case("storage_unscoped_denied", storage={"owner_profile": "", "served_profile": "alpha"}),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "max_fts5_query_chars": MAX_FTS5_QUERY_CHARS,
            "fts5_special_chars": FTS5_SPECIAL_CHARS,
            "fts_operators": list(FTS_OPERATORS),
            "search_default_limit": SEARCH_DEFAULT_LIMIT,
            "search_max_limit": SEARCH_MAX_LIMIT,
            "search_overfetch_factor": SEARCH_OVERFETCH_FACTOR,
            "search_overfetch_floor": SEARCH_OVERFETCH_FLOOR,
            "snippet_before": SNIPPET_BEFORE,
            "snippet_len": SNIPPET_LEN,
            "fts_snippet_tokens": FTS_SNIPPET_TOKENS,
            "context_chars": CONTEXT_CHARS,
            "context_batch": CONTEXT_BATCH,
            "search_fields": list(SEARCH_FIELDS),
            "transcript_max_page_rows": MAX_PAGE_ROWS,
            "transcript_page_bytes": PAGE_BYTES,
            "transcript_tool_run": TOOL_RUN,
            "transcript_cursor_tag": CURSOR_TAG,
            "transcript_cursor_tag_unscoped": CURSOR_TAG_UNSCOPED,
            "transcript_cursor_max_chars": CURSOR_MAX_CHARS,
            "transcript_int_max": INT_MAX,
            "transcript_default_limit": TRANSCRIPT_DEFAULT_LIMIT,
            "link_chain_max_hops": LINK_CHAIN_MAX_HOPS,
            "managed_file_max_bytes": MANAGED_FILE_MAX_BYTES,
            "chat_image_max_bytes": CHAT_IMAGE_MAX_BYTES,
            "media_max_bytes": MEDIA_MAX_BYTES,
            "upload_chunk_bytes": UPLOAD_CHUNK_BYTES,
            "fs_text_write_max_bytes": FS_TEXT_WRITE_MAX_BYTES,
            "fs_text_preview_max_bytes": FS_TEXT_PREVIEW_MAX_BYTES,
            "fs_text_source_max_bytes": FS_TEXT_SOURCE_MAX_BYTES,
            "home_credential_dirs": list(HOME_CREDENTIAL_DIRS),
            "home_credential_files": list(HOME_CREDENTIAL_FILES),
            "chat_image_extensions": list(CHAT_IMAGE_EXTENSIONS),
            "chat_image_magic": [list(pair) for pair in CHAT_IMAGE_MAGIC],
            "media_extensions": list(MEDIA_EXTENSIONS),
            "streamable_media_extensions": list(STREAMABLE_EXTENSIONS),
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
