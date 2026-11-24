"""Fixture-freshness check for the F1 config-credential-values Rust parity replay.

Re-runs the pinned-Python generator into a temp file and demands byte-identical
output, so a drift in any recorded mask-detection or write-back refusal decision
breaks the Rust replay contract.
"""

from __future__ import annotations

from pathlib import Path

import migration.gen_config_credential_values_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "config_credential_values.json"


def test_config_credential_values_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "config_credential_values.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
