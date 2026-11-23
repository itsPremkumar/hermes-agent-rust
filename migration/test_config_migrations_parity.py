"""Fixture-freshness check for the F1 config-migration Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in the recorded registry, ladder gate or helper decisions breaks
the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path

import migration.gen_config_migrations_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_migrations.json"


def test_config_migrations_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_migrations.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
