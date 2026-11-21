"""Python-side freshness guard for the native cron tick-engine fixtures.

Re-runs the recorded tick scenarios against the pinned Python helpers on every invocation and
checks the committed fixture still matches. The Rust replay lives in
`rust/hermes_backend/tests/cron_tick_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_cron_tick_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "cron_tick.json"


def test_cron_tick_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(cases) == 12, len(cases)
    assert all(case["kind"] == "tick" for case in cases)

    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 12

    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_cron_tick_fixtures.py and commit the refreshed fixture"
        )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
