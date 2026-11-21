"""Python-side freshness guard for the native context-compression plan fixtures.

Re-runs the pinned, verbatim-ported pure helpers (in
``gen_compression_plan_fixtures``) over each recorded literal message list and
checks that the tail-protection span, the earliest safe compression boundary and
the tool-result prune flags still match ``migration/fixtures/compression_plan.json``.
The Rust replay is ``rust/hermes_core/tests/compression_plan_parity.rs``.

The helpers are inlined in the generator (rather than imported from
``agent.context_compressor``) because the real methods are instance methods that
depend on model config, a token pricer, a redaction service and the live loop.
They are copied verbatim with source line citations. This module imports them so
a change to those ports fails the guard until the fixture is regenerated.

This is a freshness check only — it does not build the native crate or run any
LLM. No real user home, config, network or clock is read.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_compression_plan_fixtures import (  # noqa: E402
    CASES,
    prune_old_tool_results,
    select_compression_boundary,
    tail_protection_span,
)

FIXTURE = _HERE / "fixtures" / "compression_plan.json"


def test_compression_plan_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 12 <= len(cases) <= 20
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["messages"] == source["messages"], name
        assert case["protect_tokens"] == source["protect_tokens"], name
        assert case["target_tokens"] == source["target_tokens"], name
        assert case["prune_budget"] == source["prune_budget"], name
        assert case["policy"] == source["policy"], name

        messages = case["messages"]
        expected = case["expected"]

        assert tail_protection_span(messages, case["protect_tokens"]) == tuple(
            expected["tail_protection_span"]
        ), name
        assert (
            select_compression_boundary(
                messages, case["target_tokens"], case["protect_tokens"]
            )
            == expected["select_compression_boundary"]
        ), name
        assert (
            prune_old_tool_results(messages, case["prune_budget"], case["policy"])
            == expected["prune_old_tool_results"]
        ), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, prompts or clock."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    allowed = {
        "id",
        "role",
        "token_estimate",
        "is_tool_result",
        "is_tool_call",
        "content_chars",
        "dedup_key",
    }
    for case in cases:
        for message in case["messages"]:
            assert set(message) == allowed, case["name"]
            assert isinstance(message["token_estimate"], int), case["name"]
            assert isinstance(message["content_chars"], int), case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
