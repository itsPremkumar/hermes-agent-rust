"""Freshness guard for the ACP contract mirror.

Re-collects the fixture from the pinned Python (acp_adapter + the pinned
``agent-client-protocol`` package) and asserts the committed bytes are
unchanged, so a source-side or pinned-package shape change cannot drift the
mirror silently. The Rust side is gated separately by
``rust/hermes_contracts/tests/acp_contract_parity.rs`` against this fixture.
"""

from __future__ import annotations

import importlib
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent


def test_acp_contract_freshness() -> None:
    module = importlib.import_module("gen_acp_contract_fixtures")
    fixture = MIGRATION / "fixtures" / "acp_contract.json"
    before = fixture.read_bytes()
    module.main()
    assert fixture.read_bytes() == before, (
        "acp_contract.json is stale — regenerate with gen_acp_contract_fixtures.py"
    )
