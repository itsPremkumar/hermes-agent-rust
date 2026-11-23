"""Fixture-freshness check for the F3 auxiliary Codex-response Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_aux_codex_response_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_codex_response.json"


def test_aux_codex_response_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_codex_response.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
