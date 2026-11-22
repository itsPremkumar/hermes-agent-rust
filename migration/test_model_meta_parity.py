"""Fixture-freshness check for the model-metadata Rust parity replay.

The Rust integration test in ``rust/hermes_providers/tests/model_meta_parity.rs``
replays ``migration/fixtures/model_meta.json`` byte-for-byte. This test keeps
that file honest against the pinned Python source of truth. The ``family`` and
``capability`` sections are recorded from the inlined classifiers in
``gen_model_meta_fixtures.py`` (mirrored verbatim in Rust).
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.model_metadata import (
    DEFAULT_CONTEXT_LENGTHS,
    _longest_key_match,
    estimate_tokens_rough,
    is_anthropic_fast_mode_model,
)

from gen_model_meta_fixtures import model_family, reasoning_capable, vision_capable

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "model_meta.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_context_length_fixture_fresh() -> None:
    for case in _fixtures()["context_length"]:
        hit = _longest_key_match(DEFAULT_CONTEXT_LENGTHS, case["model"].lower())
        assert (hit[1] if hit is not None else None) == case["expected"]


def test_family_fixture_fresh() -> None:
    for case in _fixtures()["family"]:
        assert model_family(case["model"]) == case["expected"]


def test_fast_mode_fixture_fresh() -> None:
    for case in _fixtures()["fast_mode"]:
        assert is_anthropic_fast_mode_model(case["model"]) is case["expected"]


def test_capability_fixture_fresh() -> None:
    for case in _fixtures()["capability"]:
        assert reasoning_capable(case["model"]) is case["reasoning"]
        assert vision_capable(case["model"]) is case["vision"]


def test_tokens_fixture_fresh() -> None:
    for case in _fixtures()["tokens"]:
        assert estimate_tokens_rough(case["text"]) == case["expected"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    assert len(data["context_length"]) == 6
    assert len(data["family"]) == 7
    assert len(data["fast_mode"]) == 4
    assert len(data["capability"]) == 4
    assert len(data["tokens"]) == 4
    assert sum(len(v) for v in data.values()) == 25
