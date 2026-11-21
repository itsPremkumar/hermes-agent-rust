"""Freshness guard for the generated F7 Slack-runtime fixture.

Rebuilds ``slack_runtime.json`` from the pinned pure Slack adapter helper and
asserts the committed bytes are unchanged, so a helper/contract drift cannot make the
Rust replay (``rust/hermes_backend/tests/slack_runtime_parity.rs``) silently stale.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "slack_runtime.json"


def test_slack_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_slack_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "slack_runtime.json is stale - regenerate with gen_slack_runtime_fixtures.py"
    )
    assert recorded["counts"] == {"inbound": 5, "outbound": 5}
    assert len(recorded["cases"]) == 10
    assert recorded["text_helper"] == (
        "plugins.platforms.slack.adapter:_extract_text_from_slack_blocks"
    )
    # Every inbound case carries the five literal fields the Rust normalizer reads.
    for case in recorded["cases"]:
        if case["kind"] == "inbound":
            message = case["event"]["event"]
            assert case["event"]["type"] == "event_callback"
            assert all(key in message for key in ("type", "channel", "user", "text", "ts", "blocks"))
            assert isinstance(message["blocks"], list)
        else:
            assert case["message"]["adapter"] == "slack"
            assert case["payload"]["channel"] == case["message"]["chat_id"]
            assert case["payload"]["text"] == case["message"]["content"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
