"""Freshness guard for the native approval-policy fixture.

Re-derives every case from the pinned Python sources through the generator and
compares it byte-for-byte with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/approval_policy_parity.rs``.

The generator imports the real mode / verdict / suggestion helpers where a
pure one exists, and inlines the seven-gate classification order of
``approvals_test.evaluate_command`` plus the grouping of
``terminal_approval_runs`` (both need live runtime objects in Python). This
guard fails until the fixture is regenerated if any of those sources change.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

import gen_approval_policy_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "approval_policy.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _cases(data: dict) -> dict[str, dict]:
    return {case["name"]: case for case in data["cases"]}


def test_fixture_matches_pinned_python_sources() -> None:
    assert _committed() == gen.build_fixture()


def test_case_budget_and_unique_names() -> None:
    data = _committed()
    cases = data["cases"]
    assert 15 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert {case["kind"] for case in cases} == {
        "mode", "mode_bool", "binary_mode", "verdict_map", "verdict_from_code",
        "classify", "batch", "batch_eligible", "suggest",
    }
    assert len(data["sources"]) == 5


def test_mode_and_verdict_vocabulary_is_complete() -> None:
    cases = _cases(_committed())
    strict = {
        case["name"]: case["strict"]
        for case in cases.values()
        if case["kind"] == "mode"
    }
    assert strict["mode_manual"] == "manual"
    assert strict["mode_smart_normalized"] == "smart"
    assert strict["mode_off"] == "off"
    assert strict["mode_unknown_strict"] is None
    assert strict["mode_empty_strict"] is None

    bool_probes = cases["mode_bool_aliases"]["probes"]
    assert [p["expected"] for p in bool_probes] == ["off", "manual"]
    assert {p["expected"] for p in cases["binary_mode_aliases"]["probes"]} == {
        "approve", "deny"
    }

    verdicts = cases["verdict_exit_map"]["verdicts"]
    assert [v["verdict"] for v in verdicts] == [
        "allow", "ask-approval", "hardline-deny", "user-deny",
        "scan-incomplete-deny", "usage",
    ]
    assert [v["exit_code"] for v in verdicts] == [0, 2, 3, 3, 3, 1]
    inverted = cases["verdict_from_exit_code"]["probes"]
    assert [p["expected"] for p in inverted] == [
        "allow", "usage", "ask-approval", "hardline-deny", None
    ]


def test_classification_records_gate_precedence() -> None:
    cases = _cases(_committed())
    classify = {name: case["expected"] for name, case in cases.items()
                if case["kind"] == "classify"}
    assert classify["classify_default_allow"]["reason"] == "default"
    assert classify["classify_non_terminal"]["reason"] == "non-terminal"
    assert classify["classify_container_skip"]["reason"] == "container-skip"
    assert classify["classify_container_user_deny"]["verdict"] == "user-deny"
    assert classify["classify_hardline"]["verdict"] == "hardline-deny"
    assert classify["classify_sudo_stdin"]["reason"] == "sudo-stdin|sudo stdin guard"
    assert classify["classify_user_deny_before_bypass"]["verdict"] == "user-deny"
    assert classify["classify_bypass_scan_incomplete"]["verdict"] == "scan-incomplete-deny"
    assert classify["classify_bypass_allow"]["reason"] == "bypass"
    assert classify["classify_allowlist"]["reason"] == "allowlist"
    assert classify["classify_dangerous_ask"]["action"] == "ask"


def test_batch_and_suggestion_cases_are_recorded() -> None:
    cases = _cases(_committed())
    assert cases["batch_grouping"]["expected_groups"] == [
        ["a", "b"], ["c"], ["d"], ["e"], ["f"]
    ]
    assert [p["expected"] for p in cases["batch_eligibility"]["probes"]] == [
        True, False, False, False
    ]
    ranking = cases["suggest_glob_ranking"]
    assert [p["pattern"] for p in ranking["expected"]] == ["git push *"]
    assert [p["expected"] for p in ranking["derive_probes"]] == [
        "git push *", "python *", None, None
    ]
    assert [p["expected"] for p in ranking["unsafe_class_probes"]] == [
        False, True, True, True
    ]
    classes = cases["suggest_class_and_exclusions"]
    assert [(p["pattern"], p["count"]) for p in classes["expected"]] == [
        ("compound push", 2), ("git status *", 1)
    ]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
