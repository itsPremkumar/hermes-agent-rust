"""Fixture-freshness check for the transcript-repair Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_transcript_repair_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "transcript_repair.json"


def test_transcript_repair_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "transcript_repair.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
