"""Tests for the feature-flipped Rust caller in `tools/tool_search_catalog.py`.

These prove the Wave 3.1 cutover is safe:
  * flag OFF  -> byte-identical Python behaviour, no native cache built
  * flag ON   -> byte-identical results to the Python reference
  * cache     -> a rebuilt-but-identical catalog reuses its native index
  * fallback  -> native errors never fail a bridge call
"""

from __future__ import annotations

import importlib.util
import random
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

from tools import rust_search
import tools.tool_search_catalog as catalog_module
from tools.tool_search_catalog import CatalogEntry, search_catalog

pytestmark = pytest.mark.skipif(
    importlib.util.find_spec("hermes_rs") is None,
    reason="hermes_rs extension not built yet",
)

VOCAB = [
    "gmail", "github", "incident", "shell", "email", "issue", "create", "send",
    "read", "list", "run", "command", "python", "deploy", "docker", "search",
]


def make_catalog(n: int = 120) -> list[CatalogEntry]:
    rng = random.Random(99)
    return [
        CatalogEntry(
            name=f"tool_{i}",
            description="",
            schema={},
            source="other",
            source_name="",
            _tokens=[rng.choice(VOCAB) for _ in range(10)],
        )
        for i in range(n)
    ]


QUERIES = [
    "send gmail email",
    "create github issue",
    "run shell command",
    "list incidents",
    "completely unrelated",
    "TOOL_7",
    "",
]


@pytest.fixture(autouse=True)
def _clean(monkeypatch):
    monkeypatch.delenv(rust_search.FLAG, raising=False)
    rust_search.clear_cache()
    yield
    monkeypatch.delenv(rust_search.FLAG, raising=False)
    rust_search.clear_cache()


def _python_reference(catalog, query, limit):
    """Reference computed with the accelerator forcibly unavailable."""
    original = catalog_module._rust_search
    catalog_module._rust_search = lambda *a, **k: None
    try:
        return search_catalog(catalog, query, limit=limit)
    finally:
        catalog_module._rust_search = original


@pytest.mark.parametrize("query", QUERIES)
@pytest.mark.parametrize("limit", [1, 3, 5])
def test_flag_off_is_python_behaviour(query, limit):
    catalog = make_catalog()
    assert rust_search.enabled() is False
    assert [e.name for e in search_catalog(catalog, query, limit=limit)] == [
        e.name for e in _python_reference(catalog, query, limit)
    ]
    assert rust_search.cache_size() == 0


@pytest.mark.parametrize("query", QUERIES)
@pytest.mark.parametrize("limit", [1, 3, 5])
def test_flag_on_matches_python_reference(query, limit, monkeypatch):
    monkeypatch.setenv(rust_search.FLAG, "1")
    catalog = make_catalog()
    assert [e.name for e in search_catalog(catalog, query, limit=limit)] == [
        e.name for e in _python_reference(catalog, query, limit)
    ]


def test_content_addressed_cache_reuses_index_for_rebuilt_catalog(monkeypatch):
    monkeypatch.setenv(rust_search.FLAG, "1")
    first = make_catalog()
    second = make_catalog()  # new list object, identical content

    search_catalog(first, "send gmail email", limit=5)
    assert rust_search.cache_size() == 1
    search_catalog(second, "create github issue", limit=5)
    assert rust_search.cache_size() == 1  # no second index built


def test_native_error_falls_back_without_failing(monkeypatch):
    monkeypatch.setenv(rust_search.FLAG, "1")

    class _Broken:
        def PySearcher(self, *args, **kwargs):
            raise RuntimeError("simulated native failure")

    monkeypatch.setattr(rust_search, "_rust_module", lambda: _Broken())
    catalog = make_catalog()
    assert [e.name for e in search_catalog(catalog, "send gmail email", limit=5)] == [
        e.name for e in _python_reference(catalog, "send gmail email", 5)
    ]


def test_auto_flag_value_is_accepted(monkeypatch):
    monkeypatch.setenv(rust_search.FLAG, "auto")
    assert rust_search.enabled() is True
