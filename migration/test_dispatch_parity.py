"""Freshness guard for the deterministic dispatch-contract fixture."""

import importlib
from pathlib import Path

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "dispatch.json"


def test_dispatch_fixture_freshness() -> None:
    before = FIXTURE.read_bytes()
    importlib.import_module("gen_dispatch_fixtures").main()
    assert FIXTURE.read_bytes() == before, "dispatch.json is stale — regenerate with gen_dispatch_fixtures.py"
