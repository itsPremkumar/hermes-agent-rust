"""Python-side freshness guard for the native cron-prompt fixtures.

Re-runs all recorded wake-gate / context / archive / skill / build / header scenarios against the
pinned Python helpers on every invocation and checks the committed fixture still matches. The Rust
replay lives in `rust/hermes_backend/tests/scheduler_prompt_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_scheduler_prompt_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "scheduler_prompt.json"


def test_scheduler_prompt_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {"wake": 4, "context": 4, "archive": 4, "skill": 4, "build": 8, "header": 1}, counts

    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 25

    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_scheduler_prompt_fixtures.py and commit the refreshed fixture"
        )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
