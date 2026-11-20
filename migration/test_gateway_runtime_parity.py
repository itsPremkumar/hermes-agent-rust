"""Freshness guard for the generated F7 gateway-runtime fixture.

Rebuilds `gateway_runtime.json` from the pinned Python pure adapter helpers and
asserts the committed bytes are unchanged, so a source-side helper or contract
shape change cannot drift the Rust replay silently. The Rust side lives in
`rust/hermes_backend/tests/gateway_runtime_parity.rs`.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "gateway_runtime.json"


def test_gateway_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_gateway_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "gateway_runtime.json is stale — regenerate with gen_gateway_runtime_fixtures.py"
    )
    counts = recorded["counts"]
    assert counts == {"inbound": 12, "outbound": 8, "profile": 5, "delivery": 2}
    assert len(recorded["cases"]) == 27


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
