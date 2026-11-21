"""Fixture-freshness check for the provider-profile helper Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/profile_helpers_parity.rs`` replays
``migration/fixtures/profile_helpers.json`` byte-for-byte. This test keeps that
file honest against the pinned Python: it re-records every case and re-checks
the base-class defaults the port claims to preserve.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_profile_helpers_fixtures import OUT, collect
from providers.base import ProviderProfile


FIXTURE = OUT


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = _fixtures()
    fresh = collect()
    assert fresh == recorded, (
        "profile_helpers.json is stale — regenerate with gen_profile_helpers_fixtures.py"
    )


def test_pinned_python_base_defaults_still_hold() -> None:
    profile = ProviderProfile(name="freshness-probe")
    assert profile.api_mode == "chat_completions"
    assert profile.supports_streaming is None  # None / False / True tri-state
    assert profile.supports_vision is False
    assert profile.supports_model_listing is True
    assert profile.supports_prompt_cache_key is False
    assert profile.supports_health_check is True
    assert profile.api_mode_for_model("gpt-5.4") is None
    assert profile.normalize_model_id("gpt-5.4") is None
    assert profile.build_extra_body(session_id="s") == {}
    assert profile.reasoning_payload("m", {"effort": "high"}, base_url="") is None
    assert profile.request_headers(base_url="https://example.test/v1") == {}


def test_fixture_case_count_is_bounded() -> None:
    cases = _fixtures()["cases"]
    assert 15 <= len(cases) <= 25
    assert len({case["id"] for case in cases}) == len(cases), "duplicate case ids"


def test_header_facts_are_shapes_not_secrets() -> None:
    for case in _fixtures()["cases"]:
        for header in case["profile"].get("header_shapes", {}).values():
            assert header == "bearer" or header.startswith("literal:")
        expected = case["expected"]
        assert set(expected["request_headers"]) == set(
            case["profile"].get("header_shapes", {})
        )
