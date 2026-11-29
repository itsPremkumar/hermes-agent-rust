"""Freshness guard for the generated MATRIX adapter decision fixture.

Rebuilds ``gateway_matrix.json`` from the pinned Python sources (AST grounding +
pure Python mirror) and asserts the committed bytes are unchanged, so a
source-side helper, default or regex change cannot drift the Rust replay
silently. The Rust side lives in
``rust/hermes_backend/tests/gateway_matrix_parity.rs``.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "gateway_matrix.json"


def test_gateway_matrix_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_gateway_matrix_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "gateway_matrix.json is stale — regenerate with gen_gateway_matrix_fixtures.py"
    )
    assert recorded["case_count"] == 62
    assert len(recorded["cases"]) == 62
    assert recorded["generated_by"] == "migration/gen_gateway_matrix_fixtures.py"
    # Every guard-sensitive decision has a fail-closed case.
    counts = recorded["counts"]
    for key in (
        "profile.dropped_unbound",
        "profile.dropped_unserved",
        "profile.dropped_foreign_adapter",
        "profile.dropped_unknown_room",
        "event.dropped_guard",
        "mention.dropped_guard",
        "target.dropped_guard",
    ):
        assert counts.get(key, 0) >= 1, key


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
