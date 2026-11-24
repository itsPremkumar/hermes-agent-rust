"""Fixture-freshness check for the F1 config-backups Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in any recorded helper breaks the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path

import migration.gen_config_backups_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_backups.json"


def test_config_backups_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_backups.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
