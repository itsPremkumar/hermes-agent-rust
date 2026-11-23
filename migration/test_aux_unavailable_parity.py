"""Python-side freshness guard for the native auxiliary-unavailable fixtures.

Re-runs every recorded scenario against the pinned Python helpers on each invocation and checks
the committed fixture still matches. The Rust replay lives in
`rust/hermes_backend/tests/aux_unavailable_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_aux_unavailable_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "aux_unavailable.json"


def test_aux_unavailable_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {"sentence": 2, "helpers": 20}, counts

    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 22

    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_aux_unavailable_fixtures.py and commit the refreshed fixture"
        )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
