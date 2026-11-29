"""Freshness guard for the TELEGRAM adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with the
stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_telegram_parity.rs``. Freshness only —
no crate build, PTB SDK, network, clock, filesystem walk, env read, secret access or token.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_telegram_fixtures import (  # noqa: E402
    AUTH_KEYS,
    AUTH_VERDICT_KEYS,
    BOT_API_MAX_COMMANDS,
    CMD_NAME_LIMIT,
    COMMAND_DESC_CAP,
    COMMAND_KEYS,
    COMMAND_VERDICT_KEYS,
    DEDUP_KEYS,
    DEDUP_VERDICT_KEYS,
    DEFAULT_DEDUP_TTL_MS,
    DEFAULT_MAX_DOC_BYTES,
    DEFAULT_MENU_MAX_COMMANDS,
    DEFAULT_SEEN_CAP,
    DEFAULT_UNAUTHORIZED_DM,
    ENTRY_KEYS,
    EVENT_KEYS,
    FACT_KEYS,
    IDENTITY_KEYS,
    IDENTITY_VERDICT_KEYS,
    MEDIA_KEYS,
    MEDIA_VERDICT_KEYS,
    MENU_DESC_CAP,
    OUTBOUND_KEYS,
    OUTBOUND_VERDICT_KEYS,
    REFUSAL_REASONS,
    ROUTING_KEYS,
    SCHEMA,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_telegram.json"

_FAIL_CLOSED = frozenset({
    "auth_unbound_secondary", "auth_unscoped_multiplex", "auth_unknown_chat",
    "auth_unserved_route", "auth_wrong_bot_delivery", "auth_no_delivery_adapter",
})
_SHAPES = {
    "event": EVENT_KEYS, "command": COMMAND_KEYS, "auth": AUTH_KEYS,
    "identity": IDENTITY_KEYS, "media": MEDIA_KEYS, "dedup": DEDUP_KEYS,
    "outbound": OUTBOUND_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_KEYS, "command": COMMAND_VERDICT_KEYS, "auth": AUTH_VERDICT_KEYS,
    "identity": IDENTITY_VERDICT_KEYS, "media": MEDIA_VERDICT_KEYS,
    "dedup": DEDUP_VERDICT_KEYS, "outbound": OUTBOUND_VERDICT_KEYS,
}


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-telegram-v1"
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("plugins/platforms/telegram/adapter.py")
    assert "gateway/platforms/base.py" in data["source"]
    assert "hermes_cli/commands_platforms.py" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert data["defaults"] == {
        "dedup_ttl_ms": 86400 * 1000,
        "seen_cap": 4096,
        "menu_max_commands": 60,
        "bot_api_max_commands": 100,
        "command_name_limit": 32,
        "command_desc_cap": 256,
        "menu_desc_cap": 40,
        "max_doc_bytes": 20 * 1024 * 1024,
        "self_hosted_max_doc_bytes": 2 * 1024 * 1024 * 1024,
        "unauthorized_dm_behavior": "ignore",
        "media_kinds": ["photo", "video", "video_note", "audio", "voice", "document", "sticker", "animation"],
    }


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 60 <= len(recorded) <= 90
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        for key, keys in _SHAPES.items():
            assert tuple(case["input"][key]) == keys, (name, key)
        for key, keys in _VERDICT_SHAPES.items():
            assert tuple(case["expected"][key]) == keys, (name, key)
        for row in case["input"]["command"]["entries"]:
            assert tuple(row) == ENTRY_KEYS, name


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_python_defaults_and_decision_vocabulary() -> None:
    assert (DEFAULT_DEDUP_TTL_MS, DEFAULT_SEEN_CAP, DEFAULT_MENU_MAX_COMMANDS) == (
        86400 * 1000, 4096, 60,
    )
    assert (BOT_API_MAX_COMMANDS, CMD_NAME_LIMIT, COMMAND_DESC_CAP, MENU_DESC_CAP) == (
        100, 32, 256, 40,
    )
    assert DEFAULT_MAX_DOC_BYTES == 20 * 1024 * 1024
    assert DEFAULT_UNAUTHORIZED_DM == "ignore"
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["route_message"]["decision"] == "accept"
    assert by_name["route_service_ignored"]["decision"] == "ignore"
    assert by_name["route_unknown"]["reason"] == "unknown_event"
    assert by_name["command_registered"]["command"]["name"] == "help"
    assert by_name["command_unknown"]["command"]["effective_type"] == "unknown_command"
    assert by_name["command_foreign_target_excluded"]["reason"] == "wrong_bot_address"
    assert by_name["identity_private_to_dm"]["identity"]["chat_type"] == "dm"
    assert by_name["identity_forum_topic_thread"]["identity"]["thread_id"] == "777"
    assert by_name["identity_invalid_reply_anchor"]["identity"]["reply_anchor"] == "101"
    assert by_name["media_oversized"]["media"]["reason"] == "oversized"
    assert by_name["dedup_seen"]["reason"] == "duplicate"
    assert by_name["outbound_topic_target"]["outbound"]["thread_id"] == "777"
    assert by_name["outbound_parse_fallback"]["outbound"]["parse_reason"] == "markdown_parse_fallback"
    assert by_name["outbound_parse_html"]["outbound"]["parse_mode"] == "HTML"


def test_fail_closed_refusals_and_no_wrong_bot_delivery() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert _FAIL_CLOSED <= by_name.keys()
    for name in _FAIL_CLOSED:
        expected = by_name[name]
        assert expected["decision"] == "refuse", name
        assert expected["auth"]["reason"] in REFUSAL_REASONS, name
        assert expected["prompt_cache_stable"] is True, name
    assert by_name["auth_wrong_bot_delivery"]["no_wrong_bot_delivery"] is False
    assert by_name["auth_wrong_bot_delivery"]["auth"]["reason"] == "wrong_bot"
    assert by_name["route_message"]["no_wrong_bot_delivery"] is True
    assert by_name["auth_unbound_secondary"]["auth"]["reason"] == "unbound_secondary"
    assert by_name["auth_unserved_route"]["auth"]["reason"] == "unserved_profile"
    assert by_name["auth_unknown_chat"]["auth"]["reason"] == "unknown_chat"


def test_cache_and_addressing_boundary_invariants() -> None:
    for expected in (case["expected"] for case in cases()):
        # Telegram decisions never mutate the cached prompt prefix mid-conversation.
        assert expected["prompt_cache_stable"] is True
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["menu_sanitize_and_dedupe"]["command"]["menu_commands"] == [
        "help_me:Show help", "new:New session",
    ]
    assert by_name["menu_hidden_overflow"]["command"]["hidden_count"] == 2
    assert by_name["command_own_mention_wins"]["command"]["excluded_by_address"] is False
    assert by_name["command_leading_foreign_excluded"]["command"]["excluded_by_address"] is True
    assert by_name["dedup_failed_no_receipt"]["dedup"]["receipt"] is False
    assert by_name["dedup_receipt_recorded"]["dedup"]["receipt"] is True
    assert by_name["identity_synthetic_no_anchor"]["identity"]["reply_anchor"] == ""
    assert by_name["identity_forum_no_reply_anchor"]["identity"]["reply_anchor"] == ""


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "TELEGRAM_BOT_TOKEN", "TELEGRAM_WEBHOOK_SECRET", "bot_token", "C:\\Users", "os.environ",
        "~/.hermes", "api.telegram.org",
    ):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
