"""Fixture-freshness check for the bounded-response Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_bounded_response_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "bounded_response.json"


def test_bounded_response_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "bounded_response.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
