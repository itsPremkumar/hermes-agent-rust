"""Fixture-freshness check for the F3 auxiliary call-outcome Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_aux_call_outcome_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_call_outcome.json"


def test_aux_call_outcome_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_call_outcome.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
