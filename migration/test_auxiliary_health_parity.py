"""Fixture-freshness check for the F3 auxiliary-health Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_auxiliary_health_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "auxiliary_health.json"


def test_auxiliary_health_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "auxiliary_health.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
