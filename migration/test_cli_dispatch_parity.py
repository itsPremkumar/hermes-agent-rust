"""Freshness guard for the F5 CLI dispatcher-contract fixture.

The Rust replay (``rust/hermes_backend/tests/cli_dispatch_f5_parity.rs``) reads
``cli_dispatch.json`` at compile time. Regenerating from the pinned Python and
comparing the committed bytes keeps the Rust contract from drifting when the
top-level CLI catalog changes.
"""

from __future__ import annotations

import importlib
from pathlib import Path

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "cli_dispatch.json"


def test_cli_dispatch_fixture_freshness() -> None:
    before = FIXTURE.read_bytes()
    importlib.import_module("gen_cli_dispatch_fixtures").main()
    assert FIXTURE.read_bytes() == before, (
        "cli_dispatch.json is stale — regenerate with gen_cli_dispatch_fixtures.py"
    )
