"""Fixture-freshness check for the device-flow Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_device_flow_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "device_flow.json"


def test_device_flow_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "device_flow.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
