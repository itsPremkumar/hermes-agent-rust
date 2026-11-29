"""Freshness guard for the SLACK adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with the
stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_slack_parity.rs``. Freshness only —
no crate build, slack-bolt SDK, network, clock, filesystem walk, env read or secret access.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_slack_fixtures import (  # noqa: E402
    ALLOW_BOTS_VALUES,
    APPROVAL_CHOICES,
    AUTHZ_KEYS,
    AUTHZ_VERDICT_KEYS,
    CONFIRM_CHOICES,
    DEDUP_KEYS,
    DEDUP_VERDICT_KEYS,
    DEFAULT_ALLOW_BOTS,
    DEFAULT_DEDUP_MAX,
    DEFAULT_DEDUP_TTL_MS,
    DEFAULT_DOCUMENT_MAX_BYTES,
    DEFAULT_MARKDOWN_BLOCK_MAX,
    DEFAULT_MAX_BLOCKS,
    DEFAULT_MAX_MESSAGE_LENGTH,
    DEFAULT_PROCESSED_TS_MAX,
    DEFAULT_REPLY_IN_THREAD,
    DEFAULT_REQUIRE_MENTION,
    DEFAULT_SECTION_MAX,
    DEFAULT_TABLE_MAX_CHARS,
    DEFAULT_TEXT_INJECT_MAX_BYTES,
    DEFAULT_THREAD_ROOT_IMAGE_MAX,
    DEFAULT_UNFURL_BLOCKS_MAX_CHARS,
    EVENT_KEYS,
    FACT_KEYS,
    INTERACTION_KEYS,
    INTERACTION_VERDICT_KEYS,
    MEDIA_KEYS,
    MEDIA_VERDICT_KEYS,
    MESSAGE_KEYS,
    OUTBOUND_KEYS,
    OUTBOUND_VERDICT_KEYS,
    PICKER_IDS,
    REFUSAL_REASONS,
    RENDER_KEYS,
    RENDER_VERDICT_KEYS,
    REPLY_KEYS,
    REPLY_VERDICT_KEYS,
    ROUTING_KEYS,
    SCHEMA,
    SLASH_KEYS,
    SLASH_VERDICT_KEYS,
    TEXT_KEYS,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_slack.json"

_FAIL_CLOSED = frozenset({
    "authz_unbound_secondary", "authz_unserved_route", "authz_wrong_bot",
    "authz_no_delivery_adapter", "authz_injected_deny", "authz_channel_not_allowed",
    "route_message_ignored_channel", "slash_unauthorized_channel",
    "interaction_approval_unauthorized", "interaction_other_requester",
})
_FACT_SHAPES = {
    "event": EVENT_KEYS, "message": MESSAGE_KEYS, "authz": AUTHZ_KEYS, "slash": SLASH_KEYS,
    "interaction": INTERACTION_KEYS, "render": RENDER_KEYS, "media": MEDIA_KEYS,
    "dedup": DEDUP_KEYS, "reply": REPLY_KEYS, "outbound": OUTBOUND_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_KEYS, "text": TEXT_KEYS, "authz": AUTHZ_VERDICT_KEYS,
    "slash": SLASH_VERDICT_KEYS, "interaction": INTERACTION_VERDICT_KEYS,
    "render": RENDER_VERDICT_KEYS, "media": MEDIA_VERDICT_KEYS, "dedup": DEDUP_VERDICT_KEYS,
    "reply": REPLY_VERDICT_KEYS, "outbound": OUTBOUND_VERDICT_KEYS,
}


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-slack-v1"
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("plugins/platforms/slack/adapter.py")
    assert "block_kit.py" in data["source"]
    assert "gateway/AGENTS.md" in data["source"]
    assert "gateway_adapters.rs" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)


def test_defaults_are_pinned() -> None:
    assert _load()["defaults"] == {
        "dedup_ttl_ms": 3600 * 1000,
        "dedup_max": 2000,
        "processed_ts_max": 5000,
        "max_message_length": 39000,
        "markdown_block_max": 11500,
        "max_blocks": 50,
        "section_max": 3000,
        "thread_root_image_max": 4,
        "document_max_bytes": 20 * 1024 * 1024,
        "text_inject_max_bytes": 100 * 1024,
        "table_max_chars": 20000,
        "unfurl_blocks_max_chars": 6000,
        "allow_bots": "none",
        "require_mention": True,
        "reply_in_thread": True,
        "dm_top_level_threads_as_sessions": True,
        "allow_bots_values": list(ALLOW_BOTS_VALUES),
        "approval_choices": sorted(APPROVAL_CHOICES),
        "confirm_choices": sorted(CONFIRM_CHOICES),
        "picker_ids": sorted(PICKER_IDS),
    }
    assert (DEFAULT_DEDUP_TTL_MS, DEFAULT_DEDUP_MAX, DEFAULT_PROCESSED_TS_MAX) == (
        3_600_000, 2000, 5000,
    )
    assert (DEFAULT_MAX_MESSAGE_LENGTH, DEFAULT_MARKDOWN_BLOCK_MAX) == (39_000, 11_500)
    assert (DEFAULT_MAX_BLOCKS, DEFAULT_SECTION_MAX, DEFAULT_THREAD_ROOT_IMAGE_MAX) == (50, 3000, 4)
    assert (DEFAULT_DOCUMENT_MAX_BYTES, DEFAULT_TEXT_INJECT_MAX_BYTES) == (
        20 * 1024 * 1024, 100 * 1024,
    )
    assert (DEFAULT_TABLE_MAX_CHARS, DEFAULT_UNFURL_BLOCKS_MAX_CHARS) == (20_000, 6000)
    assert (DEFAULT_ALLOW_BOTS, DEFAULT_REQUIRE_MENTION, DEFAULT_REPLY_IN_THREAD) == (
        "none", True, True,
    )


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 60 <= len(recorded) <= 160
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        for key, keys in _FACT_SHAPES.items():
            assert tuple(case["input"][key]) == keys, (name, key)
        for key, keys in _VERDICT_SHAPES.items():
            assert tuple(case["expected"][key]) == keys, (name, key)


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_event_routing_and_command_probe_vocabulary() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["route_message"]["decision"] == "accept"
    assert by_name["route_app_mention"]["routing"]["kind"] == "message"
    assert by_name["route_file_shared"]["routing"]["kind"] == "file_shared"
    assert by_name["route_slash"]["routing"]["kind"] == "slash"
    assert by_name["route_interaction"]["routing"]["kind"] == "interaction"
    assert by_name["route_app_home_ignored"]["decision"] == "ignore"
    assert by_name["route_unknown_event"]["reason"] == "ignored_event"
    assert by_name["route_message_duplicate"]["reason"] == "duplicate"
    assert by_name["route_message_foreign_dm"]["reason"] == "foreign_dm"
    assert by_name["reaction_added_own"]["routing"]["synthetic_text"] == "reaction:added:eyes"
    assert by_name["reaction_removed_own"]["routing"]["action"] == "removed"
    assert by_name["reaction_disabled"]["reason"] == "reaction_disabled"
    assert by_name["text_bang_known_command"]["text"]["text"] == "/compact now"
    assert by_name["text_self_mention_command"]["text"]["command"] == "deploy"
    assert by_name["text_block_text_appended"]["text"]["text"] == "see this\nquoted detail"
    assert by_name["text_empty_dropped"]["text"]["dropped"] is True


def test_slash_parsing_thread_anchor_and_ephemeral_context() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["slash_native"]["slash"]["text"] == "/deploy prod now"
    assert by_name["slash_legacy_subcommand"]["slash"]["text"] == "/compress 2 weeks"
    assert by_name["slash_legacy_freeform"]["slash"]["text"] == "what is up"
    assert by_name["slash_legacy_freeform"]["slash"]["is_command"] is False
    assert by_name["slash_legacy_empty"]["slash"]["text"] == "/help"
    assert by_name["slash_thread_from_message"]["slash"]["thread_id"] == "171.000002"
    assert by_name["slash_thread_container_only"]["slash"]["thread_id"] == "171.000003"
    assert by_name["slash_thread_message_ts_fallback"]["slash"]["thread_id"] == "171.000004"
    assert by_name["slash_ephemeral_context"]["slash"]["ephemeral_context"] is True
    assert by_name["slash_controls_running_turn"]["slash"]["lane_reserved"] is False
    assert by_name["slash_unauthorized_dm_still_dispatched"]["slash"]["drop_reason"] == ""
    assert by_name["slash_dm_allowed_outside_allowlist"]["slash"]["gated"] is False


def test_interaction_chain_is_single_resolution() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["interaction_approval_once"]["interaction"]["choice"] == "once"
    assert by_name["interaction_approval_once"]["interaction"]["settles_inline"] is True
    assert by_name["interaction_approval_deny"]["interaction"]["choice"] == "deny"
    for name in (
        "interaction_approval_unauthorized", "interaction_other_requester",
        "interaction_approval_double_click", "interaction_unknown_action",
    ):
        assert by_name[name]["decision"] == "refuse", name
    assert by_name["interaction_approval_expired"]["interaction"]["expired"] is True
    assert by_name["interaction_confirm_cancel"]["interaction"]["choice"] == "cancel"
    assert by_name["interaction_clarify_other"]["interaction"]["action"] == "await_text"
    assert by_name["interaction_picker_cancel"]["interaction"]["action"] == "dismiss"
    assert by_name["interaction_feedback"]["interaction"]["reason"] == "feedback"


def test_render_selection_and_media_caps() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    for name, expected in (
        ("render_plain_mrkdwn", "mrkdwn"), ("render_native_markdown", "markdown_blocks"),
        ("render_markdown_blocks_over_cap", "mrkdwn"), ("render_rich_blocks", "blocks"),
        ("render_multi_chunk", "mrkdwn"), ("render_block_rejection", "mrkdwn"),
    ):
        assert by_name[name]["render"]["mode"] == expected, name
    assert by_name["render_rich_blocks"]["render"]["reason"] == "table_blocks"
    assert by_name["render_rich_blocks_over_cap"]["render"]["blocks_count"] == 50
    assert by_name["render_feedback_appended"]["render"]["feedback"] is True
    assert by_name["render_broadcast_escaped"]["render"]["escape_broadcast"] is True
    assert by_name["media_voice_clip"]["media"]["media_type"] == "audio/mp4"
    assert by_name["media_document_text_inlined"]["media"]["text_inlined"] is True
    assert by_name["media_document_oversized"]["media"]["reason"] == "oversized_or_unknown"
    assert by_name["media_unresolved_stub"]["media"]["eligible"] is False
    assert by_name["media_thread_root_cap"]["media"]["thread_root_images"] == 4
    assert by_name["media_thread_root_cap"]["media"]["image_cap_exceeded"] is True


def test_reply_identity_and_outbound_target_resolution() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["reply_top_level_thread_root"]["reply"]["session_thread_id"] == "171.000001"
    assert by_name["reply_real_thread_reply"]["reply"]["reply_to_message_id"] == "171.000001"
    assert by_name["reply_flat_channel"]["reply"]["flat_reply"] is True
    assert by_name["reply_flat_synthetic_root"]["reply"]["reply_ts"] == ""
    assert by_name["reply_dm_session_per_thread"]["reply"]["chat_type"] == "dm"
    assert by_name["reply_dm_shared_session"]["reply"]["session_thread_id"] == ""
    assert by_name["reply_reaction_no_thread"]["reply"]["session_thread_id"] == "171.000001"
    assert by_name["reply_reaction_no_thread"]["reply"]["reply_to_message_id"] == ""
    for name, target_kind in (
        ("outbound_channel", "channel"), ("outbound_thread_target", "thread"),
        ("outbound_user_id", "user"), ("outbound_mention", "mention"),
        ("outbound_username", "user_name"), ("outbound_invalid_target", "invalid"),
    ):
        assert by_name[name]["outbound"]["target_kind"] == target_kind, name
    assert by_name["outbound_thread_target"]["outbound"]["thread_ts"] == "171.000001"
    assert by_name["outbound_slash_ephemeral"]["outbound"]["route"] == "ephemeral"
    assert by_name["outbound_stream_final"]["outbound"]["route"] == "stream_seal"
    assert by_name["outbound_empty_noop"]["outbound"]["route"] == "empty_noop"
    assert by_name["outbound_channel"]["outbound"]["blocks"] is True


def test_fail_closed_refusals_and_no_wrong_bot_delivery() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert _FAIL_CLOSED <= by_name.keys()
    for name in _FAIL_CLOSED:
        expected = by_name[name]
        assert expected["decision"] == "refuse", name
        assert expected["prompt_cache_stable"] is True, name
    for name, reason in (
        ("authz_unbound_secondary", "unbound_secondary"),
        ("authz_unserved_route", "unserved_profile"),
        ("authz_wrong_bot", "wrong_bot"),
        ("authz_injected_deny", "user_denied"),
    ):
        assert by_name[name]["authz"]["reason"] == reason, name
        assert reason in REFUSAL_REASONS
    assert by_name["authz_wrong_bot"]["no_wrong_bot_delivery"] is False
    assert by_name["route_message"]["no_wrong_bot_delivery"] is True


def test_cache_boundary_and_dedupe_key() -> None:
    for expected in (case["expected"] for case in cases()):
        # Slack decisions never mutate the cached prompt prefix or toolsets mid-conversation.
        assert expected["prompt_cache_stable"] is True
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["dedup_seen_in_ttl"]["dedup"]["duplicate"] is True
    assert by_name["dedup_no_team"]["dedup"]["key"] == "171.000001"
    assert by_name["dedup_changed_event_ts"]["dedup"]["key"] == "T1:171.000002"
    assert by_name["dedup_cache_eviction"]["dedup"]["evicted"] == ["T1:171.000001"]
    assert by_name["dedup_cache_eviction"]["dedup"]["retained"] == [
        "T1:171.000005", "T1:171.000009",
    ]
    assert by_name["dedup_missing_ts"]["dedup"]["reason"] == "missing_ts"


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in ("SLACK_BOT_TOKEN", "SLACK_APP_TOKEN", "xoxb-", "xapp-", "C:\\Users", "os.environ", "~/.hermes"):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
