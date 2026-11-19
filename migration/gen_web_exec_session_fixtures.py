"""Record deterministic `web_search` / `web_extract` / `execute_code` /
`session_search` outputs from the pinned Python.

No live network, subprocess, kernel or DB access happens here. Every side-effecting
seam is replaced by a fake that returns a canned value, so the recorded bytes are
stable across hosts. The recorded layers are exactly the ones the native handlers
port in `rust/hermes_backend/src/tools.rs`:

* web_search — `web_search_tool` with the HTTP provider seam (`_memoized_search`)
  replaced by a fake `response_data` dict; serialized with
  `json.dumps(..., indent=2, ensure_ascii=False)`.
* web_extract — `web_extract_tool` with the fetch seam (`_extract_safe_urls`)
  replaced by a fake page list; `_trim_results` is real, the disk spill and
  debug seams are stubbed; serialized with `indent=2`.
* execute_code — `code_kernel._cell_result` with a fake kernel/payload and patched
  monotonic clock / sanitizers; serialized with the default separators.
* session_search — `_discover_payload`/`_ok` with a fake DB result list and the
  FTS rebuild-status probe stubbed; serialized with the default separators.

Schemas come from ``model_tools.get_tool_definitions(skip_tool_search_assembly=True)``
so the exact pinned bytes (including post-processing in `model_tools`) are captured.

Run with the pinned test python:
  <test python> migration/gen_web_exec_session_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.web_search_registry as wsr
import model_tools
import tools.code_execution_rpc as cec
import tools.code_execution_tool as cet
import tools.code_kernel as ck
import tools.interrupt as interrupt
import tools.session_search_tool as sst
import tools.web_tools as wt
import tools.web_tools_truncate as wtr

OUT = _REPO / "migration" / "fixtures" / "web_exec_session.json"

_TOOLS = ("web_search", "web_extract", "execute_code", "session_search")


# ── web_search ────────────────────────────────────────────────────────────────

class _FakeSearchProvider:
    name = "fake"
    def supports_search(self):
        return True


def _search(response: dict, query: str, limit: int) -> str:
    """Call the real web_search_tool with the HTTP provider seam faked."""
    with (
        patch.object(interrupt, "is_interrupted", lambda: False),
        patch.object(wt, "_ensure_web_plugins_loaded", lambda: None),
        patch.object(wt, "_get_search_backend", lambda: "fake"),
        patch.object(wsr, "get_provider", lambda name: _FakeSearchProvider()),
        patch.object(wt, "_memoized_search", lambda provider, q, l: response),
        patch.object(wt, "_finish_debug", lambda *a, **k: None),
    ):
        return wt.web_search_tool(query, limit)


# ── web_extract ───────────────────────────────────────────────────────────────

class _FakeExtractProvider:
    name = "fake"
    def supports_extract(self):
        return True


async def _async_true(_url):
    return True


def _extract(results: list, urls: list, char_limit=None) -> str:
    """Call the real web_extract_tool with the fetch + spill seams faked."""
    async def _fake_safe_extract(_provider, _safe_urls, _fmt):
        return results

    def _no_truncate(_results, _limit, _debug):
        return None

    with (
        patch.object(wt, "_validate_extract_urls", lambda us: (us, list(range(len(us))), {}, None)),
        patch.object(wt, "async_is_safe_url", _async_true),
        patch.object(wt, "_get_extract_backend", lambda: "fake"),
        patch.object(wt, "_ensure_web_plugins_loaded", lambda: None),
        patch.object(wt, "_resolve_extract_provider", lambda b: (_FakeExtractProvider(), None)),
        patch.object(wt, "_extract_safe_urls", _fake_safe_extract),
        patch.object(wtr, "_truncate_results", _no_truncate),
        patch.object(wt, "_finish_debug", lambda *a, **k: None),
    ):
        return asyncio.run(wt.web_extract_tool(urls, "markdown", char_limit=char_limit))


# ── execute_code ──────────────────────────────────────────────────────────────

class _Drain:
    def __init__(self, text=""):
        self._text = text

    def drain(self):
        return self._text


class _FakeKernel:
    """The subset of SessionKernel that `_cell_result` reads."""
    def __init__(self):
        self.tool_call_counter = [0]
        self.execution_count = 0
        self.stderr = _Drain("")
        self.raw = _Drain("")
        self.tool_call_log = []
        self.cell_log_start = 0


def _cell(status: str, payload: dict, *, timeout: int = 30) -> tuple[dict, str]:
    """Build a raw kernel-cell dict and record `_cell_result`'s JSON string."""
    raw = {
        "status": status,
        "payload": payload,
        "reused": False,
        "state_reset": False,
        "tool_calls_made": 0,
        "duration_seconds": 0.0,
        "stderr_drain": "",
        "raw_drain": "",
        "timeout": timeout,
    }
    kernel = _FakeKernel()
    with (
        patch.object(ck.time, "monotonic", lambda: 100.0),
        patch.object(ck._REGISTRY, "discard", lambda k, kn: None),
        patch.object(cet, "_sanitize_output_text", lambda t: t),
        patch.object(cet, "_truncate_stdout_text", lambda t, env=None: (t, {})),
        patch.object(cet, "_sandbox_failure_hint", lambda t, enabled_tools=None: None),
        patch.object(cec, "tool_errors_since", lambda *a, **k: []),
        patch.object(ck, "stale_modules_warning", lambda p: ""),
    ):
        result = ck._cell_result(
            kernel, ("k",), status, payload,
            timeout=timeout, sandbox_tools=frozenset(), reused=False,
            state_reset=False, exec_start=100.0,
        )
    return raw, json.dumps(result, ensure_ascii=False)


