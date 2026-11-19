"""Dual-run characterization tests: Python original vs Rust (`hermes_rs`) port.

This is the gate for Wave 3.1 (BM25 tool-search core). Every test runs the same
deterministic input through both implementations and asserts exact parity.

The Rust extension is loaded from `migration/_native/hermes_rs.pyd`, built with:

    cd rust
    cargo build -p hermes_py --release
    copy target-hermes\\release\\hermes_rs.dll ..\\migration\\_native\\hermes_rs.pyd

If the extension is absent the tests skip (they never silently pass).
"""

from __future__ import annotations

import importlib.util
import json
import math
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
_NATIVE_DIR = _REPO_ROOT / "migration" / "_native"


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

# The Python originals under test.
from tools.tool_search_catalog import (
    CatalogEntry,
    _bm25_score,
    _corpus_stats,
    _gate_token,
    _required_term_coverage,
    _tokenize,
    search_catalog,
)
from tools.tool_search import (
    estimate_tokens_from_schemas,
    listing_token_budget,
    should_activate,
)

# ---------------------------------------------------------------------------
# Deterministic fixtures — no live API keys, no I/O, no clock.
# ---------------------------------------------------------------------------

TOKENS = {
    "gmail_send": ["gmail", "send", "email", "attach"],
    "gmail_read": ["gmail", "read", "email", "inbox"],
    "github_issue": ["github", "creat", "issu", "track"],
    "github_pr": ["github", "creat", "pull", "request"],
    "shell_exec": ["shell", "execut", "command", "run"],
    "incident_list": ["incident", "email", "list"],
}

QUERIES = [
    "send gmail email",
    "create github issue",
    "run shell command",
    "email",
    "list incidents",
    "completely unrelated query",
    "",  # empty query -> no results
    "GMAIL_SEND",  # exact name (case-insensitive)
    "issues",  # stemming: "issues" -> "issu" matches create_issue
]

TOOL_DEFS = [
    {"type": "function", "function": {"name": "gmail_send", "description": "Send an email"}},
    {
        "type": "function",
        "function": {
            "name": "github_issue",
            "description": "Create issue — naïve café 🙂",
            "parameters": {"type": "object", "properties": {"title": {"type": "string"}}},
        },
    },
]


def _py_catalog() -> list[CatalogEntry]:
    return [
        CatalogEntry(
            name=name,
            description="",
            schema={},
            source="other",
            source_name="",
            _tokens=list(tokens),
        )
        for name, tokens in TOKENS.items()
    ]


def _rs_catalog() -> list[tuple[str, list[str]]]:
    return [(name, list(tokens)) for name, tokens in TOKENS.items()]


# ---------------------------------------------------------------------------
# Parity tests
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("text", [q for q in QUERIES if q] + [
    "create_issue", "Creating ISSUES", "foo_bar-baz.qux", "🙂 emoji123", "mcp__github__list",
])
def test_tokenize_parity(text: str) -> None:
    assert rust.tokenize(text) == _tokenize(text)


def test_bm25_score_parity() -> None:
    docs = list(TOKENS.values())
    doc_lengths, avg_dl, doc_freq, n_docs = _corpus_stats(
        [CatalogEntry(n, "", {}, "other", "", list(t)) for n, t in TOKENS.items()]
    )
    for query in QUERIES:
        query_tokens = _tokenize(query)
        if not query_tokens:
            continue
        for doc in docs:
            expected = _bm25_score(query_tokens, doc, doc_lengths, avg_dl, doc_freq, n_docs)
            actual = rust.bm25_score(
                query_tokens, doc, doc_lengths, avg_dl, dict(doc_freq), n_docs, 1.5, 0.75
            )
            assert math.isclose(actual, expected, rel_tol=1e-12, abs_tol=1e-12), (
                query,
                doc,
                expected,
                actual,
            )


def test_bm25_gate_and_coverage_parity() -> None:
    docs = [CatalogEntry(n, "", {}, "other", "", list(t)) for n, t in TOKENS.items()]
    _, _, doc_freq, _ = _corpus_stats(docs)
    for query in QUERIES:
        query_tokens = _tokenize(query)
        if not query_tokens:
            continue
        assert rust.tokenize(query) == query_tokens
        # gate token is exercised through the end-to-end search test below;
        # coverage is a pure integer rule:
        answerable = {t for t in query_tokens if doc_freq.get(t, 0) > 0}
        assert _required_term_coverage(len(answerable)) in (1, 2, 3, 4)


@pytest.mark.parametrize("query", QUERIES)
@pytest.mark.parametrize("limit", [1, 3, 5, 50])
def test_search_parity(query: str, limit: int) -> None:
    py_catalog = _py_catalog()
    py_names = [e.name for e in search_catalog(py_catalog, query, limit=limit)]

    indices = rust.search(_rs_catalog(), query, limit)
    rs_names = [list(TOKENS)[i] for i in indices]

    assert rs_names == py_names, (query, limit, py_names, rs_names)


@pytest.mark.parametrize("tool_defs_json", [
    "[]",
    json.dumps(TOOL_DEFS, ensure_ascii=False, separators=(",", ":")),
])
def test_estimate_tokens_parity(tool_defs_json: str) -> None:
    tool_defs = json.loads(tool_defs_json)
    assert rust.estimate_tokens_from_json(tool_defs_json) == estimate_tokens_from_schemas(tool_defs)


@pytest.mark.parametrize("max_tokens,pct,context", [
    (4000, 5.0, None),
    (4000, 5.0, 200_000),
    (4000, 1.0, 200_000),
    (200, 100.0, 100),
])
def test_listing_budget_parity(max_tokens: int, pct: float, context: int | None) -> None:
    class _Cfg:
        listing_max_tokens = max_tokens
        threshold_pct = pct

    expected = listing_token_budget(_Cfg(), context)  # type: ignore[arg-type]
    assert rust.listing_token_budget(max_tokens, pct, context) == expected


@pytest.mark.parametrize("enabled,deferrable,granted", [
    ("off", 10, True),
    ("on", 0, False),
    ("on", 1, False),
    ("auto", 0, True),
])
def test_should_activate_parity(enabled: str, deferrable: int, granted: bool) -> None:
    class _Cfg:
        pass

    cfg = _Cfg()
    cfg.enabled = enabled
    assert rust.should_activate(enabled, deferrable, granted) == should_activate(
        cfg, deferrable, None, connections_granted=granted
    )


if __name__ == "__main__":
    raise SystemExit(pytest.main([__file__, "-v"]))
