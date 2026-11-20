"""Fixture-freshness check for the auth-flow Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_auth_flow_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "auth_flow.json"


def test_auth_flow_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "auth_flow.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
