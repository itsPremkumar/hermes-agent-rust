"""Python-side freshness guard for the native ``turn_lease`` fixtures.

Re-computes every case from the pinned helpers in ``gen_turn_lease_fixtures`` (the real
constants are imported from the pinned production modules; the three pure decisions mirror
the cited coordination.py / turn_facade_lease.py source lines over injected facts) and
asserts the committed fixture bytes still match. The Rust replay lives in
``rust/hermes_backend/tests/turn_lease_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.turn_facade_lease import (  # noqa: E402
    LEASE_TTL_SECONDS,
    LEASE_WAIT_SECONDS,
    _REFRESH_EXPIRY_MARGIN_S,
    _REFRESH_WRITE_PATIENCE_S,
)
from persistence.authority.coordination import TURN_LEASE_SWEEP_GRACE_SECONDS

from gen_turn_lease_fixtures import (
    _OPERATIONS,
    _VERDICTS,
    _build,
    _cases,
    _is_lease_expired,
    _lease_timeout_ms,
    _lease_verdict,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "turn_lease.json"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    kind = case["kind"]
    facts = case["input"]
    if kind == "timeout":
        return _lease_timeout_ms(facts)
    if kind == "expired":
        return _is_lease_expired(facts)
    if kind == "verdict":
        return _lease_verdict(facts)
    raise AssertionError(f"unknown case kind {kind}")


def test_counts() -> None:
    doc = _load()
    cases = doc["cases"]
    assert len(cases) == 24
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in
              ("timeout", "expired", "verdict")}
    assert counts == {"timeout": 4, "expired": 5, "verdict": 15}
    constants = doc["schema"]["constants_seconds"]
    assert constants == {
        "lease_ttl": LEASE_TTL_SECONDS,
        "lease_wait": LEASE_WAIT_SECONDS,
        "refresh_write_patience": _REFRESH_WRITE_PATIENCE_S,
        "refresh_expiry_margin": _REFRESH_EXPIRY_MARGIN_S,
        "turn_lease_sweep_grace": TURN_LEASE_SWEEP_GRACE_SECONDS,
        "ttl_floor": 0.1,
    }
    assert doc["schema"]["verdicts"] == list(_VERDICTS)
    assert doc["schema"]["operations"] == list(_OPERATIONS)
    assert len({case["name"] for case in cases}) == len(cases)


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
