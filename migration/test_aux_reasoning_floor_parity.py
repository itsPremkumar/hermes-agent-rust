"""Fixture-freshness checks for the auxiliary reasoning-floor Rust parity replay.

Re-derives every case from the real helpers in
``agent.auxiliary_reasoning_floor`` via
``gen_aux_reasoning_floor_fixtures`` and compares it with the committed fixture.
The Rust replay is ``rust/hermes_core/tests/aux_reasoning_floor_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_aux_reasoning_floor_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_reasoning_floor.json"

# Mirrored here (not imported) so drift in the generator's allowlist is caught.
# sorted() normalizes any set-derived ordering before comparison.
FACT_KEYS = (
    "base_url",
    "catalog_caps",
    "floor_routes",
    "kwargs",
    "model",
    "provider",
    "reasoning_config",
    "rejected_kwargs",
    "task",
)
EXPECTED_KEYS = (
    "catalog_mandatory",
    "floored_config",
    "is_disabled",
    "known_floor",
    "remember_pair",
    "route_key",
    "with_floor",
)


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["cases"]


def test_aux_reasoning_floor_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_reasoning_floor.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_aux_reasoning_floor_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert 15 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert sorted(gen.FACT_KEYS) == sorted(FACT_KEYS)
    assert sorted(gen.EXPECTED_KEYS) == sorted(EXPECTED_KEYS)
    for case in cases:
        assert sorted(case["facts"]) == sorted(FACT_KEYS), case["name"]
        assert sorted(case["expected"]) == sorted(EXPECTED_KEYS), case["name"]
        # `_FLOORED_ROUTES` is set-derived: recorded rows must be sorted so the
        # fixture is byte-stable and the Rust `from_value` normalization is a no-op.
        routes = case["facts"]["floor_routes"]
        assert routes == sorted(routes), case["name"]


def test_aux_reasoning_floor_decision_coverage() -> None:
    by_name = {case["name"]: case for case in _cases()}
    # Route key: host:port wins, schemeless URL falls back to the provider name.
    assert by_name["route_provider_only"]["expected"]["route_key"] == "nous-portal"
    assert (
        by_name["route_host_port_override"]["expected"]["route_key"]
        == "api.example.test:8443"
    )
    assert by_name["route_schemeless_fallback"]["expected"]["route_key"] == "custom"
    # Config identity: only the boolean False is disabled; integer 0 is not.
    assert by_name["config_disabled_false"]["expected"]["is_disabled"] is True
    assert by_name["config_int_zero_not_disabled"]["expected"]["is_disabled"] is False
    assert by_name["config_disabled_drops_extra_keys"]["expected"]["floored_config"] == {
        "enabled": True,
        "effort": "low",
    }
    # All three thinking-OFF encodings lift; an unchanged request returns None.
    assert by_name["with_floor_private_config"]["expected"]["with_floor"] == {
        "_reasoning_config": {"enabled": True, "effort": "low"},
        "model": "m",
    }
    assert by_name["with_floor_extra_body_disabled"]["expected"]["with_floor"]["extra_body"] == {
        "reasoning": {"enabled": True, "effort": "low"},
        "temperature": 0.1,
    }
    assert (
        by_name["with_floor_extra_body_effort_zero"]["expected"]["with_floor"]["extra_body"][
            "reasoning"
        ]
        == {"enabled": True, "effort": "low"}
    )
    assert by_name["with_floor_no_change"]["expected"]["with_floor"] is None
    # Memo writer records rejected_kwargs["model"], not the model argument.
    assert by_name["known_floor_drops_extra_keys"]["expected"]["remember_pair"] == [
        "nous-portal",
        "",
    ]
    # Catalog gate: OpenRouter/Nous only; unknown routes never mandatory.
    assert by_name["catalog_openrouter_provider"]["expected"]["catalog_mandatory"] is True
    assert by_name["catalog_openrouter_subdomain"]["expected"]["catalog_mandatory"] is True
    assert by_name["catalog_unknown_provider"]["expected"]["catalog_mandatory"] is False
    # known_floor composition: short-circuit, learned, mandatory and unknown.
    assert by_name["known_not_disabled"]["expected"]["known_floor"] == {"enabled": True}
    assert by_name["known_learned"]["expected"]["known_floor"] == {
        "enabled": True,
        "effort": "low",
    }
    assert by_name["known_catalog_mandatory"]["expected"]["known_floor"] == {
        "enabled": True,
        "effort": "low",
    }
    assert by_name["known_unknown"]["expected"]["known_floor"] == {"enabled": False}


def test_generator_never_leaves_the_process_memo_mutated() -> None:
    saved = gen.arf._FLOORED_ROUTES
    try:
        sentinel = {("sentinel", "model")}
        gen.arf._FLOORED_ROUTES = set(sentinel)
        gen.build_fixture()
        assert gen.arf._FLOORED_ROUTES == sentinel
    finally:
        gen.arf._FLOORED_ROUTES = saved


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
