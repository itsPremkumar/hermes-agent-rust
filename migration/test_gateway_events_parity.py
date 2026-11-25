"""Fixture-freshness checks for the Rust gateway-event wire parity replay."""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_gateway_events_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_events.json"

# Mirrored here (not imported) so drift in the generator's allowlists is caught.
# sorted() normalizes any set-derived ordering before comparison.
FACT_KEYS: dict[str, tuple[str, ...]] = {
    "ready": (
        "transport",
        "authority_connection",
        "change_events",
        "skin_name",
        "heartbeat_capable",
        "replay_epoch",
    ),
    "message": (
        "event",
        "session_id",
        "previous_seq",
        "replay_epoch",
        "authority_epoch",
        "execution_generation",
        "admission_id",
        "message",
        "payload",
    ),
    "session": (
        "event",
        "session_id",
        "previous_seq",
        "replay_epoch",
        "authority_epoch",
        "execution_generation",
        "admission_id",
        "payload",
    ),
    "notification": (
        "event_type",
        "session_id",
        "previous_seq",
        "replay_epoch",
        "payload",
    ),
    "seq": ("previous", "has_session_id"),
    "authority": ("transport", "authority_connection"),
}
EXPECTED_KEYS: dict[str, tuple[str, ...]] = {
    "ready": ("wire", "session_authority", "heartbeat", "verdict"),
    "message": ("wire", "seq"),
    "session": ("wire", "seq"),
    "notification": ("wire", "seq"),
    "seq": ("seq",),
    "authority": ("enabled",),
}


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_gateway_events_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "gateway_events.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_gateway_events_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert 18 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert {kind: sorted(keys) for kind, keys in gen.FACT_KEYS.items()} == {
        kind: sorted(keys) for kind, keys in FACT_KEYS.items()
    }
    assert {kind: sorted(keys) for kind, keys in gen.EXPECTED_KEYS.items()} == {
        kind: sorted(keys) for kind, keys in EXPECTED_KEYS.items()
    }
    for case in cases:
        kind = case["kind"]
        assert sorted(case["facts"]) == sorted(FACT_KEYS[kind]), case["name"]
        assert sorted(case["expected"]) == sorted(EXPECTED_KEYS[kind]), case["name"]


def test_gateway_events_contract_and_emitter_are_current() -> None:
    gen._check_contract()


def test_gateway_events_ready_advertisement_and_seq_are_pinned() -> None:
    by_name = {case["name"]: case for case in _cases()}
    owner = by_name["ready_ws_owner"]
    assert owner["expected"]["session_authority"] is True
    assert owner["expected"]["verdict"] == "canonical"
    ready_params = owner["expected"]["wire"]["params"]
    assert ready_params["type"] == "gateway.ready"
    assert list(ready_params["payload"]) == [
        "skin", "change_events", "heartbeat", "replay_epoch", "session_authority"
    ]
    assert ready_params["payload"]["session_authority"] is True

    stdio = by_name["ready_stdio"]
    stdio_payload = stdio["expected"]["wire"]["params"]["payload"]
    assert "session_authority" not in stdio_payload
    assert "heartbeat" not in stdio_payload

    start = by_name["start_plain"]["expected"]
    assert start["seq"] == 1
    assert list(start["wire"]["params"]) == ["type", "session_id", "payload", "seq"]
