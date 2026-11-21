"""Freshness guard for the generated Relay F7 runtime fixture.

Rebuilds ``relay_runtime.json`` from the pinned Python pure adapter helper and
asserts the committed bytes are unchanged, so a source-side helper or contract
shape change cannot drift the Rust replay silently. The Rust side lives in
``rust/hermes_backend/tests/relay_runtime_parity.rs``.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "relay_runtime.json"


def test_relay_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_relay_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "relay_runtime.json is stale — regenerate with gen_relay_runtime_fixtures.py"
    )
    counts = recorded["counts"]
    assert counts == {"inbound": 4, "outbound": 4}
    assert len(recorded["cases"]) == 8
    # 4 deterministic literal wire events, each with inbound + outbound replay.
    names = [case["name"] for case in recorded["cases"]]
    assert len([name for name in names if name.startswith("message-m-relay-")]) == 4
    assert len([name for name in names if name.startswith("send-m-relay-")]) == 4
    assert (
        recorded["normalizer_helper"] == "gateway.relay.ws_transport:_event_from_wire"
    )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
