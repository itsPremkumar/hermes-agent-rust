"""Freshness guard for the generated F7 Telegram-runtime fixture.

Rebuilds ``telegram_runtime.json`` from the pinned pure Telegram adapter helper and
asserts the committed bytes are unchanged, so a helper/contract drift cannot make the
Rust replay (``rust/hermes_backend/tests/telegram_runtime_parity.rs``) silently stale.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "telegram_runtime.json"


def test_telegram_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_telegram_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "telegram_runtime.json is stale — regenerate with gen_telegram_runtime_fixtures.py"
    )
    assert recorded["counts"] == {"inbound": 5, "outbound": 5}
    assert len(recorded["cases"]) == 10
    assert recorded["chat_id_helper"] == (
        "plugins.platforms.telegram.telegram_ids:normalize_telegram_chat_id"
    )
    # Every inbound case carries the three literal fields the Rust normalizer reads.
    for case in recorded["cases"]:
        if case["kind"] == "inbound":
            message = case["event"]["message"]
            assert "update_id" in case["event"]
            assert "id" in message["chat"]
            assert isinstance(message["text"], str)


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
