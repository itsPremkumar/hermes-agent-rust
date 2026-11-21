"""Freshness guard for the generated WhatsApp + WeCom F7 runtime fixture.

Rebuilds ``whatsapp_wecom_runtime.json`` from the pinned Python pure adapter helpers
and asserts the committed bytes are unchanged, so a source-side helper or contract
shape change cannot drift the Rust replay silently. The Rust side lives in
``rust/hermes_backend/tests/whatsapp_wecom_runtime_parity.rs``.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "whatsapp_wecom_runtime.json"


def test_whatsapp_wecom_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_whatsapp_wecom_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "whatsapp_wecom_runtime.json is stale — regenerate with "
        "gen_whatsapp_wecom_runtime_fixtures.py"
    )
    counts = recorded["counts"]
    assert counts == {"inbound": 10, "outbound": 10}
    assert len(recorded["cases"]) == 20
    # 5 deterministic literal cases per adapter, each with an inbound + outbound replay.
    names = [case["name"] for case in recorded["cases"]]
    assert len([name for name in names if name.startswith("wa-")]) == 10
    assert len([name for name in names if name.startswith("wc-")]) == 10


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
