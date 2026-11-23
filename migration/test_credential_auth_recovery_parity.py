"""Fixture-freshness check for the F3 credential-auth-recovery Rust parity replay."""

from __future__ import annotations

from pathlib import Path

import migration.gen_credential_auth_recovery_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "credential_auth_recovery.json"


def test_credential_auth_recovery_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "credential_auth_recovery.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
