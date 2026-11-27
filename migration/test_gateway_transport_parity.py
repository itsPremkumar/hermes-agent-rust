"""Freshness guard for the generated gateway-transport fixture.

Re-collects the fixture from the pinned OpenRPC catalog and the read-only
``tui_gateway/contracts`` Python classes, then asserts the committed bytes are
unchanged. The Rust replay lives in
``rust/hermes_backend/tests/gateway_transport_parity.rs``; no socket is opened
and no live gateway service is consulted.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "gateway_transport.json"


def test_gateway_transport_fixture_matches_pinned_sources() -> None:
    generator = importlib.import_module("gen_gateway_transport_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "gateway_transport.json is stale — regenerate with gen_gateway_transport_fixtures.py"
    )


def test_gateway_transport_fixture_counts_and_wiring() -> None:
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded["meta"]["counts"] == {"cases": 9, "supported": 8}
    assert len(recorded["rpc"]["cases"]) == 9
    assert recorded["meta"]["methods"] == [
        "ping",
        "config.get",
        "tools.list",
        "sessions.list",
        "session.list",
        "client.capabilities",
        "gateway.capabilities",
        "gateway.ping",
    ]
    # The only unsupported case must be a typed method-not-found frame.
    unknown = [case for case in recorded["rpc"]["cases"] if not case["supported"]]
    assert [case["name"] for case in unknown] == ["unknown-method"]
    assert unknown[0]["response"]["error"]["code"] == -32601
    assert "result" not in unknown[0]["response"]
    # The pinned RFC 6455 accept vector must remain the one Rust reproduces.
    assert recorded["upgrade"]["accept"]["accept_key"] == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    # Both the skeleton alias and the pinned wire name are in the table.
    assert "sessions.list" in recorded["meta"]["methods"]
    assert "session.list" in recorded["meta"]["methods"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
