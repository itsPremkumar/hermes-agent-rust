"""Freshness guard for the F5 slash-command dispatch-contract fixture.

The Rust replay (``rust/hermes_backend/tests/cli_slash_f5_parity.rs``) reads
``cli_slash_f5.json`` at compile time. Regenerating from the pinned Python and
comparing the committed bytes keeps the Rust fact-backed/status-only split from
drifting when the slash registry changes.
"""

from __future__ import annotations

import importlib
from pathlib import Path

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "cli_slash_f5.json"


def test_cli_slash_f5_fixture_freshness() -> None:
    before = FIXTURE.read_bytes()
    importlib.import_module("gen_cli_slash_f5_fixtures").main()
    assert FIXTURE.read_bytes() == before, (
        "cli_slash_f5.json is stale — regenerate with gen_cli_slash_f5_fixtures.py"
    )
