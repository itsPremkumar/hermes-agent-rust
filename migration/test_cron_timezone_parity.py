"""Python-side freshness guard for the native cron timezone fixtures.

Re-runs the pinned pure calculations (injected-fact PEP 495 fold/gap resolution,
fixed-offset attachment, the `compute_next_run` strictly-after fold guard and
`cron.jobs._classify_dispatch_lateness`) on every recorded input and checks the
committed fixture still matches. The Rust replay is
`rust/hermes_backend/tests/cron_timezone_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_cron_timezone_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "cron_timezone.json"


def test_cron_timezone_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(cases) == 17

    for case in cases:
        name, kind, expected = case["name"], case["kind"], case["expected"]
        if kind == "local_to_utc":
            actual = gen._compact(
                gen.py_local_to_utc_ms(
                    case["local_wall_ms"],
                    case["offset_before_seconds"],
                    case["offset_after_seconds"],
                    case["transition_utc_ms"],
                )
            )
        elif kind == "utc_to_local":
            actual = gen._compact(
                gen.py_utc_to_local_ms(case["utc_ms"], case["offset_seconds"])
            )
        elif kind == "advance_past_dst":
            actual = gen._compact(
                gen.py_advance_past_dst(case["scheduled_ms"], case["transitions"])
            )
        elif kind == "classify_misfire":
            actual = gen._compact(
                gen.py_classify_misfire(
                    case["scheduled_ms"], case["now_ms"], case["grace_ms"]
                )
            )
        else:
            raise AssertionError(f"unknown fixture kind {kind!r}")
        assert actual == expected, name


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