# ── session_search ────────────────────────────────────────────────────────────

def _ok(payload):
    return json.dumps({"success": True, **payload}, ensure_ascii=False)


class _FakeSearch:
    def search_index_rebuild_status(self):
        return None  # no index_rebuild field in the recorded payloads


class _FakePersistence:
    def __init__(self):
        self.search = _FakeSearch()


def _discovery(results: list, query: str, detail: str, extra: dict) -> tuple[dict, str]:
    """Build a raw DB-result dict and record `_discover_payload`'s JSON string."""
    raw = {"results": results, **extra}
    with patch.object(sst, "_quiet", side_effect=lambda fn, default, *a, **k: fn()):
        expected = sst._discover_payload(_FakePersistence(), query, detail, results, **extra)
    return raw, expected


_ENTRY = {
    "session_id": "sess_abc123",
    "when": "November 19, 2026 at 09:30 AM",
    "source": "cli",
    "model": "claude",
    "title": "Deploy notes",
    "matched_role": "user",
    "match_message_id": 7,
    "snippet": ">>>deploy<<< the service",
    "bookend_start": [],
    "messages": [{"id": 7, "role": "user", "content": "deploy the service", "timestamp": 1760000000}],
    "bookend_end": [],
    "messages_before": 1,
    "messages_after": 2,
    "detail": "compact",
    "link": "@session:default/sess_abc123",
}


