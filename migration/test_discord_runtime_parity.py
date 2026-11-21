"""Freshness guard for the generated F7 Discord-runtime fixture.

Rebuilds ``discord_runtime.json`` from the pinned pure Discord adapter helper and
asserts the committed bytes are unchanged, so a helper/contract drift cannot make the
Rust replay (``rust/hermes_backend/tests/discord_runtime_parity.rs``) silently stale.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "discord_runtime.json"


def test_discord_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_discord_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "discord_runtime.json is stale — regenerate with gen_discord_runtime_fixtures.py"
    )
    assert recorded["counts"] == {"inbound": 5, "outbound": 5}
    assert len(recorded["cases"]) == 10
    assert recorded["id_helper"] == "plugins.platforms.discord.adapter:_clean_discord_id"
    # Every inbound case carries the four literal fields the Rust normalizer reads.
    for case in recorded["cases"]:
        if case["kind"] == "inbound":
            message = case["event"]["message"]
            assert "id" in message
            assert "channel_id" in message
            assert isinstance(message["content"], str)
            assert "id" in message["author"]
            assert "username" in message["author"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
