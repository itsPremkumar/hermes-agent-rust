"""Python-side freshness guard for the native cron model fixtures.

Re-runs the pinned cron calculations (croniter next-run lattice, catch-up grace, lateness
classification, due-scan gates and schedule-knob validation) on every recorded input and checks
that the committed fixture still matches. The Rust replay is
`rust/hermes_core/tests/cron_model_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_cron_model_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "cron_model.json"


def test_cron_model_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(cases) == 12

    for case in cases:
        name, kind, expected = case["name"], case["kind"], case["expected"]
        if kind == "next_run":
            actual = gen._compact(
                gen.py_next_run(case["expr"], case["after_ms"], case["timezone"])
            )
        elif kind == "misfire":
            actual = gen._compact(gen.py_misfire(case["grace_minutes"]))
        elif kind == "classify_due":
            _, due = gen.py_due_jobs(case["now_ms"], case["grace_ms"], case["jobs"])
            actual = gen._compact(due)
        elif kind == "grace":
            actual = gen._compact(gen.py_grace_policy())
        elif kind == "helpers":
            actual = gen._compact(
                {
                    "offsets": [p["offset_seconds"] for p in gen.py_timezone_probes()],
                    "valid": [gen.py_validation(job) for job in case["validation"]],
                }
            )
        else:
            raise AssertionError(f"unknown fixture kind {kind!r}")
        assert actual == expected, name


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
