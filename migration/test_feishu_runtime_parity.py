"""Freshness guard for the generated Feishu F7 runtime fixture.

Rebuilds ``feishu_runtime.json`` from the pinned Python pure adapter helper and
asserts the committed bytes are unchanged, so a source-side helper or contract
shape change cannot drift the Rust replay silently. The Rust side lives in
``rust/hermes_backend/tests/feishu_runtime_parity.rs``.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "feishu_runtime.json"


def test_feishu_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_feishu_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "feishu_runtime.json is stale — regenerate with gen_feishu_runtime_fixtures.py"
    )
    counts = recorded["counts"]
    assert counts == {"inbound": 8, "outbound": 8}
    assert len(recorded["cases"]) == 16
    # 8 deterministic literal text-path events, each with inbound + outbound replay.
    names = [case["name"] for case in recorded["cases"]]
    assert len([name for name in names if name.startswith("message-")]) == 8
    assert len([name for name in names if name.startswith("send-")]) == 8
    assert recorded["normalizer_helper"] == (
        "plugins.platforms.feishu.adapter:normalize_feishu_message"
    )
    assert recorded["msg_type"] == "text"


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
