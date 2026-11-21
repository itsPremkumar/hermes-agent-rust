"""Fixture-freshness check for the F4-Loop turn-phases Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_turn_phases_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "turn_phases.json"


def test_turn_phases_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "turn_phases.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
