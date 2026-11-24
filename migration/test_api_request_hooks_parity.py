"""Python-side freshness guard for the native API-request hook fixtures.

Re-runs the pinned real helpers over each recorded literal case and checks the result still matches
``migration/fixtures/api_request_hooks.json``. The Rust replay is
``rust/hermes_core/tests/api_request_hooks_parity.rs``.

The pivotal helpers (``_is_sensitive_hook_key``, ``_hook_jsonable``, ``_hook_payload_max_chars``,
``_sanitize_hook_payload``, ``_api_request_payload_for_hook``,
``_api_response_payload_for_hook`` and ``_usage_summary_for_api_request_hook``) are imported from
the real pinned source and executed on
injected facts; the ``api_request_error`` gate's side-effecting dispatch is mirrored as a pure
decision slice in the generator with source citations. A change to either fails this guard until the
fixture is regenerated.

Freshness only — no crate build, no tool execution, no LLM, no real user home, config, network,
clock, env read (the single env read is patched), lock or hook dispatch.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent.api_request_hooks import ApiRequestHooksMixin  # noqa: E402
from gen_api_request_hooks_fixtures import (  # noqa: E402
    CASES,
    expected_hook_verdict,
    real_jsonable,
    real_limit,
    real_request,
    real_response,
    real_sanitize,
    real_sensitive,
    real_usage_summary,
    unwire,
)

FIXTURE = _HERE / "fixtures" / "api_request_hooks.json"
KINDS = {"sanitize", "limit", "request", "response", "hook"}
WIRE_KINDS = {
    "null", "bool", "int", "float", "string", "bytes", "object", "array", "converted",
    "instance", "unknown",
}

FACT_KEYS = {
    "sanitize": {"jsonable", "key", "raw_limit"},
    "limit": {"raw_limit"},
    "request": {"api_kwargs", "raw_limit"},
    "response": {"raw_limit", "raw_usage", "provider", "api_mode", "usage", "response"},
    "hook": {"raw_limit", "api_kwargs", "hook"},
}

EXPECTED_KEYS = {
    "sanitize": {"sensitive", "jsonable", "sanitized"},
    "limit": {"payload_max_chars"},
    "request": {"request_payload"},
    "response": {"usage_summary", "response_payload"},
    "hook": {"hook_verdict"},
}

CAP_KEYS = {"max_depth", "max_string", "max_sequence"}
HOOK_KEYS = {
    "lookup_ok",
    "registered",
    "is_aux_call",
    "task_id",
    "turn_id",
    "api_request_id",
    "session_id",
    "platform",
    "model",
    "provider",
    "base_url",
    "api_mode",
    "api_call_count",
    "started_at",
    "ended_at",
    "status_code",
    "retry_count",
    "max_retries",
    "retryable",
    "reason",
    "error_type",
    "error_message",
}
RESPONSE_KEYS = {"model", "upstream_provider", "finish_reason", "role", "content", "tool_calls"}
USAGE_KEYS = {
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "reasoning_tokens",
    "request_count",
    "cache_write_by_ttl",
}


def _check_wire(node: dict) -> None:
    assert isinstance(node, dict) and node.get("kind") in WIRE_KINDS, node
    kind = node["kind"]
    if kind == "object":
        for key, item in node["items"]:
            assert isinstance(key, str)
            _check_wire(item)
    elif kind == "array":
        for item in node["items"]:
            _check_wire(item)
    elif kind == "converted":
        assert node["via"] in {"model", "dataclass"}
        assert isinstance(node["type"], str)
        _check_wire(node["value"])
    elif kind == "instance":
        assert isinstance(node["type"], str)
        for key, item in node["fields"]:
            assert isinstance(key, str)
            _check_wire(item)
    elif kind == "unknown":
        assert isinstance(node["type"], str)
        assert isinstance(node["repr"], str)


def test_api_request_hooks_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        facts = case["facts"]
        expected = case["expected"]
        assert case["kind"] == source["kind"], name
        assert facts == source["facts"], name
        # `asdict` yields tuples for cache_write_by_ttl; the fixture stores their JSON form.
        assert expected == json.loads(json.dumps(source["expected"])), name
        assert set(expected) == EXPECTED_KEYS[case["kind"]], name

        # Re-run the real pinned helpers on the recorded literal facts.
        if case["kind"] == "sanitize":
            value = unwire(facts["jsonable"])
            caps = {key: facts[key] for key in CAP_KEYS if key in facts}
            assert expected["sensitive"] is real_sensitive(facts["key"]), name
            assert expected["jsonable"] == real_jsonable(value, caps), name
            assert expected["sanitized"] == real_sanitize(value, facts["raw_limit"]), name
        elif case["kind"] == "limit":
            assert expected["payload_max_chars"] == real_limit(facts["raw_limit"]), name
        elif case["kind"] == "request":
            assert expected["request_payload"] == real_request(
                dict(facts["api_kwargs"]), facts["raw_limit"]
            ), name
        elif case["kind"] == "response":
            response = facts["response"]
            raw_usage = facts["raw_usage"]
            provider = facts["provider"]
            api_mode = facts["api_mode"]
            assert expected["usage_summary"] == json.loads(
                json.dumps(real_usage_summary(raw_usage, provider, api_mode))
            ), name
            assert expected["response_payload"] == real_response(
                raw_usage=raw_usage,
                provider=provider,
                api_mode=api_mode,
                finish_reason=response["finish_reason"],
                role=response["role"],
                content=response["content"],
                tool_calls=unwire(response["tool_calls"]),
                raw=facts["raw_limit"],
            ), name
        elif case["kind"] == "hook":
            assert expected["hook_verdict"] == expected_hook_verdict(facts), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed literal-fact dict — no paths, clocks or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        kind = case["kind"]
        assert kind in KINDS, case["name"]
        facts = case["facts"]
        assert FACT_KEYS[kind] <= set(facts), case["name"]
        assert isinstance(facts["raw_limit"], str), case["name"]
        assert isinstance(case["expected"], dict), case["name"]

        if kind == "sanitize":
            _check_wire(facts["jsonable"])
            assert isinstance(facts["key"], str), case["name"]
            assert set(facts) - FACT_KEYS[kind] <= CAP_KEYS, case["name"]
        elif kind == "request":
            for pair in facts["api_kwargs"]:
                assert isinstance(pair, list) and len(pair) == 2
                assert isinstance(pair[0], str), case["name"]
        elif kind == "response":
            assert facts["usage"] is None or set(facts["usage"]) == USAGE_KEYS, case["name"]
            assert set(facts["response"]) == RESPONSE_KEYS, case["name"]
            _check_wire(facts["response"]["tool_calls"])
        elif kind == "hook":
            assert set(facts["hook"]) == HOOK_KEYS, case["name"]
            assert isinstance(facts["hook"]["lookup_ok"], bool), case["name"]
            assert isinstance(facts["hook"]["registered"], bool), case["name"]
            assert isinstance(facts["hook"]["is_aux_call"], bool), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The pure decisions keep the real Python behaviour (no invented rule)."""
    # :15 and :59-64 — the five sensitive keys + the `_api_key` suffix, case/'-' folded.
    assert ApiRequestHooksMixin._is_sensitive_hook_key("X-API-Key") is True
    assert ApiRequestHooksMixin._is_sensitive_hook_key("proxy-authorization") is True
    assert ApiRequestHooksMixin._is_sensitive_hook_key("x_custom_api_key") is True
    assert ApiRequestHooksMixin._is_sensitive_hook_key("authorization2") is False
    assert real_sensitive(7) is False

    # :51-57 — clamp and fallback.
    assert real_limit("50000") == 50000
    assert real_limit(" 42 ") == 1000
    assert real_limit("nope") == 50000

    # :71-72 and :91-93 — depth guard and sequence marker.
    assert real_jsonable([1, [2]], {"max_depth": 0}) == ["<int depth limit>", "<list depth limit>"]
    assert real_jsonable(list(range(3)), {"max_sequence": 2}) == [0, 1, {"_truncated_items": 1}]

    # :117-132 — reduced caps then the truncated preview envelope.
    truncated = real_sanitize({f"{index:04d}": "q" * 60 for index in range(80)}, "1100")
    assert truncated["_truncated"] is True
    assert truncated["original_type"] == "dict"
    assert len(truncated["preview"]) == 1100

    # agent/AGENTS.md § Auxiliary — an aux call never fires the turn-scoped error hook.
    aux_facts = {
        "raw_limit": "50000",
        "api_kwargs": [],
        "hook": {
            "lookup_ok": True,
            "registered": True,
            "is_aux_call": True,
            "task_id": "t",
            "turn_id": "u",
            "api_request_id": "r",
            "session_id": None,
            "platform": None,
            "api_call_count": 1,
            "started_at": 1.0,
            "ended_at": 2.0,
        },
    }
    assert expected_hook_verdict(aux_facts) == {"action": "skip", "reason": "aux_call"}
