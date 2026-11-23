"""Freshness guard for the F8 auxiliary structured-output contract fixture.

Re-derives every case from the real helpers in
``agent.auxiliary_structured_output`` via ``gen_structured_output_fixtures``
and compares them with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/structured_output_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import agent.auxiliary_structured_output as aux  # noqa: E402
import gen_structured_output_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "structured_output.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_two_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-auxiliary-structured-output-v1"
    assert "process-global memo write" in data["partial"]
    assert data["source"].startswith(
        "agent.auxiliary_structured_output.py::is_capability_rejection"
    )
    assert len(cases) == 22
    assert len({case["id"] for case in cases}) == 22


def test_verdict_vocabulary_is_the_real_boolean_outcome() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    # `is_capability_rejection` is the module's only boolean outcome; the other
    # two helpers return dicts, so the verdict enum has exactly these two names.
    assert (
        by_id["capability_unavailable"]["expected"]["structure_verdict"]
        == "capability_rejection"
    )
    assert by_id["schema_validation_400"]["expected"]["structure_verdict"] == "schema_rejection"
    assert by_id["empty_error_is_schema"]["expected"]["structure_verdict"] == "schema_rejection"
    # "invalid schema" wins even when a capability marker is also present.
    assert (
        by_id["invalid_schema_beats_capability_marker"]["expected"]["structure_verdict"]
        == "schema_rejection"
    )

    seen = {case["expected"]["structure_verdict"] for case in _committed()["cases"]}
    assert seen == {"capability_rejection", "schema_rejection"}


def test_route_key_format_and_strip_decisions_are_covered() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    # `without_unsupported_response_format`: profile and memo drop paths.
    assert by_id["profile_unsupported_drop"]["expected"]["validate"]["drop_format"] is True
    assert by_id["profile_allows_json_object"]["expected"]["validate"]["drop_format"] is False
    assert by_id["memo_hit"]["expected"]["validate"]["drop_format"] is True
    assert by_id["memo_model_mismatch"]["expected"]["validate"]["drop_format"] is False
    assert by_id["memo_route_mismatch"]["expected"]["validate"]["drop_format"] is False

    # `_route_key` uses the URL netloc when present, else the stripped provider.
    assert by_id["port_is_part_of_route"]["expected"]["validate"]["route_key"] == "localhost:8080"
    assert by_id["no_scheme_uses_provider_name"]["expected"]["validate"]["route_key"] == "custom"
    assert by_id["provider_whitespace_and_case"]["expected"]["validate"]["route_key"] == "openai"

    # `_without_structured_output_format`: both fields, empty extra_body, no-op.
    strip_top_and_extra = by_id["strip_top_and_extra"]["expected"]["strip"]
    assert strip_top_and_extra["top_level_removed"] is True
    assert strip_top_and_extra["extra_body_removed"] is True
    assert strip_top_and_extra["extra_body_kept"] is True
    strip_drops_empty = by_id["strip_drops_empty_extra_body"]["expected"]["strip"]
    assert strip_drops_empty["extra_body_kept"] is False
    assert by_id["null_top_level_is_noop"]["expected"]["strip"]["changed"] is False


def test_generator_never_leaves_the_process_memo_mutated() -> None:
    saved = aux._REJECTED_ROUTES
    try:
        aux._REJECTED_ROUTES = {("sentinel", "model", "json_schema")}
        gen.build_fixture()
        assert aux._REJECTED_ROUTES == {("sentinel", "model", "json_schema")}
    finally:
        aux._REJECTED_ROUTES = saved


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
