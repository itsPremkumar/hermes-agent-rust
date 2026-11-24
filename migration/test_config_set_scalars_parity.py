"""Fixture-freshness check for the F1 config-set-scalars Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in any recorded scalar helper breaks the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_config_set_scalars_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_set_scalars.json"


def test_config_set_scalars_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_set_scalars.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
