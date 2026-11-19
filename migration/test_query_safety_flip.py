"""Feature-flag tests for the Wave 3.2 query-safety caller hooks."""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

from tools import rust_query_safety
from persistence.sqlite.conversation._store import search as mod

pytestmark = pytest.mark.skipif(
    importlib.util.find_spec("hermes_rs") is None,
    reason="hermes_rs extension not built yet",
)

QUERIES = [
    "",
    "simple",
    '"docker networking" tls',
    "P2.2",
    "TODO: fix",
    "foo OR bar NOT baz",
    "***foo***",
    '"unclosed',
    "世界 中文",
    "%foo%",
    "my-app.config.ts",
]


@pytest.fixture(autouse=True)
def _clean(monkeypatch):
    monkeypatch.delenv(rust_query_safety.FLAG, raising=False)
    yield
    monkeypatch.delenv(rust_query_safety.FLAG, raising=False)


def _python_reference(kind, query):
    original_s = mod._rust_sanitize
    original_c = mod._rust_compile_like
    mod._rust_sanitize = lambda *a, **k: None
    mod._rust_compile_like = lambda *a, **k: None
    try:
        return (
            mod._sanitize_fts5_query(query)
            if kind == "sanitize"
            else mod._compile_like_boolean_query(query)
        )
    finally:
        mod._rust_sanitize = original_s
        mod._rust_compile_like = original_c


@pytest.mark.parametrize("query", QUERIES)
def test_flag_off_default(query):
    assert rust_query_safety.enabled() is False
    assert mod._sanitize_fts5_query(query) == _python_reference("sanitize", query)
    assert mod._compile_like_boolean_query(query) == _python_reference("compile", query)


@pytest.mark.parametrize("query", QUERIES)
def test_flag_on_matches_reference(query, monkeypatch):
    monkeypatch.setenv(rust_query_safety.FLAG, "1")
    assert mod._sanitize_fts5_query(query) == _python_reference("sanitize", query)
    assert mod._compile_like_boolean_query(query) == _python_reference("compile", query)


def test_native_failure_falls_back(monkeypatch):
    monkeypatch.setenv(rust_query_safety.FLAG, "1")

    class _Broken:
        def sanitize_fts5_query(self, *args, **kwargs):
            raise RuntimeError("simulated native failure")

        def compile_like_boolean_query(self, *args, **kwargs):
            raise RuntimeError("simulated native failure")

    monkeypatch.setattr(rust_query_safety, "_rust_module", lambda: _Broken())
    assert rust_query_safety.sanitize_fts5_query("P2.2") is None
    assert rust_query_safety.compile_like_boolean_query("P2.2") is None

    # The real caller still produces the correct Python answer via its fallback.
    assert mod._sanitize_fts5_query("P2.2") == _python_reference("sanitize", "P2.2")


def test_auto_flag(monkeypatch):
    monkeypatch.setenv(rust_query_safety.FLAG, "auto")
    assert rust_query_safety.enabled() is True
