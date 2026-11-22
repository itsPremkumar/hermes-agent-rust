"""Python-side freshness guard for the native prompt-cache boundary fixtures.

Re-runs the pinned, verbatim-ported pure helpers (inlined in
``gen_prompt_cache_boundary_fixtures``) over each recorded literal case and checks
that the cacheable-prefix boundary, logical scope keys, cache-bound decisions,
invalidation causes and budget caps still match
``migration/fixtures/prompt_cache_boundary.json``. The Rust replay is
``rust/hermes_core/tests/prompt_cache_boundary_parity.rs``.

The helpers are inlined in the generator (rather than imported from the live
agent modules) because the real helpers are bound to locks, agents, DB handles,
clocks or config. They are copied with source line citations. This module imports
them so a change to those ports fails the guard until the fixture is regenerated.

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

from gen_prompt_cache_boundary_fixtures import (  # noqa: E402
    CASES,
    _expected,
    apply_fork_tag,
    bound_from_budget,
    bound_prefixes,
    cache_boundary,
    cache_scope_key,
    classify_cache_invalidation,
    declared_conversation_scope,
    evict_key_for,
    expired_keys,
    find_stable_prefix,
    is_fork_cache_scope,
    is_sibling_cache_scope,
    is_slot_keyed_cache_route,
    lru_evicted,
    sibling_cache_scope,
)

FIXTURE = _HERE / "fixtures" / "prompt_cache_boundary.json"


def _recompute(case: dict) -> dict:
    messages = case["messages"]
    prefixes = case["prefixes"]
    s = case["scope"]
    b = case["bounds"]
    inv = case["invalidation"]
    budget = case["budget"]
    return {
        "find_stable_prefix": find_stable_prefix(messages[0]["content"], prefixes)
        if messages
        else None,
        "cache_boundary": cache_boundary(messages, prefixes),
        "bound_prefixes": bound_prefixes(
            b["registered_order"], b["max_entries"], b["max_chars"]
        ),
        "declared_conversation_scope": declared_conversation_scope(
            s["source"], s["gateway_session_key"], s["generation"]
        ),
        "sibling_cache_scope": sibling_cache_scope(s["sibling_parent_scope"]),
        "is_sibling_cache_scope": is_sibling_cache_scope(s["inherited_scope"]),
        "is_fork_cache_scope": is_fork_cache_scope(s["inherited_scope"]),
        "is_slot_keyed_cache_route": is_slot_keyed_cache_route(
            s["provider"], s["model"], s["base_url"]
        ),
        "apply_fork_tag": apply_fork_tag(
            s["session_id"],
            s["fork_tag"],
            s["compression_count"],
            s["provider"],
            s["model"],
            s["base_url"],
        ),
        "cache_scope_key": cache_scope_key(s),
        "expired_keys": expired_keys(b["values_keys"], b["stamps"], b["ttl"], b["now"]),
        "evict_key_for": evict_key_for(b["cache_stamps"], b["evict_key"], b["evict_limit"]),
        "lru_evicted": lru_evicted(
            b["publish_order"], b["publish_key"], b["publish_limit"]
        ),
        "classify_cache_invalidation": classify_cache_invalidation(
            inv["before"], inv["after"]
        ),
        "bound_from_budget": bound_from_budget(
            budget["context_length"], budget["threshold_tokens"]
        ),
    }


def test_prompt_cache_boundary_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        for key in ("messages", "prefixes", "scope", "bounds", "invalidation", "budget"):
            assert case[key] == source[key], f"{name}: {key}"

        expected = case["expected"]
        assert expected == _expected(source), name
        assert expected == _recompute(case), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, prompts or clock."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    message_keys = {"id", "role", "content", "is_tool_result"}
    for case in cases:
        for message in case["messages"]:
            assert set(message) == message_keys, case["name"]
        assert isinstance(case["budget"]["context_length"], int), case["name"]
        assert isinstance(case["invalidation"]["before"]["now"], int), case["name"]


def test_memory_and_steer_never_break_the_cache() -> None:
    """Invariant: memory/steer facts produce no cache-break cause."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    case = next(c for c in cases if c["name"] == "invalidation_memory_and_steer_do_not_break_cache")
    assert case["expected"]["classify_cache_invalidation"] == []


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
