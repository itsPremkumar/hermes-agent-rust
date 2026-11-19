"""Feature-flag tests for the Wave 3.3 compression caller hooks."""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO_ROOT))
sys.path.insert(0, str(_REPO_ROOT / "migration" / "_native"))

from tools import rust_compression
from agent import context_compressor as mod

pytestmark = pytest.mark.skipif(
    importlib.util.find_spec("hermes_rs") is None,
    reason="hermes_rs extension not built yet",
)

REFUSALS = [
    "Sorry, I cannot summarize that conversation.",
    "I cannot see earlier turns, but here is the summary:\n\n## Context\nDone",
    "A normal summary.",
]
BULLET_SETS = [[" a ", "a", "", "b"], [], ["x", "y", "z"]]
CONTENTS = ['{"error":"oops"}', '{"success":false}', "not json", ""]


@pytest.fixture(autouse=True)
def _clean(monkeypatch):
    monkeypatch.delenv(rust_compression.FLAG, raising=False)
    yield
    monkeypatch.delenv(rust_compression.FLAG, raising=False)


def _reference(kind, value, extra=None):
    originals = (mod._rust_is_summary_refusal, mod._rust_bullets, mod._rust_result_failure_suffix)
    mod._rust_is_summary_refusal = lambda *a, **k: None
    mod._rust_bullets = lambda *a, **k: None
    mod._rust_result_failure_suffix = lambda *a, **k: None
    try:
        if kind == "refusal":
            return mod._is_summary_refusal(value)
        if kind == "bullets":
            return mod._bullets(value, extra)
        return mod._result_failure_suffix(value)
    finally:
        (mod._rust_is_summary_refusal, mod._rust_bullets, mod._rust_result_failure_suffix) = originals


@pytest.mark.parametrize("content", REFUSALS)
def test_flag_off(content):
    assert rust_compression.enabled() is False
    assert mod._is_summary_refusal(content) == _reference("refusal", content)


@pytest.mark.parametrize("content", REFUSALS)
def test_flag_on_refusal(content, monkeypatch):
    monkeypatch.setenv(rust_compression.FLAG, "1")
    assert mod._is_summary_refusal(content) == _reference("refusal", content)


@pytest.mark.parametrize("items", BULLET_SETS)
@pytest.mark.parametrize("limit", [2, 8])
def test_flag_on_bullets(items, limit, monkeypatch):
    monkeypatch.setenv(rust_compression.FLAG, "1")
    assert mod._bullets(items, limit) == _reference("bullets", items, limit)


@pytest.mark.parametrize("content", CONTENTS)
def test_flag_on_failure_suffix(content, monkeypatch):
    monkeypatch.setenv(rust_compression.FLAG, "1")
    assert mod._result_failure_suffix(content) == _reference("failure", content)


def test_native_error_falls_back(monkeypatch):
    monkeypatch.setenv(rust_compression.FLAG, "1")

    class _Broken:
        def __getattr__(self, name):
            def _raise(*args, **kwargs):
                raise RuntimeError("simulated native failure")
            return _raise

    monkeypatch.setattr(rust_compression, "_rust_module", lambda: _Broken())
    assert rust_compression.is_summary_refusal("Sorry, I cannot.") is None
    assert rust_compression.bullets(["a"], 2) is None
    assert rust_compression.result_failure_suffix("{}") is None
