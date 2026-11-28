"""Freshness guard for the F10 gateway-rooms decision contract fixture.

Re-derives every case from the real Python/TypeScript sources via
``gen_gateway_rooms_fixtures`` and compares them with the committed fixture. The
Rust replay is ``rust/hermes_backend/tests/gateway_rooms_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_rooms_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_rooms.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_sources() -> None:
    """Byte-for-byte fresh against the re-derived case tables and AST probes."""
    assert _committed() == gen.build_fixture()


def test_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-rooms-v1"
    assert "no fs/env/clock/socket" in data["partial"]
    assert data["source"].startswith("gateway/hosted_room_router.py")
    assert len(cases) == 64
    assert len({case["id"] for case in cases}) == len(cases)
    assert all(set(case) == {"id", "facts", "expected"} for case in cases)
    assert all(set(case["facts"]) == {"room", "bot_chat", "subagents", "delivery"} for case in cases)


def test_constants_are_the_pinned_python_defaults() -> None:
    constants = _committed()["constants"]
    assert constants == gen.python_defaults()
    assert constants["subagent_tail_bytes"] == 16384
    assert constants["subagent_snapshot_fields"] == [
        "subagent_id", "parent_id", "depth", "goal", "delegation_id", "model",
        "started_at", "status", "tool_count", "last_tool", "accepting_steer",
    ]
    assert constants["canonical_chat_title"] == "Bot Chat"
    assert constants["profile_session_list_limit"] == 200
    assert constants["min_discussion_members"] == 2
    assert constants["max_discussion_members"] == 6
    assert constants["capability_digest_hex_len"] == 64
    assert constants["reserved_mention_handles"] == ["all", "everyone"]
    assert constants["err_invalid_params"] == 4000
    assert constants["err_no_authority"] == 4001
    assert constants["delegations_always_empty"] is True
    assert constants["last_tool_is_last_started"] is True
    assert constants["recency_never_wins"] is True


def test_room_membership_and_routing_contract() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["room_everyone_unaddressed"]["expected"]["room"]["responders"] == [
        "m-ada", "m-lin", "m-kai",
    ]
    assert by_id["room_mention_single"]["expected"]["room"]["responders"] == ["m-lin"]
    assert by_id["room_mention_all"]["expected"]["room"]["action"] == "everyone"
    assert by_id["room_scheduled_notice_none"]["expected"]["room"]["action"] == "none"
    assert by_id["room_thread_reply_bypasses_lead"]["expected"]["room"]["bypassed_routing"] is True
    assert by_id["room_lead_pending"]["expected"]["room"]["action"] == "lead_pending"
    assert by_id["room_lead_assigned"]["expected"]["room"]["responders"] == ["m-lin", "m-kai"]
    assert by_id["room_lead_fallback_terminal"]["expected"]["room"]["responders"] == ["m-ada"]
    assert by_id["room_auto_pending"]["expected"]["room"]["action"] == "route_pending"
    assert by_id["room_auto_router_members"]["expected"]["room"]["responders"] == ["m-lin", "m-kai"]
    assert by_id["room_auto_router_everyone"]["expected"]["room"]["action"] == "routed"
    assert by_id["room_auto_router_invalid_falls_back"]["expected"]["room"]["responders"] == [
        "m-ada", "m-lin", "m-kai",
    ]
    # The strict router answer is parsed on the same facts; an invalid answer is rejected there.
    assert by_id["room_auto_router_invalid_falls_back"]["expected"]["router_answer"]["valid"] is False
    assert by_id["room_auto_router_everyone"]["expected"]["router_answer"]["everyone"] is True
    assert by_id["room_lead_assigned"]["expected"]["assignment_answer"]["member_ids"] == [
        "m-lin", "m-kai",
    ]


def test_canonical_bot_chat_is_title_based_and_fails_closed() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["bot_exact_title_open"]["expected"]["bot_chat"]["action"] == "open"
    assert by_id["bot_compression_tip_open"]["expected"]["bot_chat"]["opened_id"] == "tip-9"
    assert by_id["bot_recency_never_wins"]["expected"]["bot_chat"]["registry_id"] == "aaa-canonical"
    assert by_id["bot_title_conflict_adopt_winner"]["expected"]["bot_chat"]["action"] == "adopt"
    assert by_id["bot_background_miss_no_action"]["expected"]["bot_chat"]["action"] == "no_action"
    assert by_id["bot_no_pointer_mint"]["expected"]["bot_chat"]["action"] == "mint"
    for case_id in (
        "bot_registry_failure_refused",
        "bot_live_pointer_probe_refused",
        "bot_probe_other_error_refused",
        "bot_title_conflict_unresolved_refused",
    ):
        verdict = by_id[case_id]["expected"]["bot_chat"]
        assert verdict["action"] == "refuse", case_id
        assert verdict["refusal"], case_id
        assert verdict["opened_id"] == "", case_id
        assert verdict["registry_id"] == "", case_id


def test_subagent_projection_owner_lineage_and_no_recency() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert len(by_id["subagents_exact_owner_only"]["expected"]["subagents"]["subagents"]) == 1
    lineage = by_id["subagents_lineage_tip_visible"]["expected"]["subagents"]
    assert [row["subagent_id"] for row in lineage["subagents"]] == ["child-2"]
    for case_id in (
        "subagents_foreign_record_hidden",
        "subagents_foreign_transport_hidden",
        "subagents_stale_generation_hidden",
    ):
        assert by_id[case_id]["expected"]["subagents"]["subagents"] == [], case_id
    sorted_ids = [row["subagent_id"] for row in
                  by_id["subagents_recency_ignored_and_sorted"]["expected"]["subagents"]["subagents"]]
    assert sorted_ids == ["child-a", "child-b"]  # started_at 10 vs 900, newest foreign hidden
    async_rows = by_id["subagents_async_unit_hidden"]["expected"]["subagents"]["subagents"]
    assert [row["subagent_id"] for row in async_rows] == ["child-1"]
    last_tool = by_id["subagents_last_tool_and_child_session"]["expected"]["subagents"]["subagents"][0]
    assert last_tool["last_tool"] == "terminal"
    assert last_tool["child_session_id"] == "child-store-1"
    assert all(case["expected"]["subagents"]["delegations"] == [] for case in _committed()["cases"])


def test_tail_and_control_authority_contract() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["tail_available_short"]["expected"]["tail"]["available"] is True
    assert by_id["tail_available_short"]["expected"]["tail"]["truncated"] is False
    clamped = by_id["tail_available_truncated"]["expected"]["tail"]
    assert clamped["available"] is True and clamped["truncated"] is True
    assert len(clamped["text"]) == 16384
    for case_id in ("tail_finished_unavailable", "tail_foreign_unavailable"):
        tail = by_id[case_id]["expected"]["tail"]
        assert tail["available"] is False and tail["text"] == "" and tail["truncated"] is False
    assert by_id["tail_missing_authority_error_4001"]["expected"]["tail"]["error"] == 4001

    queued = by_id["steer_queued_accepted"]["expected"]["steer"]
    assert queued["accepted"] is True and queued["status"] == "queued" and queued["missed_steer"] is False
    assert by_id["steer_missed_steer_flag"]["expected"]["steer"]["missed_steer"] is True
    for case_id, reason in (
        ("steer_foreign_generation_rejected", "foreign_generation"),
        ("steer_foreign_transport_rejected", "foreign_transport"),
        ("steer_retired_rejected", "retired"),
        ("steer_empty_text_rejected", "empty_text"),
        ("steer_missing_authority_rejected", "no_authority"),
        ("interrupt_foreign_transport_rejected", "foreign_transport"),
        ("interrupt_missing_authority_rejected", "no_authority"),
    ):
        verdict = by_id[case_id]["expected"]
        control = verdict["steer"] if case_id.startswith("steer_") else verdict["interrupt"]
        assert control["reject"] == reason, case_id
        if case_id.startswith("steer_"):
            assert control["accepted"] is False, case_id
            assert control["status"] == "rejected", case_id
        else:
            assert control["found"] is False and control["rejected"] is True, case_id
    assert by_id["interrupt_exact_owner_found"]["expected"]["interrupt"]["found"] is True
    assert by_id["interrupt_subtree_via_ancestor_found"]["expected"]["interrupt"]["found"] is True
    assert by_id["interrupt_legacy_in_process_found"]["expected"]["interrupt"]["found"] is True


def test_profile_routed_delivery_targets_fail_closed() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["delivery_local_roster_valid"]["expected"]["delivery"]["valid"] is True
    assert by_id["delivery_peer_target_valid"]["expected"]["delivery"]["targets"][0]["kind"] == "peer"
    for case_id in (
        "delivery_local_unknown_profile_rejected",
        "delivery_peer_bad_digest_rejected",
        "delivery_peer_profile_mismatch_rejected",
        "delivery_duplicate_handles_rejected",
        "delivery_reserved_handle_rejected",
        "delivery_too_few_members_rejected",
        "delivery_remote_member_fields_rejected",
    ):
        verdict = by_id[case_id]["expected"]["delivery"]
        assert verdict["valid"] is False, case_id
        assert verdict["failures"], case_id
        assert verdict["failures"] == sorted(verdict["failures"]), case_id


def test_no_secrets_or_client_paths_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in ("Bearer ", "sk-", "api_key_value", "C:\\", "/home/", "session.transcript:"):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
