"""Fixture-freshness check for the F1 config-secret-refs Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in any recorded name-derivation or reference decision breaks
the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path

import migration.gen_config_secret_refs_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_secret_refs.json"


def test_config_secret_refs_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_secret_refs.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
