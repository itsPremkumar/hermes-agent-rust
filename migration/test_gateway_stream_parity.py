"""Freshness guard for the generated gateway-stream fixture.

Re-collects every case from the pinned event / canonical contracts (read with ``ast`` and literal
source assertions) and asserts the committed bytes are unchanged. The Rust replay lives in
``rust/hermes_backend/tests/gateway_stream_parity.rs``; no gateway service, socket, clock or
pydantic model is imported.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "gateway_stream.json"


def _recorded() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_gateway_stream_fixture_matches_pinned_sources() -> None:
    generator = importlib.import_module("gen_gateway_stream_fixtures")
    assert _recorded() == generator.build_fixture(), (
        "gateway_stream.json is stale — regenerate with gen_gateway_stream_fixtures.py"
    )


def test_gateway_stream_fixture_counts_and_allowlists() -> None:
    doc = _recorded()
    assert doc["meta"]["counts"] == {
        "chunk": 8,
        "complete": 5,
        "receipt": 11,
        "plan": 11,
        "total": 35,
    }
    assert sum(len(doc[group]) for group in (
        "chunk", "complete", "receipt", "plan",
    )) == doc["meta"]["counts"]["total"]
    assert doc["meta"]["completion_statuses"] == ["complete", "error", "interrupted"]
    assert doc["meta"]["admission_statuses"] == ["queued", "started", "unknown", "terminal"]
    assert doc["meta"]["terminal_receipt_statuses"] == ["terminal", "unknown"]
    assert doc["meta"]["delta_payload_fields"] == [
        "text", "rendered", "verbose", "turn_id", "segment", "offset",
    ]
    assert doc["meta"]["complete_payload_fields"] == ["text", "usage", "status"]
    assert doc["meta"]["receipt_param_fields"] == ["session_id", "admission_id", "include_result"]
    assert doc["shapes"]["message_delta_composed_fields"] == doc["meta"]["delta_payload_fields"]
    assert doc["shapes"]["turn_status_values"] == doc["meta"]["completion_statuses"]


def test_chunk_replays_empty_drop_boundary_and_utf16_offset() -> None:
    doc = _recorded()
    cases = {case["name"]: case for case in doc["chunk"]}
    empty = cases["empty-fragments-dropped"]
    assert [d["seq"] for d in empty["expected_deltas"]] == [3, 4]
    assert empty["expected_text"] == "ab"

    boundary = cases["null-boundary"]
    assert [d["text"] for d in boundary["expected_deltas"]] == ["one", None, "two"]
    assert [d["seq"] for d in boundary["expected_deltas"]] == [1, 2, 3]
    assert [d["segment"] for d in boundary["expected_deltas"]] == [2, 2, 3]
    assert [d["offset"] for d in boundary["expected_deltas"]] == [5, 5, 5]

    emoji = cases["unicode-utf16-offset"]
    assert [d["offset"] for d in emoji["expected_deltas"]] == [0, 3]
    assert cases["all-empty"]["expected_deltas"] == []


def test_complete_payload_order_and_full_accumulated_text() -> None:
    doc = _recorded()
    case = next(c for c in doc["complete"] if c["name"] == "accumulated-across-boundary")
    assert list(case["expected"]) == ["text", "usage", "status"]
    assert case["expected"]["text"] == "onetwo"


def test_receipt_only_on_terminal_and_includes_result_only_on_terminal() -> None:
    doc = _recorded()
    receipt = {case["name"]: case["expected"] for case in doc["receipt"]}
    assert receipt["terminal-emit"]["Emit"]["params"].get("include_result") is None
    assert receipt["terminal-include-result"]["Emit"]["params"]["include_result"] is True
    assert receipt["unknown-include-result-omitted"]["Emit"]["params"].get("include_result") is None
    for name, reason in (
        ("queued-skip", "non_terminal"),
        ("started-skip", "non_terminal"),
        ("not-capable", "not_capable"),
        ("unknown-status-string", "unknown_status"),
        ("missing-session", "missing_session_id"),
        ("missing-admission", "missing_admission_id"),
        ("defaults", "unknown_status"),
    ):
        assert receipt[name] == {"Skip": {"reason": reason}}


def test_plan_frames_pin_seq_and_envelopes() -> None:
    doc = _recorded()
    cases = {case["name"]: case["expected"] for case in doc["plan"]}
    queued = cases["queued-two-deltas"]["Planned"]["plan"]
    assert queued["delta_count"] == 2 and len(queued["frames"]) == 3
    assert [frame["kind"] for frame in queued["frames"]] == [
        "message.delta", "message.delta", "message.complete",
    ]
    assert [frame["seq"] for frame in queued["frames"]] == [1, 2, 3]
    assert queued["final_text"] == "Hello, world"

    terminal = cases["terminal-with-receipt"]["Planned"]["plan"]
    assert terminal["frames"][-1]["kind"] == "prompt.receipt"
    assert terminal["frames"][-1]["seq"] is None
    assert terminal["frames"][-1]["wire"]["method"] == "prompt.receipt"
    assert terminal["frames"][-1]["wire"]["params"]["include_result"] is True

    stamped = cases["stamped-segments"]["Planned"]["plan"]
    assert [f["payload"].get("segment") for f in stamped["frames"][:3]] == [2, 2, 3]
    assert [f["payload"].get("offset") for f in stamped["frames"][:3]] == [7, 7, 7]
    assert stamped["frames"][0]["wire"]["params"]["replay_epoch"] == "epoch-9"

    for name, reason in (
        ("missing-session", "missing_session_id"),
        ("missing-admission", "missing_admission_id"),
        ("invalid-seq", "invalid_seq"),
        ("invalid-completion-status", "invalid_completion_status"),
    ):
        assert cases[name] == {"Refused": {"reason": reason}}


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
