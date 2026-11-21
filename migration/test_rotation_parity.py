"""Fixture-freshness check for the credential-rotation Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_rotation_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "rotation.json"


def test_rotation_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "rotation.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
