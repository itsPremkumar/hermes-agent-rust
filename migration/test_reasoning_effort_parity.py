"""Fixture-freshness check for the reasoning-effort Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/reasoning_effort_parity.rs`` replays
``migration/fixtures/reasoning_effort.json`` byte-for-byte. This test keeps that file
honest against the pinned Python source of truth. Every expected value is recomputed
from ``agent.reasoning_effort`` (or the small injected-fact adapters in the generator).
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.reasoning_effort import (
    clamp_effort,
    clamp_reasoning_config,
    codex_supported_efforts,
    dashscope_preserve_thinking_extras,
    generic_nested_reasoning,
    kimi_supported_efforts,
    ox_alpha_reasoning_extras,
    requested_effort,
    thinking_toggle_extras,
    tokenhub_effort,
)

from gen_reasoning_effort_fixtures import _normalize, _route_supported, _supports

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "reasoning_effort.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_normalize_fixture_fresh() -> None:
    for case in _fixtures()["normalize"]:
        assert _normalize(case["value"]) == case["expected"]


def test_clamp_fixture_fresh() -> None:
    for case in _fixtures()["clamp"]:
        actual = clamp_effort(case["effort"], case["supported"], case["overrides"] or None)
        assert actual == case["expected"]


def test_model_efforts_fixture_fresh() -> None:
    for case in _fixtures()["model_efforts"]:
        model = case["model"]
        expected = case["expected"]
        if case["kind"] == "kimi":
            assert list(kimi_supported_efforts(model)) == expected
        else:
            assert list(codex_supported_efforts(model)) == expected


def test_route_fixture_fresh() -> None:
    for case in _fixtures()["route"]:
        actual = _route_supported(
            case["provider"], case["model"], case["api_mode"], case["managed_local"]
        )
        assert list(actual) == case["expected"]


def test_supports_fixture_fresh() -> None:
    for case in _fixtures()["supports"]:
        actual = _supports(
            case["model"],
            case["effort"],
            case["provider"],
            case["api_mode"],
            case["managed_local"],
        )
        assert actual is case["expected"]


def test_requested_fixture_fresh() -> None:
    for case in _fixtures()["requested"]:
        assert requested_effort(case["config"]) == case["expected"]


def test_tokenhub_fixture_fresh() -> None:
    for case in _fixtures()["tokenhub"]:
        assert tokenhub_effort(case["requested"]) == case["expected"]


def test_generic_nested_fixture_fresh() -> None:
    for case in _fixtures()["generic_nested"]:
        assert generic_nested_reasoning(case["config"]) == case["expected"]


def test_clamp_config_fixture_fresh() -> None:
    for case in _fixtures()["clamp_config"]:
        assert clamp_reasoning_config(case["config"], case["supported"]) == case["expected"]


def test_thinking_toggle_fixture_fresh() -> None:
    for case in _fixtures()["thinking_toggle"]:
        extra_body, top_level = thinking_toggle_extras(
            case["config"],
            case["efforts"],
            case["overrides"] or None,
            always_emit_toggle=case["always_emit_toggle"],
        )
        assert extra_body == case["extra_body"]
        assert top_level == case["top_level"]


def test_dashscope_fixture_fresh() -> None:
    for case in _fixtures()["dashscope"]:
        assert dashscope_preserve_thinking_extras(case["model"]) == case["expected"]


def test_ox_alpha_fixture_fresh() -> None:
    for case in _fixtures()["ox_alpha"]:
        extra_body, top_level = ox_alpha_reasoning_extras(case["config"], case["model"])
        assert extra_body == case["extra_body"]
        assert top_level == case["top_level"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    assert len(data["normalize"]) == 3
    assert len(data["clamp"]) == 5
    assert len(data["model_efforts"]) == 5
    assert len(data["route"]) == 2
    assert len(data["supports"]) == 2
    assert len(data["requested"]) == 1
    assert len(data["tokenhub"]) == 1
    assert len(data["generic_nested"]) == 1
    assert len(data["clamp_config"]) == 1
    assert len(data["thinking_toggle"]) == 2
    assert len(data["dashscope"]) == 1
    assert len(data["ox_alpha"]) == 1
    assert sum(len(v) for v in data.values()) == 25
