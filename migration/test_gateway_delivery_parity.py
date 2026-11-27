"""Python-side freshness guard for the native crash-safe delivery fixtures.

Re-runs the AST assertions against the real gateway source and replays every recorded obligation,
retry, notice, media and queue scenario through the pinned Python mirror on each invocation, then
checks the committed fixture still matches. The Rust replay lives in
``rust/hermes_backend/tests/gateway_delivery_parity.rs``.

Run with the pinned test python:
    <test python> migration/test_gateway_delivery_parity.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_delivery_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_delivery.json"


def test_gateway_delivery_source_shapes_still_hold() -> None:
    """Re-read the real constants / ext sets / dataclass fields with ast and assert them."""
    shapes = gen.verify_source_shapes()
    assert shapes["constants"]["MAX_ATTEMPTS"] == 3
    assert shapes["constants"]["RETRY_BACKOFF_SECONDS"] == [30.0, 120.0]
    assert shapes["constants"]["FLOOD_ERROR_PREFIX"] == "flood_control:"
    assert shapes["constants"]["FLOOD_RETRY_CAP_SECONDS"] == 900.0
    assert shapes["constants"]["WATCH_MAX_INJECTION_ATTEMPTS"] == 8
    assert shapes["dataclass_fields"]["OwnerStamp"] == ["pid", "started_at"]
    assert len(shapes["dataclass_fields"]["ClaimedObligation"]) == 14
    assert "compute_obligation_id" in shapes["functions"]["delivery_ledger"]
    assert "_mark_internal_notification" in shapes["functions"]["run_notifications"]


def test_gateway_delivery_fixture_matches_python_source() -> None:
    doc = json.loads(FIXTURE.read_text(encoding="utf-8"))
    cases = doc["cases"]
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["family"]] = counts.get(case["family"], 0) + 1
    assert counts == {
        "obligation": 7,
        "completion": 3,
        "notice": 6,
        "retry": 6,
        "media": 5,
        "queue": 3,
    }, counts
    assert len(cases) == 30

    fresh = gen.build_fixture()
    assert fresh == doc, (
        "gateway_delivery.json no longer matches the pinned Python source/AST shapes; "
        "re-run gen_gateway_delivery_fixtures.py and commit the refreshed fixture"
    )

    by_name = {case["name"]: case for case in fresh["cases"]}
    assert len(by_name) == len(cases)
    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        # Recompute the verdict from the *recorded* facts (not the regenerated ones) so a change
        # to a fact default cannot hide a stale expected value.
        assert gen.decide(recorded["facts"]) == recorded["expected"], (
            f"{name}: recorded verdict disagrees with the pinned Python mirror"
        )


def test_gateway_delivery_recorded_verdicts_fail_closed() -> None:
    """Invariants that must hold regardless of what the Rust port computes."""
    doc = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in doc["cases"]:
        expected = case["expected"]
        if expected["completion_delivered"]:
            assert expected["completion_action"] == "complete", case["name"]
        if expected["claim_adopted"]:
            assert expected["claim_action"] == "adopt", case["name"]
            assert expected["claim_attempts"] == case["facts"]["attempts"], case["name"]
        if expected["media_delivered"]:
            assert expected["media_eligible"] and not expected["media_uncertain"], case["name"]
        if expected["retry_not_before"] is None:
            assert expected["retry_class"] in {"dead_target", "final"}, case["name"]
        assert expected["marked_text"].endswith(gen.INTERNAL_NOTIFICATION_FOOTER), case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
