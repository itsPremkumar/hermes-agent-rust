"""Dual-run parity tests for Wave 3.2: FTS5/LIKE query-safety helpers.

Every case runs the same input through the Python original in
`persistence/sqlite/conversation/_store/search.py` and the Rust port
(`hermes_rs`), then asserts byte-for-byte equality. These functions decide how
user input is sanitized before reaching SQL, so parity is a safety requirement.
"""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

pytestmark = pytest.mark.skipif(
    importlib.util.find_spec("hermes_rs") is None,
    reason="hermes_rs extension not built yet",
)

import hermes_rs
from persistence.sqlite.conversation._store import search as py
from persistence.sqlite.conversation._store.sql_common import escape_like

QUERIES = [
    "",
    "simple",
    "hello world",
    '"docker networking" tls',
    "P2.2",
    "chat-send",
    "my-app.config.ts",
    "TODO: fix",
    "AND foo",
    "foo OR bar NOT baz",
    "foo AND bar NEAR baz",
    "***foo***",
    "* foo *",
    '"unclosed',
    '"a"b"',
    "世界 中文",
    "你好世界",
    "短 中文",
    "%foo%",
    "a+b (c) [d] {e} ^f @g #h /i &j |k ~l <m> ,n ;o !p $q =r \\s 't",
    "foo" * 800,  # exceeds MAX_FTS5_QUERY_CHARS
    "  spaced   out\tterms\n",
    "café naïve",
]

CJK_CODEPOINTS = [0x4E00, 0x3400, 0x20000, 0x3000, 0x3040, 0x30A0, 0xAC00, 0x0041, 0x00E9]


@pytest.mark.parametrize("cp", CJK_CODEPOINTS)
def test_is_cjk(cp):
    assert hermes_rs.is_cjk(cp) == py._is_cjk(cp)


@pytest.mark.parametrize("query", QUERIES)
def test_contains_cjk(query):
    assert hermes_rs.contains_cjk(query) == py._contains_cjk(query)
    assert hermes_rs.count_cjk(query) == py._count_cjk(query)


@pytest.mark.parametrize("query", QUERIES)
def test_non_operator_tokens(query):
    assert hermes_rs.non_operator_tokens(query) == py._non_operator_tokens(query)


@pytest.mark.parametrize("query", QUERIES)
def test_quote_fts_tokens(query):
    assert hermes_rs.quote_fts_tokens(query) == py._quote_fts_tokens(query)


@pytest.mark.parametrize("term", ["plain", "a\\b", "a%b", "a_b", "a\\%_b", "世界_%", ""])
def test_escape_like_and_params(term):
    assert hermes_rs.escape_like(term) == escape_like(term)
    assert hermes_rs.like_params(term) == py._like_params(term)


@pytest.mark.parametrize("query", QUERIES)
def test_strip_cjk_wildcards(query):
    assert hermes_rs.strip_cjk_wildcards(query) == py._strip_cjk_wildcards(query)


@pytest.mark.parametrize("query", QUERIES)
def test_sanitize_fts5_query(query):
    assert hermes_rs.sanitize_fts5_query(query) == py._sanitize_fts5_query(query)


@pytest.mark.parametrize("query", QUERIES)
def test_or_relaxed_query(query):
    assert hermes_rs.or_relaxed_query(query) == py._or_relaxed_query(query)


@pytest.mark.parametrize("query", QUERIES)
def test_trigram_eligible_tokens(query):
    assert hermes_rs.trigram_eligible_tokens(query) == py._trigram_eligible_tokens(query)


@pytest.mark.parametrize("query", QUERIES)
def test_has_short_cjk_token(query):
    assert hermes_rs.has_short_cjk_token(query) == py._has_short_cjk_token(query)


@pytest.mark.parametrize("query", QUERIES)
def test_compile_like_boolean_query(query):
    assert hermes_rs.compile_like_boolean_query(query) == py._compile_like_boolean_query(query)


@pytest.mark.parametrize("fields", [
    ["id", "role"],
    ["context", "id", "snippet"],
    [],
    ["role", "bogus", "aaa"],
])
def test_search_message_fields(fields):
    try:
        expected = ("ok", list(py._search_message_fields(fields)))
    except Exception as exc:
        expected = ("err", str(exc))
    try:
        actual = ("ok", hermes_rs.search_message_fields(fields))
    except Exception as exc:
        actual = ("err", str(exc))
    assert actual == expected
