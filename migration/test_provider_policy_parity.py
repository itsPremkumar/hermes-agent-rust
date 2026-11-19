"""Fixture-freshness check for the provider-policy Rust parity replay.

The Rust integration test in rust/hermes_providers/tests/policy_parity.rs
replays migration/fixtures/provider_policy.json byte-for-byte. This test keeps
that file honest against the pinned Python source of truth.
"""

from __future__ import annotations

import json
from pathlib import Path

import agent.chat_completion_helpers as h
from agent.reasoning_timeouts import get_reasoning_stale_timeout_floor

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "provider_policy.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_reasoning_floor_fixture_fresh() -> None:
    for case in _fixtures()["reasoning_floor"]:
        assert get_reasoning_stale_timeout_floor(case["model"]) == case["expected"]


def test_bedrock_floor_fixture_fresh() -> None:
    for case in _fixtures()["bedrock_floor"]:
        assert h._bedrock_reasoning_stale_floor(case["model_id"]) == case["expected"]


def test_scale_and_codex_floor_fresh() -> None:
    for case in _fixtures()["scale_context"]:
        assert (
            h._scale_stale_timeout_for_context(case["base"], case["est_tokens"])
            == case["expected"]
        )
    for case in _fixtures()["codex_floor"]:
        assert h.openai_codex_stale_timeout_floor(case["est_tokens"]) == case["expected"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    assert len(data["reasoning_floor"]) >= 15
    assert len(data["bedrock_floor"]) >= 8
    assert len(data["scale_context"]) == 16
    assert len(data["codex_floor"]) == 8
    assert len(data["codex_bound"]) == 12
    assert len(data["cap_run_budget"]) == 27
    assert len(data["stale_giveup"]) == 18
    assert len(data["interrupted_wait"]) == 8
