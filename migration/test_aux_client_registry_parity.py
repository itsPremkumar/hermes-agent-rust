"""Fixture-freshness checks for the auxiliary-client-registry Rust parity replay.

Re-derives every case from the real helpers in
``agent.auxiliary_client_registry`` via
``gen_aux_client_registry_fixtures`` and compares it with the committed fixture.
The Rust replay is ``rust/hermes_core/tests/aux_client_registry_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_aux_client_registry_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_client_registry.json"

# Mirrored here (not imported) so drift in the generator's allowlist is caught.
# sorted() normalizes any set-derived ordering before comparison.
FACT_KEYS = (
    "auth_type",
    "built_final_model",
    "client_built",
    "credentials_base_url",
    "credentials_outcome",
    "is_oauth",
    "log_key",
    "probe_access_token",
    "probe_active",
    "probe_base_url",
    "provider",
    "provider_default_model",
    "raw_codex",
    "request_model",
    "seen_absent",
    "seen_unexpected",
    "sdk_import_ok",
    "token_provider_callable",
)
EXPECTED_KEYS = (
    "arm",
    "base_url",
    "credentials_complete",
    "is_oauth",
    "log_once",
    "log_once_seen_after",
    "model_candidate",
    "outcome",
    "probe_ready",
    "raw_codex_forwarded",
    "route_kind",
    "route_model",
    "sdk_client_built",
    "unexpected_warn",
)


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["cases"]


def test_aux_client_registry_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_client_registry.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_aux_client_registry_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert 15 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert sorted(gen.FACT_KEYS) == sorted(FACT_KEYS)
    assert sorted(gen.EXPECTED_KEYS) == sorted(EXPECTED_KEYS)
    for case in cases:
        assert sorted(case["facts"]) == sorted(FACT_KEYS), case["name"]
        assert sorted(case["expected"]) == sorted(EXPECTED_KEYS), case["name"]
        # The two debug-once sets and the standalone `seen` result are
        # set-derived: recorded rows must be sorted so the fixture is byte-stable
        # and the Rust `from_value` normalization is a no-op.
        for key in ("seen_absent", "seen_unexpected"):
            values = case["facts"][key]
            assert values == sorted(values), case["name"]
        seen_after = case["expected"]["log_once_seen_after"]
        assert seen_after == sorted(seen_after), case["name"]


def test_aux_client_registry_decision_coverage() -> None:
    by_name = {case["name"]: case for case in _cases()}
    # Dispatch table: five registered auth types, plus the unknown fall-through.
    assert by_name["vertex_route"]["expected"]["arm"] == "vertex"
    assert by_name["bedrock_route_raw_codex"]["expected"]["arm"] == "aws_sdk"
    assert by_name["unregistered_auth_type_is_absent"]["expected"]["arm"] is None
    assert by_name["plugin_oauth_device_code_delegates"]["expected"]["outcome"] == "delegate"
    # Build-and-route gate and bedrock's raw_codex forwarding.
    assert by_name["vertex_client_absent"]["expected"]["outcome"] == "absent"
    assert by_name["bedrock_route_raw_codex"]["expected"]["raw_codex_forwarded"] is True
    # Probe gate, base-URL normalization and the three-step model fallback.
    assert by_name["probe_ready_explicit_model"]["expected"]["route_model"] == "MiniMax-M3-Custom"
    assert by_name["probe_missing_access_token"]["expected"]["outcome"] == "absent"
    assert by_name["probe_provider_default_with_trailing_slashes"]["expected"]["base_url"] == (
        "https://minimax.invalid/v1"
    )
    assert by_name["probe_literal_model_fallback"]["expected"]["model_candidate"] == "MiniMax-M3"
    # Runtime credentials, callable gate, SDK ImportError and OAuth flag.
    assert by_name["normal_route_is_oauth"]["expected"]["credentials_complete"] is True
    assert by_name["normal_route_is_oauth"]["expected"]["is_oauth"] is True
    assert by_name["normal_non_callable_token_provider"]["expected"]["outcome"] == "absent"
    assert by_name["normal_sdk_import_error"]["expected"]["sdk_client_built"] is False
    assert by_name["normal_empty_credentials_base_url"]["expected"]["outcome"] == "absent"
    # Fail-throughs: auth error, unexpected exception warning once.
    assert by_name["normal_auth_error_seen_key"]["expected"]["log_once"] is False
    assert by_name["normal_unexpected_exception_warns_once"]["expected"]["unexpected_warn"] is True
    assert by_name["normal_unexpected_exception_already_seen"]["expected"]["unexpected_warn"] is False
    # `_log_once_debug` sets stay untouched by the generator.
    assert by_name["probe_seen_key_stays_silent"]["expected"]["log_once_seen_after"] == [
        "minimax-oauth"
    ]


def test_generator_does_not_leak_debug_once_sets() -> None:
    saved_absent = gen.reg._LOGGED_MINIMAX_ABSENT_KEYS
    saved_unexpected = gen.reg._LOGGED_MINIMAX_UNEXPECTED_KEYS
    try:
        sentinel_absent = {"sentinel-absent"}
        sentinel_unexpected = {"sentinel-unexpected"}
        gen.reg._LOGGED_MINIMAX_ABSENT_KEYS = set(sentinel_absent)
        gen.reg._LOGGED_MINIMAX_UNEXPECTED_KEYS = set(sentinel_unexpected)
        gen.build_fixture()
        assert gen.reg._LOGGED_MINIMAX_ABSENT_KEYS == sentinel_absent
        assert gen.reg._LOGGED_MINIMAX_UNEXPECTED_KEYS == sentinel_unexpected
    finally:
        gen.reg._LOGGED_MINIMAX_ABSENT_KEYS = saved_absent
        gen.reg._LOGGED_MINIMAX_UNEXPECTED_KEYS = saved_unexpected


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
