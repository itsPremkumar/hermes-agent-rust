"""Freshness guard for the OpenAI-compatible API-server Rust parity core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_api_server_fixtures.py`` and compares it with the committed
``migration/fixtures/gateway_api_server.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_api_server_parity.rs`` (module
``rust/hermes_backend/src/gateway_api_server.rs``).

The guard itself imports no project module: every source fact is read with
:mod:`ast` by the generator, and every case is produced by the generator's
pure mirror over in-memory dictionaries.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_api_server_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_api_server.json"

FACT_KEYS = set(gen.DEFAULT_FACTS)
REQUEST_KEYS = set(gen.DEFAULT_FACTS["request"])
AUTH_KEYS = set(gen.DEFAULT_FACTS["auth"])
MODEL_KEYS = set(gen.DEFAULT_FACTS["model"])
CHAT_KEYS = set(gen.DEFAULT_FACTS["chat"])
RESPONSES_KEYS = set(gen.DEFAULT_FACTS["responses"])
RESULT_KEYS = set(gen.DEFAULT_FACTS["result"])
TOOL_KEYS = set(gen.DEFAULT_FACTS["tool"])


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_seventy_four_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-api-server-v1"
    assert "no env/fs/clock/catalog" in data["partial"]
    assert any("existing pure codecs" in src or "reused, not duplicated" in src for src in data["source"])
    assert len(cases) == 74
    assert len({case["id"] for case in cases}) == 74

    for case in cases:
        assert set(case["facts"]) == FACT_KEYS, case["id"]
        assert set(case["facts"]["request"]) == REQUEST_KEYS, case["id"]
        assert set(case["facts"]["auth"]) == AUTH_KEYS, case["id"]
        assert set(case["facts"]["model"]) == MODEL_KEYS, case["id"]
        assert set(case["facts"]["chat"]) == CHAT_KEYS, case["id"]
        assert set(case["facts"]["responses"]) == RESPONSES_KEYS, case["id"]
        assert set(case["facts"]["result"]) == RESULT_KEYS, case["id"]
        assert set(case["facts"]["tool"]) == TOOL_KEYS, case["id"]
        for row in case["facts"]["model"]["model_routes"]:
            assert set(row) <= {"alias", "model", "provider", "api_key", "base_url"}, case["id"]
        for row in case["facts"]["tool"]["events"]:
            assert set(row) <= {"tag", "tool_call_id", "name", "status", "text", "arguments", "result"}
        expected = case["expected"]
        assert set(expected) == gen.EXPECTED_KEYS, case["id"]
        assert set(expected["route"]) == gen.ROUTE_KEYS, case["id"]
        assert set(expected["error"]) == gen.ERROR_KEYS, case["id"]
        assert set(expected["auth"]) == gen.AUTH_KEYS, case["id"]
        assert set(expected["model"]) == gen.MODEL_KEYS, case["id"]
        assert set(expected["chat"]) == gen.CHAT_KEYS, case["id"]
        assert set(expected["responses"]) == gen.RESPONSES_KEYS, case["id"]
        assert set(expected["result"]) == gen.RESULT_KEYS, case["id"]
        assert set(expected["tools"]) == gen.TOOLS_KEYS, case["id"]
        for row in expected["tools"]["output_items"]:
            assert set(row) == {"kind", "call_id", "name", "arguments", "output"}, case["id"]


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["default_host"] == "127.0.0.1"
    assert constants["default_port"] == 8642
    assert constants["max_request_bytes"] == 10_000_000
    assert constants["sse_keepalive_seconds"] == 10.0
    assert constants["max_normalized_text_length"] == 65_536
    assert constants["true_bool_strings"] == ["1", "on", "true", "yes"]
    assert constants["false_bool_strings"] == ["0", "false", "no", "off"]
    assert constants["text_part_types"] == ["input_text", "output_text", "text"]
    assert constants["image_part_types"] == ["image_url", "input_image"]
    assert constants["file_part_types"] == ["file", "input_file"]
    assert constants["usage_token_keys"] == ["input_tokens", "output_tokens", "total_tokens"]
    assert constants["responses_fingerprint_keys"] == [
        "input", "instructions", "previous_response_id", "conversation", "conversation_history",
        "model", "provider", "model_options", "tools",
    ]
    assert constants["chat_fingerprint_keys"] == [
        "model", "provider", "model_options", "messages", "tools", "tool_choice", "stream",
        "hermes_notification_category",
    ]
    assert constants["default_profile_handle"] == "hermes"
    assert constants["unknown_profile_error"] == "Unknown or unconfigured profile"
    assert constants["unknown_profile_code"] == "profile_unknown"
    assert constants["relay_unauthorized_close_code"] == 4401
    assert constants["route_count"] == 31


def test_no_secret_carriers_and_stable_gate() -> None:
    data = _committed()
    forbidden = {
        "access_token", "refresh_token", "token", "api_key", "api_key_value", "password",
        "client_secret", "secret_value", "credential", "bearer", "authorization",
    }
    for case in data["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]
        assert case["expected"]["gate"] in {"admitted", "refused"}, case["id"]
        assert (case["expected"]["status"] == 0) == (case["expected"]["gate"] == "admitted"), case["id"]


def test_python_mirror_is_deterministic_on_every_case() -> None:
    for case in _committed()["cases"]:
        first = gen.decide(case["facts"])
        second = gen.decide(case["facts"])
        assert first == second == case["expected"], case["id"]


def test_auth_and_profile_fail_closed_contracts() -> None:
    by_id = {case["id"]: case["expected"] for case in _committed()["cases"]}
    refusal = by_id["auth_profile_key_missing_fail_closed"]
    assert refusal["gate"] == "refused"
    assert refusal["status"] == 401
    assert refusal["auth"]["code"] == "gateway_auth_failed"
    assert refusal["error"]["type"] == "gateway_auth_error"
    assert by_id["auth_default_no_key_allowed"]["auth"]["gate"] == "allowed"

    prefix = by_id["profile_prefixed_named_served"]
    assert prefix["route"]["profile"] == "research"
    assert prefix["route"]["profile_decision"] == "named"
    assert prefix["chat"]["namespaced_session"] is True
    assert by_id["profile_launch_prefix_keeps_id"]["chat"]["namespaced_session"] is False
    assert by_id["profile_prefixed_unknown_rejected"]["error"]["code"] == "profile_unknown"
    assert by_id["profile_alias_hermes_taken_not_served"]["error"]["code"] == "profile_not_served"


def test_model_translation_and_stream_selection_contracts() -> None:
    by_id = {case["id"]: case["expected"] for case in _committed()["cases"]}
    assert by_id["model_alias_route_wins"]["model"]["wire_model"] == "gemini-3-flash"
    assert by_id["model_bare_model_ignored_without_optin"]["model"]["wire_model"] == ""
    assert by_id["model_bare_model_honored_with_optin"]["model"]["wire_model"] == "gpt-4o"
    assert "pinned to provider 'openrouter'" in by_id["model_route_provider_conflict_400"]["error"]["message"]
    assert "pins route credentials/base_url" in by_id["model_route_credentials_conflict_400"]["error"]["message"]
    assert by_id["model_session_override_skips_conflict"]["model"]["conflict"] == ""
    assert by_id["model_virtual_alias_never_upstream"]["model"]["wire_model"] == ""
    assert by_id["model_provider_prefixed_split"]["model"]["split_provider"] == "openrouter"
    assert by_id["chat_stream_string_false"]["chat"]["transport"] == "json"
    assert by_id["chat_stream_string_true"]["chat"]["transport"] == "sse"
    assert by_id["responses_stream_sse"]["responses"]["store"] is True
    assert len(by_id["chat_visible_tools_filtered"]["chat"]["visible_tools"]) == 2


def test_finish_reason_usage_and_tool_round_trip_contracts() -> None:
    by_id = {case["id"]: case["expected"] for case in _committed()["cases"]}
    assert by_id["finish_stop"]["result"]["finish_reason"] == "stop"
    assert by_id["finish_length_truncated_partial"]["result"]["hermes"]["error_code"] == "output_truncated"
    assert by_id["finish_length_budget"]["result"]["hermes"]["error_code"] == "iteration_budget_exhausted"
    assert by_id["finish_error_failed"]["result"]["response_status"] == "failed"
    assert by_id["finish_cancelled_interrupted"]["result"]["finish_reason"] == "cancelled"
    usage = by_id["finish_stop"]["result"]
    assert usage["chat_usage"] == {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}
    assert usage["responses_usage"] == {"input_tokens": 3, "output_tokens": 5, "total_tokens": 8}
    assert by_id["hard_fail_502_agent_incomplete"]["status"] == 502
    assert by_id["hard_fail_muted_502"]["error"]["message"] == ""

    items = by_id["tool_started_completed_roundtrip"]["tools"]["output_items"]
    assert [item["kind"] for item in items] == ["function_call", "function_call_output", "message"]
    assert by_id["tool_underscore_name_dropped"]["tools"]["started"] == []
    assert by_id["tool_orphan_completion_dropped"]["tools"]["orphans_dropped"] == 1
    assert by_id["tool_progress_gate_off"]["tools"]["progress_frames"] == []
    assert len(by_id["tool_progress_completed_kept"]["tools"]["progress_frames"]) == 1
