"""Freshness guard for the generated F7 Matrix runtime fixture.

Rebuilds ``matrix_runtime.json`` from the pinned Python pure adapter helpers and
asserts the committed bytes are unchanged, so a source-side helper or contract
shape change cannot drift the Rust replay silently. The Rust side lives in
``rust/hermes_backend/tests/matrix_runtime_parity.rs``.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "matrix_runtime.json"


def test_matrix_runtime_fixture_matches_python_source() -> None:
    generator = importlib.import_module("gen_matrix_runtime_fixtures")
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert recorded == generator.build_fixture(), (
        "matrix_runtime.json is stale — regenerate with gen_matrix_runtime_fixtures.py"
    )
    counts = recorded["counts"]
    assert counts == {"inbound": 6, "outbound": 3}
    assert len(recorded["cases"]) == 9


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
