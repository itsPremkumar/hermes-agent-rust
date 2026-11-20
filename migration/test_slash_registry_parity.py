"""Freshness guard for the slash-command registry contract fixture.

Regenerates the artifact from pinned Python ``hermes_cli.commands`` and asserts
the committed bytes are unchanged, so a Python-side registry change cannot
silently drift the mirrored Rust contract.
"""

import importlib
from pathlib import Path

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "slash_registry.json"


def test_slash_registry_fixture_freshness() -> None:
    before = FIXTURE.read_bytes()
    importlib.import_module("gen_slash_registry_fixtures").main()
    assert FIXTURE.read_bytes() == before, (
        "slash_registry.json is stale — regenerate with gen_slash_registry_fixtures.py"
    )
