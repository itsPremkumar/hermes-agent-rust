"""Fixture-freshness check for the F1 config-version-stamp Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in the recorded stamp detection, disposition decision or helper
answers breaks the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path

import migration.gen_config_version_stamp_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_version_stamp.json"


def test_config_version_stamp_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_version_stamp.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
