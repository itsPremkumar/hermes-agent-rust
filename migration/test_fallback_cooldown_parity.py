"""Fixture-freshness check for the F3 fallback-cooldown Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_fallback_cooldown_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "fallback_cooldown.json"


def test_fallback_cooldown_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "fallback_cooldown.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
