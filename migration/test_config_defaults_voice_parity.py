"""Fixture-freshness check for the F1 config-defaults-voice Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical output,
so a drift in ``VOICE_DEFAULTS`` or in the real voice record-key helpers breaks the Rust
replay contract.
"""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_config_defaults_voice_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_defaults_voice.json"


def test_config_defaults_voice_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_defaults_voice.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
