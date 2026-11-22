"""Python-side freshness guard for the native memory-model fixtures.

Re-runs the inlined pure helpers (verbatim ports of the pinned
``tools.memory_tool_store.MemoryStore`` / ``agent`` helpers) over every recorded
literal case and checks the parsed entries, injection block, flush decisions and
atomic merge outcome still match ``migration/fixtures/memory_model.json``. The
Rust replay is ``rust/hermes_core/tests/memory_model_parity.rs``.

Importing the helpers from the generator (rather than duplicating them here)
means a change to a port fails the guard until the fixture is regenerated.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_memory_model_fixtures import (  # noqa: E402
    FLUSH_CASES,
    MERGE_CASES,
    PARSE_CASES,
    classify_flush,
    format_injection,
    merge_entries,
    parse_sections,
)

FIXTURE = _HERE / "fixtures" / "memory_model.json"


def _tagged(texts: list[str]) -> list[dict]:
    return [{"section": "memory", "text": t, "target": "memory"} for t in texts]


def test_memory_model_fixture_matches_python_source() -> None:
    data = json.loads(FIXTURE.read_text(encoding="utf-8"))
    parse, flush, merge = data["parse"], data["flush"], data["merge"]
    total = len(parse) + len(flush) + len(merge)
    assert 12 <= total <= 20, total
    assert len(parse) == len(PARSE_CASES)
    assert len(flush) == len(FLUSH_CASES)
    assert len(merge) == len(MERGE_CASES)

    # 1. Parse + inject.
    for case, (name, section, raw, budget) in zip(parse, PARSE_CASES):
        assert case["name"] == name, name
        assert (case["section"], case["raw"], case["char_budget"]) == (section, raw, budget), name
        entries = parse_sections(raw, section)
        assert entries == case["expected_entries"], name
        assert format_injection(entries, budget) == case["expected_injection"], name

    # 2. Flush decisions.
    for case, (name, config, candidates, existing) in zip(flush, FLUSH_CASES):
        assert case["name"] == name, name
        assert case["config"] == config, name
        assert case["candidates"] == candidates and case["existing"] == existing, name
        got = classify_flush(_tagged(candidates), _tagged(existing), config)
        assert got == case["expected"], name

    # 3. Atomic merge outcomes.
    for case, (name, config, existing, ops) in zip(merge, MERGE_CASES):
        assert case["name"] == name, name
        assert case["config"] == config and case["existing"] == existing, name
        assert case["ops"] == ops, name
        got = merge_entries(_tagged(existing), ops, config)
        assert got == case["expected"], name


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
