"""Freshness guard for the MATTERMOST adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with
the stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_mattermost_parity.rs``. Freshness only —
no crate build, aiohttp SDK, network, clock, filesystem walk, env read or secret access.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_mattermost_fixtures import (  # noqa: E402
    AUTH_KEYS,
    AUTH_VERDICT_KEYS,
    CHANNEL_TYPE_MAP,
    COMMAND_KEYS,
    COMMAND_VERDICT_KEYS,
    DEDUP_KEYS,
    DEDUP_MAX_SIZE,
    DEDUP_TTL_MS,
    DEDUP_VERDICT_KEYS,
    DEFAULT_ALLOW_ALL_USERS,
    DEFAULT_ALLOW_BOTS,
    DEFAULT_REPLY_MODE,
    DEFAULT_REQUIRE_MENTION,
    EVENT_KEYS,
    FACT_KEYS,
    IDENTITY_KEYS,
    IDENTITY_VERDICT_KEYS,
    KNOWN_COMMANDS,
    MAX_ATTACHMENT_BYTES,
    MAX_FILES_PER_POST,
    MAX_POST_LENGTH,
    MEDIA_KEYS,
    MEDIA_VERDICT_KEYS,
    PROFILE_KEYS,
    PROFILE_VERDICT_KEYS,
    REFUSAL_REASONS,
    ROUTING_VERDICT_KEYS,
    SCHEMA,
    SHAPE_KEYS,
    SHAPE_VERDICT_KEYS,
    VALID_ALLOW_BOTS,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_mattermost.json"

_FAIL_CLOSED = frozenset({
    "route_malformed", "route_missing_id", "route_self_echo", "route_system_post",
    "route_duplicate", "command_unknown", "command_not_allowed", "command_unauthorized",
    "auth_allowlist_denied", "auth_no_allowlist", "auth_unknown_channel",
    "auth_channel_denied", "auth_mention_required", "auth_bot_none",
    "auth_bot_mentions_missing", "media_too_large",
    "profile_unbound_secondary", "profile_unscoped_gate", "profile_unknown_chat",
    "profile_unserved_route", "profile_wrong_bot_delivery", "profile_no_delivery_adapter",
})
_SHAPES = {
    "event": EVENT_KEYS, "command": COMMAND_KEYS, "identity": IDENTITY_KEYS,
    "auth": AUTH_KEYS, "shape": SHAPE_KEYS, "media": MEDIA_KEYS,
    "dedup": DEDUP_KEYS, "profile": PROFILE_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_VERDICT_KEYS, "command": COMMAND_VERDICT_KEYS,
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
    assert data["schema"] == SCHEMA == "hermes-gateway-mattermost-v1"
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("plugins/platforms/mattermost/adapter.py")
    assert "gateway_env.py" in data["source"]
    assert "gateway/platforms/base.py" in data["source"]
    assert "gateway/AGENTS.md" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert data["defaults"] == {
        "max_post_length": 4000,
        "require_mention": True,
        "reply_mode": "off",
        "allow_all_users": False,
        "allow_bots": "none",
        "max_files_per_post": 5,
        "dedup_ttl_ms": 300 * 1000,
        "dedup_max_size": 2000,
        "max_attachment_bytes": 128 * 1024 * 1024,
        "channel_type_map": {"D": "dm", "G": "group", "O": "channel", "P": "group"},
    }


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 80 <= len(recorded) <= 130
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
    assert MAX_POST_LENGTH == 4000
    assert (DEFAULT_REQUIRE_MENTION, DEFAULT_REPLY_MODE) == (True, "off")
    assert (DEFAULT_ALLOW_ALL_USERS, DEFAULT_ALLOW_BOTS) == (False, "none")
    assert (MAX_FILES_PER_POST, DEDUP_TTL_MS, DEDUP_MAX_SIZE) == (5, 300 * 1000, 2000)
    assert MAX_ATTACHMENT_BYTES == 128 * 1024 * 1024
    assert CHANNEL_TYPE_MAP == {"D": "dm", "G": "group", "P": "group", "O": "channel"}
    assert set(VALID_ALLOW_BOTS) == {"none", "mentions", "all"}
    assert "/status" in KNOWN_COMMANDS and "/set-home" in KNOWN_COMMANDS
    assert "wrong_bot" in REFUSAL_REASONS and "unknown_command" in REFUSAL_REASONS
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["route_posted"]["decision"] == "accept"
    assert by_name["route_reaction_added"]["decision"] == "ignore"
    assert by_name["route_post_edited"]["decision"] == "ignore"
    assert by_name["command_known"]["command"]["resolution"] == "known"
    assert by_name["command_unknown"]["reason"] == "unknown_command"
    assert by_name["command_trimmed"]["command"]["trimmed"] is True
    assert by_name["identity_reply_root"]["identity"]["session_thread_id"] == "r1"
    assert by_name["identity_resolved_root"]["identity"]["root_id"] == "r0"
    assert by_name["identity_flat_fallback"]["identity"]["flat_fallback"] is True
    assert by_name["shape_inline_image"]["shape"]["formatted"] == "look https://x/c.png now"
    assert by_name["shape_chunks"]["shape"]["chunks"] == ["abcd (1/2)", "efgh (2/2)"]
    assert by_name["media_first_match"]["media"]["message_type"] == "photo"
    assert by_name["media_batch_cap"]["media"]["accepted_files"] == 5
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
    assert by_name["profile_unknown_chat"]["profile"]["reason"] == "unknown_channel"
    assert by_name["profile_wrong_bot_delivery"]["no_wrong_bot_delivery"] is False
    assert by_name["profile_shared_bot_satellite"]["decision"] == "accept"
    assert by_name["profile_group_allowed"]["no_wrong_bot_delivery"] is True


def test_ingress_and_gate_boundary_invariants() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    for expected in (case["expected"] for case in cases()):
        assert expected["prompt_cache_stable"] is True
    assert by_name["auth_channel_denied"]["auth"]["reason"] == "channel_not_allowed"
    assert by_name["auth_no_allowlist"]["auth"]["reason"] == "no_allowlist"
    assert by_name["auth_media_unauthorized"]["auth"]["media_authorized"] is False
    assert by_name["media_unauthorized"]["media"]["eligible"] is False
    assert by_name["media_unauthorized"]["decision"] == "accept"
    assert by_name["auth_dm_no_mention"]["auth"]["effective_require_mention"] is False
    assert by_name["identity_thread_mode_dm"]["identity"]["thread_action"] == "none"
    assert by_name["shape_thread"]["shape"]["root_id"] == "r1"
    assert by_name["media_too_large"]["reason"] == "attachment_too_large"
    assert by_name["dedup_missing_id"]["dedup"]["retained"] == ["m1", "m2"]


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in ("MATTERMOST_TOKEN", "bot_token", "C:\\Users", "os.environ", "~/.hermes"):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
