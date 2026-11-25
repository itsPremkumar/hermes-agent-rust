"""Python-side freshness guard for the Bedrock adapter Rust replay.

Re-runs the REAL pinned helpers in ``agent/bedrock_adapter.py`` over every
recorded injected-fact case and checks all 32 outputs still match
``migration/fixtures/bedrock_adapter.json``. The Rust replay is
``rust/hermes_providers/tests/bedrock_adapter_parity.rs``; the port is
``rust/hermes_providers/src/bedrock_adapter.rs``.

Every impure leaf (boto3 credential chain, botocore config/ClientError,
inference-profile resolution, traceback frames, cachePoint rejection state) is
injected as a literal fact by the generator, so this guard reads no env, config,
clock, network, filesystem, LLM, boto3 or credentials. Freshness only -- no crate
build.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import bedrock_adapter as ba

from gen_bedrock_adapter_fixtures import (
    CASES,
    EXPECTED_KEYS,
    FACT_KEYS,
    OUT,
    _expected,
    _verify_python_contract,
    build_cases,
)

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = set(FACT_KEYS)
_EXPECTED_KEYS = set(EXPECTED_KEYS)
_STRING_FACTS = {
    "model_id", "region", "base_url", "runtime_region", "error_text", "placement",
    "client_error_code", "stale_exception_type", "arn", "model_name", "provider",
}
_BOOL_FACTS = {"iam_role_available", "is_client_error"}
_OPT_STRING_FACTS = {"configured_region", "profile_resolved_model"}
_OBJECT_FACTS = {"env", "config", "kwargs", "reasoning_config"}
_ARRAY_STRING_FACTS = {
    "rejected_placements", "stale_traceback_modules", "openai_model_ids",
    "input_modalities", "output_modalities",
}
_OPT_INT_FACTS = {"max_tokens"}
assert _FACT_KEYS == (
    _STRING_FACTS | _BOOL_FACTS | _OPT_STRING_FACTS | _OBJECT_FACTS
    | _ARRAY_STRING_FACTS | _OPT_INT_FACTS
)

_BOOL_EXPECTED = {
    "is_openai_bedrock_model", "uses_mantle", "is_anthropic_bedrock_model",
    "is_bedrock_openai_base_url", "has_aws_credentials", "supports_tool_use",
    "supports_prompt_cache", "cache_point_allowed", "cache_points_stripped",
    "redacted_stripped", "streaming_access_denied", "stale_connection_error",
}
_OPT_STRING_EXPECTED = {"mantle_region", "aws_auth_source", "cache_point_placement"}
_STRING_EXPECTED = {
    "mantle_path", "openai_base_url", "runtime_url_region", "bearer_token",
    "resolved_region", "provider_from_arn",
}
_LIST_STR_EXPECTED = {"merged_openai_model_ids"}
_NULLABLE_OBJECT_EXPECTED = {"parsed_openai_model", "guardrail_config", "cache_point_retry", "redacted_retry"}
_OBJECT_EXPECTED = {"guardrail_headers", "strip_cache_points_result", "strip_redacted_result", "model_entry", "nova_fields", "nova_inference"}
assert _EXPECTED_KEYS == (
    _BOOL_EXPECTED | _OPT_STRING_EXPECTED | _STRING_EXPECTED | _LIST_STR_EXPECTED
    | _NULLABLE_OBJECT_EXPECTED | _OBJECT_EXPECTED
)


def _recorded() -> list[dict[str, Any]]:
    return json.loads(OUT.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    _verify_python_contract()
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    source = build_cases()
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, src in zip(cases, source):
        name = case["name"]
        assert case["facts"] == src["facts"], f"{name}: facts drifted from generator"
        assert case["expected"] == src["expected"], f"{name}: expected drifted from generator"
        # Independent recompute through the real helpers with injected leaves.
        assert case["expected"] == _expected(case["facts"]), f"{name}: real helpers disagree"


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict -- no live objects or secrets."""
    for case in _recorded():
        name = case["name"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name
        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        for key in _STRING_FACTS:
            assert isinstance(facts[key], str), f"{name}: {key}"
        for key in _BOOL_FACTS:
            assert isinstance(facts[key], bool), f"{name}: {key}"
        for key in _OPT_STRING_FACTS:
            assert facts[key] is None or isinstance(facts[key], str), f"{name}: {key}"
        for key in _OBJECT_FACTS:
            assert isinstance(facts[key], dict), f"{name}: {key}"
        for key in _ARRAY_STRING_FACTS:
            assert isinstance(facts[key], list) and all(isinstance(v, str) for v in facts[key]), f"{name}: {key}"
        for key in _OPT_INT_FACTS:
            assert facts[key] is None or (isinstance(facts[key], int) and not isinstance(facts[key], bool)), f"{name}: {key}"
        # Secret-shaped values are obvious placeholders; never real credentials.
        for token in (facts["env"].get("AWS_BEARER_TOKEN_BEDROCK"), facts["env"].get("AWS_SECRET_ACCESS_KEY")):
            # Whitespace-only values are deliberate "incomplete credential" facts.
            assert token is None or not token.strip() or "PLACEHOLDER" in token, name
        assert facts["env"].get("AWS_ACCESS_KEY_ID") in (None, "PLACEHOLDER-ID"), name

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        for key in _BOOL_EXPECTED:
            assert isinstance(expected[key], bool), f"{name}: {key}"
        for key in _OPT_STRING_EXPECTED:
            assert expected[key] is None or isinstance(expected[key], str), f"{name}: {key}"
        for key in _STRING_EXPECTED:
            assert isinstance(expected[key], str), f"{name}: {key}"
        for key in _LIST_STR_EXPECTED:
            assert isinstance(expected[key], list) and all(isinstance(v, str) for v in expected[key]), f"{name}: {key}"
        for key in _NULLABLE_OBJECT_EXPECTED:
            assert expected[key] is None or isinstance(expected[key], dict), f"{name}: {key}"
        for key in _OBJECT_EXPECTED:
            assert isinstance(expected[key], dict), f"{name}: {key}"
        # Merge order is list-derived (input order + catalog order); the set is
        # only used for membership, so check dedup rather than sorted order.
        merged = expected["merged_openai_model_ids"]
        assert len(merged) == len({m.lower() for m in merged}), name


def test_real_helper_rules_are_pinned() -> None:
    """The pure Bedrock adapter rules keep their documented semantics."""
    assert ba.parse_bedrock_openai_model_id("us.openai.gpt-5.4") == ("openai.gpt-5.4", "us")
    assert ba.parse_bedrock_openai_model_id("openai.gpt-5.4") == ("openai.gpt-5.4", "")
    assert ba.parse_bedrock_openai_model_id("anthropic.claude-3") is None
    assert ba.bedrock_openai_uses_mantle("us.openai.gpt-5.4") is False
    assert ba.bedrock_openai_uses_mantle("openai.gpt-5.4") is True
    assert ba.is_anthropic_bedrock_model("us.anthropic.claude-3") is True
    assert ba.is_anthropic_bedrock_model("openai.gpt-5.4") is False
    assert ba._mantle_url_parts("https://bedrock-mantle.us-east-1.api.aws/openai/v1/") == ("us-east-1", "/openai/v1")
    assert ba.bedrock_openai_region_from_base_url("https://bedrock-mantle.eu-west-1.api.aws/openai") == "eu-west-1"
    assert ba.is_bedrock_openai_base_url("https://bedrock-mantle.us-east-1.api.aws/openai/v1") is True
    assert ba.bedrock_region_from_runtime_url("https://bedrock-runtime.ap-south-1.amazonaws.com") == "ap-south-1"
    assert ba.bedrock_region_from_runtime_url("https://example.com") == "us-east-1"
    assert ba._model_supports_tool_use("stability.sd3") is False
    assert ba._model_supports_tool_use("anthropic.claude-3") is True
    assert ba.cache_point_rejection_placement(Exception("#/system: cachePoint not permitted")) == "system"
    assert ba.cache_point_rejection_placement(Exception("unrelated")) is None
    assert ba._extract_provider_from_arn("arn:aws:bedrock:us-east-1:1:foundation-model/anthropic.claude-v2") == "anthropic"
    assert ba._nova_converse_reasoning("amazon.nova-2-lite", {"enabled": False}, 10) == ({}, {})
