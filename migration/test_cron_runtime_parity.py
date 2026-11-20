"""Python-side freshness guard for the native cron runtime fixtures.

Re-runs the recorded store and tick scenarios against the pinned Python source on every
invocation and checks that the committed fixture still matches: the jobs.json byte format for
the document scenarios, the tick-selection outcomes (plans, lateness classes, scheduled
instants, in-flight skips, per-tick documents) for the tick scenarios. The Rust replay lives
in `rust/hermes_core/tests/cron_store_parity.rs` and
`rust/hermes_backend/tests/cron_runtime_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_cron_runtime_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "cron_runtime.json"


def test_cron_runtime_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    recorded_documents = [c for c in cases if c["kind"] == "document"]
    recorded_ticks = [c for c in cases if c["kind"] == "tick"]
    assert len(recorded_documents) == 11
    assert len(recorded_ticks) == 5

    fresh = gen._document_scenarios() + gen._tick_scenarios()
    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        fresh_case = by_name[name]
        assert fresh_case == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_cron_runtime_fixtures.py and commit the refreshed fixture"
        )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
