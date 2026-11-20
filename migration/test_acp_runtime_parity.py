"""Freshness guard for the generated F6 ACP-runtime fixture.

Re-collects the fixture from the pinned Python result models and asserts the
committed bytes are unchanged, so a pinned-package or acp_adapter skeleton
change cannot drift the Rust replay silently. The Rust side lives in
``rust/hermes_backend/tests/acp_runtime_parity.rs``.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "acp_runtime.json"


def test_acp_runtime_fixture_matches_pinned_python() -> None:
    generator = importlib.import_module("gen_acp_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "acp_runtime.json is stale — regenerate with gen_acp_runtime_fixtures.py"
    )
    assert recorded["counts"] == {"supported": 9, "not_implemented": 3, "total": 12}
    assert len(recorded["cases"]) == 12
    assert len(recorded["methods"]) == 22


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
