"""Fixture-freshness check for the F3 auxiliary reasoning-floor Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_reasoning_floor_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "reasoning_floor.json"


def test_reasoning_floor_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "reasoning_floor.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
