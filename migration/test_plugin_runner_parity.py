"""Freshness guard for the F8-Plugin runner / install-plan contract fixture.

Re-derives every dispatch/runner/plan case from the pinned Python helpers in the
generator and compares them with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/plugin_runner_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_plugin_runner_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "plugin_runner.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twelve_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-plugin-runner-v1"
    assert "no module loading" in data["partial"]
    assert data["canonical_kinds"] == list(gen.CANONICAL_KINDS)
    assert len(cases) == 12
    assert len({case["id"] for case in cases}) == 12  # unique ids

    kinds = [case["kind"] for case in cases]
    assert kinds.count("dispatch") == 6
    assert kinds.count("sink") == 2
    assert kinds.count("no_runner") == 1
    assert kinds.count("plan") == 3


def test_dispatch_errors_and_fail_closed_are_covered() -> None:
    data = _committed()
    by_id = {case["id"]: case for case in data["cases"]}

    assert by_id["dispatch_hit_enabled"]["expected"] == {"ok": "web-brave-free"}
    assert by_id["dispatch_unknown"]["expected"]["error"]["code"] == "unknown_plugin"
    assert by_id["dispatch_disabled"]["expected"]["error"]["code"] == "disabled"
    assert by_id["dispatch_unsupported_kind"]["expected"]["error"]["code"] == "unsupported_kind"
    assert by_id["dispatch_missing_capability"]["expected"]["error"]["code"] == "missing_capability"
    assert by_id["no_runner_fail_closed"]["expected"] == {"error": {"code": "no_runner"}}

    # The injected default kinds are exercised by a plugin with no runnable_kinds.
    probe = next(
        row for row in by_id["dispatch_capability_ok"]["registry"]
        if row["manifest"]["name"] == "capability-probe"
    )
    assert "runnable_kinds" not in probe


def test_plan_cases_cover_add_remove_and_version_toggles() -> None:
    data = _committed()
    by_id = {case["id"]: case for case in data["cases"]}

    assert by_id["plan_add"]["expected_plan"] == [
        {
            "name": "gemini-provider",
            "operation": "add",
            "version_from": None,
            "version_to": "2.0.0",
            "enable": "no_change",
        },
        {
            "name": "web-brave-free",
            "operation": "add",
            "version_from": None,
            "version_to": "1.0.0",
            "enable": "enable",
        },
    ]
    toggle = by_id["plan_version_and_toggle"]["expected_plan"]
    assert toggle[0]["operation"] == "remove"  # removals first
    assert {step["enable"] for step in toggle} >= {"no_change", "enable", "disable"}
    assert any(
        step["version_from"] != step["version_to"]
        for step in toggle
        if step["version_from"] is not None
    )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
