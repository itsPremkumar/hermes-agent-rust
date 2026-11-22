"""Python-side freshness guard for the native ``handoff_policy`` fixtures.

Re-computes every case from the pinned helpers in ``gen_handoff_policy_fixtures`` (the
genuinely pure production helpers are imported there and called directly; the rest are
input-injected mirrors of the impure config/store-reading functions) and asserts the
committed fixture bytes still match. The Rust replay lives in
``rust/hermes_backend/tests/handoff_policy_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_handoff_policy_fixtures import (
    _TARGET_REASONS,
    _build,
    _cases,
    _claim,
    _claim_due,
    _eligible,
    _normalize_fail_reason,
    _payload,
    _select_target,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "handoff_policy.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    kind = case["kind"]
    facts = case["input"]
    if kind == "target":
        return _select_target(facts)
    if kind == "eligibility":
        return _eligible(facts)
    if kind == "payload":
        return _payload(facts)
    if kind == "fail_reason":
        return _normalize_fail_reason(facts["error"])
    if kind == "claim":
        return _claim(facts)
    if kind == "claim_due":
        return _claim_due(facts)
    raise AssertionError(f"unknown case kind {kind}")


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 24
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in
              ("target", "eligibility", "payload", "fail_reason", "claim", "claim_due")}
    assert counts == {"target": 5, "eligibility": 4, "payload": 5,
                      "fail_reason": 3, "claim": 5, "claim_due": 2}
    assert doc["schema"]["target_reasons"] == list(_TARGET_REASONS)
    assert len({case["name"] for case in cases}) == len(cases)


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
