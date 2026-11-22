"""Fixture-freshness check for the endpoint/base-url Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/endpoint_resolve_parity.rs`` replays
``migration/fixtures/endpoint_resolve.json`` byte-for-byte. This test keeps that
file honest against the pinned Python source of truth: every recorded output is
recomputed from ``agent.anthropic_endpoints`` (with the Nous env-override seam
injected deterministically by the generator).
"""

from __future__ import annotations

import json

from gen_endpoint_resolve_fixtures import OUT, collect


def _recorded() -> dict:
    return json.loads(OUT.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert collect() == _recorded(), (
        "endpoint_resolve.json is stale -- regenerate with gen_endpoint_resolve_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    data = _recorded()
    assert len(data["normalize_text"]) == 2
    assert len(data["normalized_lower"]) == 2
    assert len(data["hostnames"]) == 2
    assert len(data["host_matches"]) == 3
    assert len(data["predicates"]) == 16
    assert sum(len(v) for v in data.values()) == 25
    # Every real detection predicate in agent/anthropic_endpoints.py is covered.
    expected_funcs = {
        "_is_third_party_anthropic_endpoint",
        "_is_kimi_coding_endpoint",
        "_is_opencode_endpoint",
        "_model_name_is_kimi_family",
        "_is_kimi_family_endpoint",
        "_model_name_is_deepseek_thinking",
        "_is_deepseek_anthropic_endpoint",
        "_is_nous_portal_endpoint",
        "_requires_bearer_auth",
        "_base_url_needs_context_1m_beta",
        "_is_minimax_anthropic_endpoint",
        "_is_azure_anthropic_endpoint",
        "_is_bedrock_runtime_endpoint",
        "_is_vertex_ai_endpoint",
        "_is_claude_platform_endpoint",
    }
    assert {case["func"] for case in data["predicates"]} == expected_funcs
