"""Fixture-freshness check for the provider-registry Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_provider_registry_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "provider_registry.json"


def test_registry_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "provider_registry.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
