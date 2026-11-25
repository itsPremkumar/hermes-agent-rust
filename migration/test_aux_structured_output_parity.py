"""Fixture-freshness checks for the auxiliary structured-output Rust parity replay.

Re-derives every case from the real helpers in
``agent.auxiliary_structured_output`` via ``gen_aux_structured_output_fixtures``
and compares it with the committed fixture. The Rust replay is
``rust/hermes_core/tests/aux_structured_output_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_aux_structured_output_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_structured_output.json"

# Mirrored here (not imported) so drift in the generator's allowlist is caught.
# sorted() normalizes any set-derived ordering before comparison.
FACT_KEYS = (
    "base_url",
    "error",
    "extra_body",
    "kwargs",
    "model",
    "profile_unsupported_formats",
    "provider",
    "rejected_kwargs",
    "rejected_routes",
    "task",
)
EXPECTED_KEYS = (
    "capability_rejection",
    "drop_response_format",
    "output",
    "remember_triple",
    "response_format_type",
    "route_key",
    "stripped_kwargs",
)


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["cases"]


def test_aux_structured_output_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_structured_output.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_aux_structured_output_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert 15 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert sorted(gen.FACT_KEYS) == sorted(FACT_KEYS)
    assert sorted(gen.EXPECTED_KEYS) == sorted(EXPECTED_KEYS)
    for case in cases:
        assert sorted(case["facts"]) == sorted(FACT_KEYS), case["name"]
        assert sorted(case["expected"]) == sorted(EXPECTED_KEYS), case["name"]
        # `_REJECTED_ROUTES` is set-derived: recorded rows must be sorted so the
        # fixture is byte-stable and the Rust `from_value` normalization is a no-op.
        routes = case["facts"]["rejected_routes"]
        assert routes == sorted(routes), case["name"]


def test_aux_structured_output_decision_coverage() -> None:
    by_name = {case["name"]: case for case in _cases()}
    # Capability vs schema, with "invalid schema" winning over a marker.
    assert by_name["capability_unavailable"]["expected"]["capability_rejection"] is True
    assert by_name["schema_validation_400"]["expected"]["capability_rejection"] is False
    assert by_name["invalid_schema_beats_capability"]["expected"]["capability_rejection"] is False
    # Route key falls back from netloc to a stripped/lowercased provider name.
    assert by_name["route_netloc_with_port_and_case"]["expected"]["route_key"] == "api.deepseek.com:443"
    assert by_name["route_provider_whitespace_case"]["expected"]["route_key"] == "openai"
    # Format parse precedence and the two known-unsupported drop paths.
    assert by_name["rf_type_extra_body_precedence"]["expected"]["response_format_type"] == "json_object"
    assert by_name["rf_type_top_level_fallback"]["expected"]["response_format_type"] == "json_schema"
    assert by_name["rf_type_null_extra_falls_through"]["expected"]["response_format_type"] == "json_object"
    assert by_name["profile_unsupported_drop"]["expected"]["drop_response_format"] is True
    assert by_name["profile_allows_json_object"]["expected"]["drop_response_format"] is False
    assert by_name["memo_hit_drop"]["expected"]["drop_response_format"] is True
    assert by_name["memo_model_mismatch_keeps"]["expected"]["drop_response_format"] is False
    # Memo-write decision: only a capability rejection with a non-empty type.
    assert by_name["remember_capability_adds_triple"]["expected"]["remember_triple"] == [
        "api.deepseek.com",
        "deepseek-chat",
        "json_schema",
    ]
    assert by_name["remember_schema_adds_nothing"]["expected"]["remember_triple"] is None
    assert by_name["remember_no_format_type_adds_nothing"]["expected"]["remember_triple"] is None
    # Strip: both fields, empty extra_body, and the null-top no-op.
    assert by_name["strip_top_and_extra_body"]["expected"]["stripped_kwargs"] == {
        "model": "gpt",
        "max_tokens": 64,
        "extra_body": {"temperature": 0.1},
    }
    assert by_name["strip_drops_empty_extra_body"]["expected"]["stripped_kwargs"] == {"model": "gpt"}
    assert by_name["strip_noop_null_top"]["expected"]["stripped_kwargs"] is None


def test_generator_never_leaves_the_process_memo_mutated() -> None:
    saved = gen.aux._REJECTED_ROUTES
    try:
        sentinel = {("sentinel", "model", "json_schema")}
        gen.aux._REJECTED_ROUTES = set(sentinel)
        gen.build_fixture()
        assert gen.aux._REJECTED_ROUTES == sentinel
    finally:
        gen.aux._REJECTED_ROUTES = saved


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
