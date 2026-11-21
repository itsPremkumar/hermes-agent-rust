"""Python-side freshness guard for the native skill-curator fixtures.

Re-runs the inlined pure curator helpers (config thresholds, staleness
classification, curation decisions and merge planning) from
``gen_skill_curator_fixtures`` over every recorded literal case and checks that
the results still match ``migration/fixtures/skill_curator.json``. The Rust
replay is ``rust/hermes_core/tests/skill_curator_parity.rs``.

The helpers are inlined in the generator (rather than imported from
``agent.curator``) because that module's import chain pulls config/constants
and its real transitions write skill-usage state. This module imports them so a
change to those ports fails the guard until the fixture is regenerated.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_skill_curator_fixtures import (  # noqa: E402
    CASES,
    expected_for,
)

FIXTURE = _HERE / "fixtures" / "skill_curator.json"


def test_skill_curator_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 10 <= len(cases) <= 15
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    cases_by_name = {case["name"]: case for case in CASES}
    for case in cases:
        name = case["name"]
        source_case = cases_by_name[name]
        assert case["case_type"] == source_case["case_type"], name
        assert case.get("config", None) == source_case.get("config", None), name
        assert case.get("usages", None) == source_case.get("usages", None), name
        assert case.get("candidates", None) == source_case.get("candidates", None), name
        assert case.get("now_ms", None) == source_case.get("now_ms", None), name

        assert case["expected"] == expected_for(source_case), name


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
