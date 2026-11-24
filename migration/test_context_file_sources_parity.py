"""Python-side freshness guard for the native context-file-source fixtures.

Re-runs the pinned, verbatim-ported pure helpers (in
``gen_context_file_sources_fixtures``) over every recorded literal fact bundle
and checks that the per-file verdicts and the rendered `Context files` lines
still match ``migration/fixtures/context_file_sources.json``. The Rust replay is
``rust/hermes_core/tests/context_file_sources_parity.rs``.

The helpers are inlined in the generator (rather than imported from
``agent.context_file_sources``) because the real functions stat paths, resolve
the cwd/home, scan content and read config. Every side-effecting outcome is
injected as a literal fact, so no real user home, config, network or clock is
read and identical inputs always produce identical bytes.

This is a freshness check only — it does not build the native crate or call an
LLM.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_context_file_sources_fixtures import (  # noqa: E402
    CASES,
    render_context_file_lines,
    source_verdict,
)

FIXTURE = _HERE / "fixtures" / "context_file_sources.json"


def test_context_file_sources_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], f"{name}: facts"

        expected = case["expected"]
        assert expected["verdicts"] == source_verdict(case["facts"]), name
        assert expected["lines"] == render_context_file_lines(expected["verdicts"]), name


def test_fixture_uses_literal_facts_and_no_time_env_values() -> None:
    """Every case is closed literal data: no clock/env/config value enters a verdict."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    allowed_top = {"name", "facts", "expected"}
    allowed_facts = {"discovered", "suppressed", "skip_soul", "soul", "max_chars"}
    allowed_discovered = {"kind", "label", "path", "content", "raw_size", "threat_hit"}
    allowed_soul = {"present", "path", "content", "raw_size", "threat_hit"}
    statuses = {
        "loaded", "truncated", "shadowed", "blocked", "flagged",
        "empty", "unreadable", "skipped", "suppressed",
    }
    for case in cases:
        assert set(case) == allowed_top, case["name"]
        facts = case["facts"]
        assert set(facts) == allowed_facts, case["name"]
        assert isinstance(facts["max_chars"], int), case["name"]
        assert isinstance(facts["suppressed"], bool), case["name"]
        assert isinstance(facts["skip_soul"], bool), case["name"]
        for discovered in facts["discovered"]:
            assert set(discovered) == allowed_discovered, case["name"]
            assert isinstance(discovered["threat_hit"], bool), case["name"]
            assert discovered["content"] is None or isinstance(discovered["content"], str)
        assert set(facts["soul"]) == allowed_soul, case["name"]
        for verdict in case["expected"]["verdicts"]:
            assert verdict["status"] in statuses, case["name"]
            assert isinstance(verdict["loaded"], bool), case["name"]
        assert case["expected"]["lines"] == render_context_file_lines(
            case["expected"]["verdicts"]
        ), case["name"]


def test_rendered_lines_are_byte_stable() -> None:
    """Identical facts -> identical bytes (the prompt-cache invariant)."""
    sources = [
        {
            "label": "AGENTS.md", "path": "/p/AGENTS.md", "chars": 5,
            "est_tokens": 2, "loaded": True, "status": "loaded",
        },
        {
            "label": "CLAUDE.md", "path": "/p/CLAUDE.md", "chars": 5,
            "est_tokens": 2, "loaded": False, "status": "shadowed",
        },
    ]
    first = render_context_file_lines(sources)
    for _ in range(5):
        assert render_context_file_lines(list(sources)) == first
    assert first[0] == "Context files"
    assert render_context_file_lines([]) == []


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
