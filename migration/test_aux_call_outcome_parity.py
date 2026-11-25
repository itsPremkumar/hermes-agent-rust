"""Fixture-freshness checks for the auxiliary call-outcome Rust parity replay."""

from __future__ import annotations

import json
from pathlib import Path

import migration.gen_aux_call_outcome_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_call_outcome.json"

# Mirrored here (not imported) so drift in the generator's allowlist is caught.
# sorted() normalizes any set-derived ordering before comparison.
FACT_KEYS = (
    "classified_reason",
    "error_is_dict",
    "has_error",
    "is_exception",
    "is_interrupted",
    "logical_model_name_present",
    "outcome",
    "response",
)
EXPECTED_KEYS = (
    "embedded",
    "error_class",
    "final_error_class",
    "final_outcome",
    "is_cancellation",
)


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_aux_call_outcome_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_call_outcome.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_aux_call_outcome_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert 15 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert sorted(gen.FACT_KEYS) == sorted(FACT_KEYS)
    assert sorted(gen.EXPECTED_KEYS) == sorted(EXPECTED_KEYS)
    for case in cases:
        assert sorted(case["facts"]) == sorted(FACT_KEYS), case["name"]
        assert sorted(case["expected"]) == sorted(EXPECTED_KEYS), case["name"]