def main() -> None:
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {item["name"]: item for item in functions if item["name"] in _TOOLS}
    assert set(schemas) == set(_TOOLS), sorted(schemas)

    cases = []

    # web_search — query / no-results / backend error
    web_response = {"success": True, "data": {"web": [
        {"title": "Requests docs", "url": "https://docs.python-requests.org",
         "description": "HTTP library", "position": 1},
        {"title": "urllib", "url": "https://docs.python.org/3/library/urllib.html",
         "description": "stdlib", "position": 2},
    ]}}
    expected = _search(web_response, "python http library", 2)
    cases.append({
        "name": "web_search_query", "tool": "web_search",
        "args": {"query": "python http library", "limit": 2},
        "raw": web_response, "expected": expected,
    })

    empty_response = {"success": True, "data": {"web": []}}
    cases.append({
        "name": "web_search_no_results", "tool": "web_search",
        "args": {"query": "zzzznonexistent", "limit": 5},
        "raw": empty_response,
        "expected": _search(empty_response, "zzzznonexistent", 5),
    })

    error_response = {"success": False, "error": "Search backend unavailable"}
    cases.append({
        "name": "web_search_error", "tool": "web_search",
        "args": {"query": "anything", "limit": 5},
        "raw": error_response,
        "expected": _search(error_response, "anything", 5),
    })

    # web_extract — single URL / two pages / char_limit / empty
    one = [{"url": "https://example.com/a", "title": "A", "content": "hello", "error": None}]
    cases.append({
        "name": "web_extract_url", "tool": "web_extract",
        "args": {"urls": ["https://example.com/a"]},
        "raw": one,
        "expected": _extract(one, ["https://example.com/a"]),
    })

    two = [
        {"url": "https://example.com/a", "title": "A", "content": "alpha", "error": None},
        {"url": "https://example.com/b", "title": "B", "content": "beta", "error": None},
    ]
    cases.append({
        "name": "web_extract_text", "tool": "web_extract",
        "args": {"urls": ["https://example.com/a", "https://example.com/b"]},
        "raw": two,
        "expected": _extract(two, ["https://example.com/a", "https://example.com/b"]),
    })

    limited = [{"url": "https://example.com/long", "title": "Long",
                "content": "head\n\n[... full text saved to ...]", "error": None}]
    cases.append({
        "name": "web_extract_limit", "tool": "web_extract",
        "args": {"urls": ["https://example.com/long"], "char_limit": 2000},
        "raw": limited,
        "expected": _extract(limited, ["https://example.com/long"], 2000),
    })

    no_pages = []
    cases.append({
        "name": "web_extract_empty", "tool": "web_extract",
        "args": {"urls": ["https://example.com/blocked"]},
        "raw": no_pages,
        "expected": _extract(no_pages, ["https://example.com/blocked"]),
    })

    # execute_code — simple code / syntax error / timeout
    raw, expected = _cell("success", {
        "status": "ok", "stdout": "hello\n", "stderr": "", "traceback": "", "execution_count": 1,
    })
    cases.append({
        "name": "execute_code_simple", "tool": "execute_code",
        "args": {"code": "print('hello')"},
        "raw": raw, "expected": expected,
    })

    raw, expected = _cell("success", {
        "status": "error", "stdout": "", "stderr": "",
        "traceback": "SyntaxError: invalid syntax", "execution_count": 1,
    })
    cases.append({
        "name": "execute_code_syntax_error", "tool": "execute_code",
        "args": {"code": "def f(:"},
        "raw": raw, "expected": expected,
    })

    raw, expected = _cell("timeout", {
        "status": "ok", "stdout": "working", "stderr": "", "traceback": "", "execution_count": 1,
    }, timeout=30)
    cases.append({
        "name": "execute_code_timeout", "tool": "execute_code",
        "args": {"code": "while True: pass"},
        "raw": raw, "expected": expected,
    })

    # session_search — query / full hit / no hit
    raw, expected = _discovery([_ENTRY], "deploy", "adaptive",
                               {"sessions_searched": 1, "link_hint": "write link verbatim"})
    cases.append({
        "name": "session_search_query", "tool": "session_search",
        "args": {"query": "deploy", "detail": "adaptive"},
        "raw": raw, "expected": expected,
    })

    full = {**_ENTRY, "detail": "full"}
    raw, expected = _discovery([full], "api key", "full",
                               {"sessions_searched": 1, "link_hint": "write link verbatim"})
    cases.append({
        "name": "session_search_hit", "tool": "session_search",
        "args": {"query": "api key", "detail": "full"},
        "raw": raw, "expected": expected,
    })

    no_hit_message = (
        "No matching sessions found. FTS5 ANDs all terms by default \u2014 "
        "broaden with OR (`alpha OR beta`), exact-match with quoted "
        "phrases, exclude with NOT, or prefix-match with `deploy*`."
    )
    raw, expected = _discovery([], "zzzznotfound", "adaptive", {"message": no_hit_message})
    cases.append({
        "name": "session_search_no_hit", "tool": "session_search",
        "args": {"query": "zzzznotfound", "detail": "adaptive"},
        "raw": raw, "expected": expected,
    })

    assert len(cases) == 13, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"schemas": schemas, "cases": cases}, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
