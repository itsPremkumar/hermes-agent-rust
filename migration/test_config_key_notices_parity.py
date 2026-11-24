"""Fixture-freshness check for the F1 config-key-notices Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in any recorded helper breaks the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_config_key_notices_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_key_notices.json"


def test_config_key_notices_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_key_notices.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
