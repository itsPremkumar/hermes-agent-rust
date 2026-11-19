"""Fixture-freshness check for the auth-pure Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_auth_pure_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "auth_pure.json"


def test_auth_pure_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "auth_pure.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
