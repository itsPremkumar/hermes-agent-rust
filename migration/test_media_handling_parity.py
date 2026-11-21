"""Fixture-freshness check for the media-handling Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_media_handling_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "media_handling.json"


def test_media_handling_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "media_handling.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
