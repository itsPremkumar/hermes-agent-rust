"""Freshness guard for the TRANSCRIPT / MESSAGE PROJECTION decision core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_transcript_fixtures.py`` and compares it byte-for-byte with the
committed ``migration/fixtures/gateway_transcript.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_transcript_parity.rs`` (module
``rust/hermes_backend/src/gateway_transcript.rs``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_transcript_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_transcript.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_fiftynine_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-transcript-v1"
    assert "no fs/db/socket/clock/env/credential reads" in data["partial"]
    assert any("gateway_files" in src for src in data["source"])
    assert len(cases) == 59
    assert len({case["id"] for case in cases}) == 59  # unique ids

    expected_keys = {
        "access", "params", "cursor", "page", "messages", "handoffs", "rows",
        "snapshot", "identity", "refresh",
    }
    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == expected_keys
        assert set(case["expected"]["params"]) == {"verdict", "effective_limit"}
        assert set(case["expected"]["cursor"]) == {
            "verdict", "key", "segment", "through", "state", "whole", "effective_limit",
        }
        assert set(case["expected"]["page"]) == {
            "taken", "kept", "sent", "bounded", "bounded_chars", "more",
        }
        assert set(case["expected"]["snapshot"]) == {
            "verdict", "fields", "session_id", "stored_session_id", "message_count",
            "messages_omitted", "display_requested", "running", "authority_epoch",
            "replay_epoch", "last_sequence", "subscription_id", "revision",
            "execution_generation", "pending_count", "prompts", "open_requests", "profile",
        }
        assert set(case["expected"]["identity"]) == {
            "resolved_title", "derived_title", "session_id_valid", "profile_name_valid",
        }
        assert set(case["expected"]["refresh"]) == {"request", "invalidate"}


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["max_page_rows"] == 500
    assert constants["page_bytes"] == 2 * 1024 * 1024
    assert constants["tool_run"] == 64
    assert constants["cursor_tag"] == "t4"
    assert constants["cursor_tag_unscoped"] == "t3"
    assert constants["cursor_max_chars"] == 1024
    assert constants["int_max"] == 2**63
    assert constants["snippet_before"] == 40
    assert constants["snippet_len"] == 120
    assert constants["context_chars"] == 200
    assert constants["turn_failure_detail_limit"] == 240
    assert constants["turn_prompt_echo_window"] == 24
    assert constants["turn_prompt_echo_max_prompt"] == 65536
    assert constants["compression_chain_cap"] == 1000
    assert "password" not in constants["transcript_fields"]
    assert "compacted_messages" in constants["bounded_keys"]
    assert len(constants["snapshot_fields"]) == 19
    assert constants["snapshot_fields"][:3] == ["session_id", "stored_session_id", "messages"]


def test_params_and_cursor_validation_fail_closed() -> None:
    by_id = _by_id(_committed())
    assert by_id["params_valid_defaults"]["expected"]["params"]["effective_limit"] == 100
    for case_id in (
        "params_unknown_field_invalid", "params_empty_session_invalid",
        "params_limit_out_of_range", "params_bad_order", "params_int_cursor_invalid",
        "params_empty_subagent_invalid",
    ):
        assert by_id[case_id]["expected"]["params"]["verdict"] == "invalid_params"
        assert by_id[case_id]["expected"]["params"]["effective_limit"] == 0

    assert by_id["cursor_start"]["expected"]["cursor"]["verdict"] == "start"
    valid = by_id["cursor_valid_oldest"]["expected"]["cursor"]
    assert valid["verdict"] == "valid"
    assert valid["key"] == [3, 41]
    assert valid["through"] == 99
    assert valid["whole"] is True
    assert by_id["cursor_unscoped_t3_valid"]["expected"]["cursor"]["whole"] is None
    for case_id in ("cursor_foreign_session_invalid", "cursor_too_long_invalid"):
        assert by_id[case_id]["expected"]["cursor"]["verdict"] == "invalid"
    # An invalid cursor, like a foreign profile, emits NO rows and NO snapshot.
    hidden = by_id["cursor_invalid_hides_rows"]["expected"]
    assert hidden["cursor"]["verdict"] == "invalid"
    assert hidden["rows"] == [] and hidden["messages"] == [] and hidden["handoffs"] == []
    assert hidden["snapshot"]["verdict"] == "denied" and hidden["snapshot"]["fields"] == []


def test_foreign_profile_emits_no_snapshot() -> None:
    by_id = _by_id(_committed())
    for case_id in (
        "cursor_foreign_profile_denied", "cursor_declared_profile_mismatch",
        "snapshot_unstamped_owner",
    ):
        verdict = by_id[case_id]["expected"]
        assert verdict["access"]["verdict"] == "foreign_profile_denied"
        assert verdict["access"]["profile"] == ""
        assert verdict["snapshot"]["verdict"] == "denied"
        assert verdict["rows"] == []


def test_page_windows_and_bounding() -> None:
    by_id = _by_id(_committed())
    assert by_id["page_empty"]["expected"]["page"] == {
        "taken": 0, "kept": 0, "sent": None, "bounded": False, "bounded_chars": 0, "more": False,
    }
    assert by_id["page_take_limit"]["expected"]["page"]["taken"] == 3
    assert by_id["page_take_tool_run"]["expected"]["page"]["taken"] == 3
    assert by_id["page_take_latest_tool_run"]["expected"]["page"]["taken"] == 3
    assert by_id["page_fit_halve"]["expected"]["page"]["kept"] == 2
    assert by_id["page_sent_oldest"]["expected"]["page"]["sent"] == 3
    assert by_id["page_sent_latest"]["expected"]["page"]["sent"] == 1
    bounded = by_id["page_fit_bounded"]["expected"]["page"]
    assert bounded["bounded"] is True and bounded["bounded_chars"] == 6


def test_message_projection_and_tool_rendering() -> None:
    by_id = _by_id(_committed())
    assert by_id["msg_str_content"]["expected"]["messages"] == [
        {"role": "user", "text": "hello"}
    ]
    assert by_id["msg_parts_text_image_urls"]["expected"]["messages"][0]["text"] == (
        "look\ndata:image/png;base64,AAAA"
    )
    assert by_id["msg_parts_inline_images_false"]["expected"]["messages"][0]["text"] == (
        "look\n[image]"
    )
    assert by_id["msg_image_placeholder"]["expected"]["messages"][0]["text"] == "[image]"
    assert by_id["msg_audio_placeholder"]["expected"]["messages"][0]["text"] == "[audio]"
    for case_id in (
        "msg_hidden_display_kind_skipped", "msg_system_marker_skipped",
        "msg_unknown_role_skipped", "msg_assistant_empty_dropped",
    ):
        assert by_id[case_id]["expected"]["messages"] == []
    tool = by_id["msg_tool_call_rendering"]["expected"]["messages"][0]
    assert tool["name"] == "write_file" and tool["context"] == "ctx"
    assert tool["content"] == "done" and tool["args"] == {"path": "a.txt"}
    assert by_id["msg_tool_row_no_call_uses_tool_name"]["expected"]["messages"][0]["name"] == (
        "shell"
    )
    assert by_id["msg_assistant_detail_only_kept"]["expected"]["messages"][0]["reasoning"] == (
        "why"
    )
    assert by_id["msg_timestamp_row_id"]["expected"]["messages"][0]["timestamp"] == 12.5
    assert by_id["msg_user_withheld_text"]["expected"]["messages"][0]["text"] == "what I typed"
    assert by_id["msg_user_skill_invocation"]["expected"]["messages"][0]["display_kind"] == (
        "skill_invocation"
    )
    # A hidden assistant row is not painted, but its tool call still labels the tool row.
    assert by_id["msg_hidden_call_still_labels_tool"]["expected"]["messages"][0]["name"] == (
        "patch"
    )


def test_handoff_boundaries_and_snapshot_assembly() -> None:
    by_id = _by_id(_committed())
    handoff = by_id["handoff_row_system"]["expected"]["handoffs"][0]
    assert handoff["row_kind"] == "compaction" and handoff["role"] == "system"
    assert handoff["compacted_messages"] == 7 and handoff["timestamp"] == 12.0
    assert by_id["handoff_row_no_summary"]["expected"]["handoffs"] == []
    rows = by_id["handoff_entries_placement"]["expected"]["rows"]
    assert [row["row_kind"] for row in rows] == ["message", "compaction", "message"]

    all_fields = by_id["snapshot_allowed_all_fields"]["expected"]["snapshot"]
    assert all_fields["fields"] == list(gen.SNAPSHOT_FIELDS)
    assert by_id["snapshot_running_true"]["expected"]["snapshot"]["running"] is True
    only_one = by_id["snapshot_open_requests_filter"]["expected"]["snapshot"]["open_requests"]
    assert [request["id"] for request in only_one] == ["srq-1"]
    locked = by_id["snapshot_open_requests_locked_answers"]["expected"]["snapshot"]
    assert locked["open_requests"][0]["params"]["answers"] == {"q1": "yes"}
    assert by_id["snapshot_prompts_passthrough"]["expected"]["snapshot"]["prompts"][0]["kind"] == (
        "approval"
    )


def test_identity_and_refresh_shape() -> None:
    by_id = _by_id(_committed())
    assert by_id["identity_title_present"]["expected"]["identity"]["resolved_title"] == "My chat"
    assert by_id["identity_derived_title"]["expected"]["identity"]["derived_title"] == "Fix the"
    assert by_id["identity_blank"]["expected"]["identity"]["resolved_title"] is None
    assert by_id["identity_session_id_invalid"]["expected"]["identity"]["session_id_valid"] is False
    assert by_id["identity_profile_invalid"]["expected"]["identity"]["profile_name_valid"] is False

    assert by_id["refresh_request_profile_key"]["expected"]["refresh"]["request"] == {
        "epoch": 5, "key": "prompt_refresh.epoch",
    }
    assert by_id["refresh_request_session_key"]["expected"]["refresh"]["request"]["key"] == (
        "prompt_refresh.epoch:s-9"
    )
    rebuild = by_id["refresh_invalidate_rebuild"]["expected"]["refresh"]["invalidate"]
    assert rebuild["rebuild"] is True and rebuild["epoch_after"] == 4
    assert rebuild["rewrite_sessions"] == ["a", "b"]
    assert rebuild["rewrite_columns"] == [
        "system_prompt", "system_prompt_hash", "model_config.prompt_refresh_epoch",
    ]
    noop = by_id["refresh_invalidate_noop"]["expected"]["refresh"]["invalidate"]
    assert noop["rebuild"] is False and noop["rewrite_sessions"] == []

    # No verdict ever carries a content/secret carrier; only opaque injected text.
    forbidden = {"api_key", "token", "secret_value", "password", "data_url", "bytes_data"}
    for case in _committed()["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
