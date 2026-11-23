"""Fixture-freshness check for the F8 credential-timestamp Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_credential_timestamps_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "credential_timestamps.json"


def test_credential_timestamps_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "credential_timestamps.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
