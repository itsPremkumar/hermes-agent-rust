"""Freshness guard for the DISCORD adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with
the stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_discord_parity.rs``. Freshness only —
no crate build, discord.py SDK, network, clock, filesystem walk, env read or secret access.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_discord_fixtures import (  # noqa: E402
    APP_TEXT_LIMIT,
    AUTH_KEYS,
    AUTH_VERDICT_KEYS,
    BUTTON_LABEL_LIMIT,
    CHOICE_LIMIT,
    COMMAND_KEYS,
    COMMAND_VERDICT_KEYS,
    DEDUP_KEYS,
    DEDUP_MAX_SIZE,
    DEDUP_TTL_MS,
    DEDUP_VERDICT_KEYS,
    DEFAULT_ALLOW_ALL_USERS,
    DEFAULT_ALLOW_BOTS,
    DEFAULT_AUTO_THREAD,
    DEFAULT_BOTS_REQUIRE_INLINE_MENTION,
    DEFAULT_IGNORE_NO_MENTION,
    DEFAULT_REQUIRE_MENTION,
    DEFAULT_THREAD_REQUIRE_MENTION,
    EMBED_TITLE_LIMIT,
    EVENT_KEYS,
    FACT_KEYS,
    IDENTITY_KEYS,
    IDENTITY_VERDICT_KEYS,
    MAX_ATTACHMENT_BYTES,
    MAX_MESSAGE_LENGTH,
    MEDIA_KEYS,
    MEDIA_VERDICT_KEYS,
    PROFILE_KEYS,
    PROFILE_VERDICT_KEYS,
    REFUSAL_REASONS,
    ROUTING_KEYS,
    SCHEMA,
    SHAPE_KEYS,
    SHAPE_VERDICT_KEYS,
    VALID_ALLOW_BOTS,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_discord.json"

_FAIL_CLOSED = frozenset({
    "route_message_self_echo", "route_message_nonconversational", "route_message_duplicate",
    "auth_no_allowlist_refused", "auth_unknown_guild", "auth_unknown_channel",
    "auth_bot_none_refused", "profile_unbound_secondary", "profile_unscoped_gate",
    "profile_unknown_chat", "profile_unknown_guild", "profile_unserved_route",
    "profile_wrong_bot_delivery", "profile_no_delivery_adapter",
})
_SHAPES = {
    "event": EVENT_KEYS, "command": COMMAND_KEYS, "identity": IDENTITY_KEYS,
    "auth": AUTH_KEYS, "shape": SHAPE_KEYS, "media": MEDIA_KEYS,
    "dedup": DEDUP_KEYS, "profile": PROFILE_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_KEYS, "command": COMMAND_VERDICT_KEYS,
    "identity": IDENTITY_VERDICT_KEYS, "auth": AUTH_VERDICT_KEYS,
    "shape": SHAPE_VERDICT_KEYS, "media": MEDIA_VERDICT_KEYS,
    "dedup": DEDUP_VERDICT_KEYS, "profile": PROFILE_VERDICT_KEYS,
}


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-discord-v1"
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("plugins/platforms/discord/adapter.py")
    assert "adapter_slash_auth.py" in data["source"]
    assert "gateway/platforms/base.py" in data["source"]
    assert "gateway/AGENTS.md" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert data["defaults"] == {
        "allow_bots": "none",
        "require_mention": True,
        "bots_require_inline_mention": True,
        "thread_require_mention": False,
        "auto_thread": True,
        "dedup_ttl_ms": 300 * 1000,
        "dedup_max_size": 2000,
        "max_attachment_bytes": 32 * 1024 * 1024,
        "max_message_length": 4096,
        "app_command_text_limit": 100,
        "choice_limit": 25,
        "button_label_limit": 80,
        "embed_title_limit": 256,
    }


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 100 <= len(recorded) <= 160
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        for key, keys in _SHAPES.items():
            assert tuple(case["input"][key]) == keys, (name, key)
        for key, keys in _VERDICT_SHAPES.items():
            assert tuple(case["expected"][key]) == keys, (name, key)


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_python_defaults_and_decision_vocabulary() -> None:
    assert (DEFAULT_ALLOW_BOTS, DEFAULT_REQUIRE_MENTION) == ("none", True)
    assert (DEFAULT_BOTS_REQUIRE_INLINE_MENTION, DEFAULT_THREAD_REQUIRE_MENTION) == (True, False)
    assert (DEFAULT_AUTO_THREAD, DEFAULT_ALLOW_ALL_USERS, DEFAULT_IGNORE_NO_MENTION) == (True, False, True)
    assert (CHOICE_LIMIT, APP_TEXT_LIMIT, BUTTON_LABEL_LIMIT, EMBED_TITLE_LIMIT) == (25, 100, 80, 256)
    assert (DEDUP_TTL_MS, DEDUP_MAX_SIZE) == (300 * 1000, 2000)
    assert (MAX_ATTACHMENT_BYTES, MAX_MESSAGE_LENGTH) == (32 * 1024 * 1024, 4096)
    assert set(VALID_ALLOW_BOTS) == {"none", "mentions", "all"}
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["route_message"]["decision"] == "accept"
    assert by_name["route_typing_ignored"]["decision"] == "ignore"
    assert by_name["command_integer"]["command"]["coercion"] == "integer"
    assert by_name["command_autocomplete_authorized"]["command"]["choices"][0].startswith("deploy")
    assert by_name["command_autocomplete_unauthorized"]["command"]["choices"] == []
    assert by_name["identity_auto_thread_created"]["identity"]["thread_name"] == "hey deploy now"
    assert by_name["identity_reply_anchor_resolved"]["identity"]["reply_anchor"] == "m-resolved"
    assert by_name["shape_components"]["shape"]["kind"] == "components"
    assert by_name["shape_utf16_emoji"]["shape"]["truncated"] is True
    assert by_name["media_voice_fallback"]["media"]["message_type"] == "voice"
    assert by_name["dedup_seen_in_ttl"]["dedup"]["duplicate"] is True
    assert by_name["dedup_expired"]["dedup"]["reason"] == "expired"


def test_fail_closed_refusals_and_no_wrong_bot_delivery() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert _FAIL_CLOSED <= by_name.keys()
    for name in _FAIL_CLOSED:
        expected = by_name[name]
        assert expected["decision"] == "refuse", name
        assert expected["reason"] in REFUSAL_REASONS, name
        assert expected["prompt_cache_stable"] is True, name
    assert by_name["profile_unbound_secondary"]["profile"]["reason"] == "unbound_secondary"
    assert by_name["profile_unscoped_gate"]["profile"]["scoped_gate_ok"] is False
    assert by_name["profile_unserved_route"]["profile"]["reason"] == "unserved_profile"
    assert by_name["profile_unknown_guild"]["profile"]["reason"] == "unknown_guild_or_channel"
    assert by_name["profile_wrong_bot_delivery"]["no_wrong_bot_delivery"] is False
    assert by_name["profile_shared_bot_satellite"]["decision"] == "accept"
    assert by_name["profile_group_allowed"]["no_wrong_bot_delivery"] is True


def test_cache_and_gate_boundary_invariants() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    for expected in (case["expected"] for case in cases()):
        assert expected["prompt_cache_stable"] is True
    assert by_name["auth_channel_ignored"]["auth"]["reason"] == "channel_ignored"
    assert by_name["auth_no_allowlist_refused"]["auth"]["reason"] == "no_allowlist"
    assert by_name["auth_component_no_role_data"]["auth"]["admitted"] is False
    assert by_name["auth_slash_missing_user"]["auth"]["reason"] == "user_not_allowed"
    assert by_name["command_autocomplete_cap_and_label"]["command"]["choices"].__len__() == 25
    assert by_name["media_too_large"]["reason"] == "attachment_too_large"
    assert by_name["identity_auto_thread_failed"]["reason"] == "auto_thread_failed"


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in ("DISCORD_BOT_TOKEN", "bot_token", "C:\\Users", "os.environ", "~/.hermes"):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
