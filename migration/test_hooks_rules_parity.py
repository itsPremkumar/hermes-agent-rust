"""Python-side freshness guard for the native hook-rule fixtures.

Re-runs the pinned pure helpers (inlined in ``gen_hooks_rules_fixtures``) over
every recorded literal rule list / probe and checks that per-probe decisions and
the merged decision still match ``migration/fixtures/hooks_rules.json``. The
Rust replay is ``rust/hermes_core/tests/hooks_rules_parity.rs``.

The helpers are inlined in the generator rather than imported from a single
Python module because the real hook system splits these concerns across
``agent.shell_hooks``, ``hermes_cli.plugins`` and the approval pipeline; this
module imports them so any change to the ports fails the guard until the fixture
is regenerated.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_hooks_rules_fixtures import (  # noqa: E402
    CASES,
    EVENTS,
    ACTION_ORDER,
    _evaluate,
    _merge,
    _merge_reasons,
    _reason,
)

FIXTURE = _HERE / "fixtures" / "hooks_rules.json"


def test_hooks_rules_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 12 <= len(cases) <= 20
    assert [case["name"] for case in cases] == [case[0] for case in CASES]

    cases_by_name = {case[0]: case for case in CASES}
    for case in cases:
        name = case["name"]
        source = cases_by_name[name]
        assert case["rules"] == source[1], name
        assert [
            (probe["event"], probe["tool_name"]) for probe in case["probes"]
        ] == source[2], name

        decisions = [
            _evaluate(probe["event"], probe["tool_name"], case["rules"])
            for probe in case["probes"]
        ]
        expected = case["expected"]
        assert decisions == expected["decisions"], name
        assert _merge(decisions) == expected["merged"], name
        assert _merge_reasons(decisions) == expected["merged_reasons"], name

        # The winning action must be the most severe one present, and the
        # reported reason must be independent of the order results arrived in.
        if decisions:
            top = max(decisions, key=lambda r: ACTION_ORDER[r["action"]])["action"]
            assert expected["merged"]["action"] == top, name
            assert _merge(list(reversed(decisions))) == expected["merged"], name


def test_event_and_action_vocabulary_is_complete() -> None:
    """Every enum value in the fixture vocabulary has a unique wire name."""
    assert len(EVENTS) == len(set(EVENTS)) == 20
    assert set(ACTION_ORDER) == {"allow", "ask", "deny"}
    assert _reason({"action": "allow", "matched_rule": None}) == (
        "default|allow|no matching rule"
    )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
