"""Fixture-freshness check for the API-error classifier Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_error_classifier_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "error_classifier.json"


def test_error_classifier_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "error_classifier.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
