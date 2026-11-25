"""Freshness guard for the generated gateway-turn fixture.

Re-collects every case from the pinned canonical sources (read with ``ast`` and literal source
assertions) and asserts the committed bytes are unchanged. The Rust replay lives in
``rust/hermes_backend/tests/gateway_turn_parity.rs``; no gateway service, socket, clock or pydantic
model is imported.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "gateway_turn.json"


def _recorded() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_gateway_turn_fixture_matches_pinned_sources() -> None:
    generator = importlib.import_module("gen_gateway_turn_fixtures")
    assert _recorded() == generator.build_fixture(), (
        "gateway_turn.json is stale — regenerate with gen_gateway_turn_fixtures.py"
    )


def test_gateway_turn_fixture_counts_and_allowlists() -> None:
    doc = _recorded()
    assert doc["meta"]["counts"] == {
        "rewrite": 6,
        "reply": 5,
        "admission": 14,
        "settle": 10,
        "plan": 11,
        "total": 46,
    }
    assert sum(len(doc[group]) for group in (
        "rewrite", "reply", "admission", "settle", "plan",
    )) == doc["meta"]["counts"]["total"]
    # Both Python declarations of the receipt must pin the same seven fields in the same order.
    assert doc["shapes"]["admission_status_fields"] == doc["shapes"]["admission_receipt_fields"]
    assert doc["shapes"]["session_ref_fields"] == ["profile_id", "session_id"]
    assert doc["meta"]["statuses"] == ["queued", "started", "unknown", "terminal"]
    assert doc["meta"]["rewrite_methods"] == ["prompt.submit", "session.steer", "session.redirect"]
    assert doc["meta"]["frame_sequence"] == [
        "admission_receipt",
        "session.info",
        "message.start",
        "message.delta",
        "message.complete",
        "prompt.receipt",
    ]
    assert doc["meta"]["completion_statuses"] == ["complete", "error", "interrupted"]


def test_fail_closed_and_identity_pin_cases() -> None:
    doc = _recorded()
    admission = {case["name"]: case["expected"] for case in doc["admission"]}
    assert admission["defaults-fail-closed"] == {"Refused": {"reason": "unknown_session"}}
    for name, reason in (
        ("unknown-session", "unknown_session"),
        ("busy", "session_busy"),
        ("wrong-session", "wrong_session"),
        ("wrong-profile-home", "wrong_profile_home"),
    ):
        assert admission[name] == {"Refused": {"reason": reason}}
    # The server admission id is never rewritten to the prepared input id.
    reply = next(case for case in doc["reply"] if case["name"] == "prompt.submit/with-ref")
    assert reply["expected"]["admission_id"] == "adm-1"
    assert reply["expected"]["input_id"] == "prepared-id"
    assert reply["expected"]["target_profile_home"] == "/home/u"
    assert reply["expected"]["target_session_id"] == "stored-sid"


def test_plan_frames_pin_ids_and_seq() -> None:
    doc = _recorded()
    case = next(case for case in doc["plan"] if case["name"] == "queued-two-deltas")
    plan = case["expected"]["Planned"]["plan"]
    assert plan["frame_count"] == len(plan["frames"]) == 6  # queued: no prompt.receipt
    frames = plan["frames"]
    assert [frame["kind"] for frame in frames] == [
        "admission_receipt",
        "session.info",
        "message.start",
        "message.delta",
        "message.delta",
        "message.complete",
    ]
    assert [frame["seq"] for frame in frames] == [None, 1, 2, 3, 4, 5]
    assert [frame["id"] for frame in frames] == ["r1", None, None, None, None, None]
    assert all(frame["session_id"] == "stored-sid" for frame in frames)
    for frame in frames:
        assert frame["wire"]["jsonrpc"] == "2.0"

    terminal = next(
        case for case in doc["plan"] if case["name"] == "terminal-with-prompt-receipt"
    )
    terminal_frames = terminal["expected"]["Planned"]["plan"]["frames"]
    assert terminal_frames[-1]["kind"] == "prompt.receipt"
    assert terminal_frames[-1]["channel"] == "client_request"
    assert terminal_frames[-1]["id"] == "r2"
    assert terminal_frames[-1]["seq"] is None


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
