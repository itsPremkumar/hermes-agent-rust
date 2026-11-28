"""Python-side freshness guard for the native process lifecycle fixtures.

Re-runs every recorded identity / handoff / child-env / shutdown / update /
service scenario against the pinned Python sources (read via AST at generator
import time) on every invocation and checks the committed fixture still
matches. No service, config, socket, env mutation, clock, store or process
probe is touched. The Rust replay lives in
``rust/hermes_backend/tests/gateway_lifecycle_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_lifecycle_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_lifecycle.json"
FAMILIES = ("identity", "handoff", "child", "shutdown", "update", "service")
EXPECTED_COUNTS = {
    "identity": 12,
    "handoff": 11,
    "child": 12,
    "shutdown": 15,
    "update": 16,
    "service": 16,
}


def test_gateway_lifecycle_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert cases["schema"]["module"] == gen.MODULE
    assert cases["schema"]["fact_keys"] == {
        key: list(fields) for key, fields in gen.FACT_KEYS.items()
    }
    assert cases["schema"]["verdict_fields"] == {
        key: list(fields) for key, fields in gen.VERDICT_FIELDS.items()
    }

    counts = {family: len(cases[f"{family}_cases"]) for family in FAMILIES}
    assert counts == EXPECTED_COUNTS, counts

    fresh = gen.build_cases()
    normalized_schema = json.loads(json.dumps(fresh["schema"]))
    assert normalized_schema == cases["schema"], "pinned source constants drifted"
    assert sum(counts.values()) == 82

    for family in FAMILIES:
        key = f"{family}_cases"
        recorded = cases[key]
        regenerated = fresh[key]
        assert len(recorded) == len(regenerated), family
        by_name = {case["name"]: case for case in regenerated}
        assert len(by_name) == len(recorded), f"{family}: duplicate case names"
        for case in recorded:
            name = case["name"]
            assert name in by_name, f"{family}/{name} disappeared from the generator"
            assert by_name[name] == case, (
                f"{family}/{name} no longer matches the pinned Python source; re-run "
                f"gen_gateway_lifecycle_fixtures.py and commit the refreshed fixture"
            )
            assert tuple(case["input"]) == gen.FACT_KEYS[family], (
                f"{family}/{name}: fact keys drifted"
            )
            assert tuple(case["expected"]) == gen.VERDICT_FIELDS[family], (
                f"{family}/{name}: verdict fields drifted"
            )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
