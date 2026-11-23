"""Fixture-freshness check for the stream-monitor Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_stream_monitor_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "stream_monitor.json"


def test_stream_monitor_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "stream_monitor.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
