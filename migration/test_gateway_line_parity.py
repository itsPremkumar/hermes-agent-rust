"""Freshness guard for the LINE adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with the
stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_line_parity.rs``. Freshness only — no
crate build, aiohttp, HMAC computation, network, clock, filesystem walk, env read, secret access
or token is ever emitted.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_line_fixtures import (  # noqa: E402
    AUTH_KEYS,
    AUTH_VERDICT_KEYS,
    AV_CAP,
    BODY_CAP,
    BUBBLE_CHARS,
    DEDUP_CAP,
    DEDUP_KEYS,
    DEDUP_VERDICT_KEYS,
    EVENT_KEYS,
    FACT_KEYS,
    IDENTITY_KEYS,
    IDENTITY_VERDICT_KEYS,
    IMAGE_CAP,
    MAX_MESSAGES,
    MEDIA_TOKEN_TTL_S,
    MESSAGE_KEYS,
    MESSAGE_VERDICT_KEYS,
    OUTBOUND_KEYS,
    OUTBOUND_VERDICT_KEYS,
    POSTBACK_KEYS,
    POSTBACK_VERDICT_KEYS,
    REFUSAL_REASONS,
    REPLY_TOKEN_TTL_S,
    ROUTING_KEYS,
    SAFE_CHARS,
    SCHEMA,
    SIGNATURE_KEYS,
    SIGNATURE_VERDICT_KEYS,
    SLOW_THRESHOLD,
    VERDICT_KEYS,
    WEBHOOK_PORT,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_line.json"

_FAIL_CLOSED = frozenset({
    "auth_unknown_chat", "auth_missing_credentials", "auth_unbound_secondary",
    "auth_unscoped_multiplex", "auth_unserved_route", "auth_missing_sender",
    "auth_wrong_bot_delivery", "auth_no_delivery_adapter", "auth_wrong_list_denied",
})
_SHAPES = {
    "signature": SIGNATURE_KEYS, "event": EVENT_KEYS, "identity": IDENTITY_KEYS,
    "auth": AUTH_KEYS, "message": MESSAGE_KEYS, "dedup": DEDUP_KEYS,
    "outbound": OUTBOUND_KEYS, "postback": POSTBACK_KEYS,
}
_VERDICT_SHAPES = {
    "signature": SIGNATURE_VERDICT_KEYS, "routing": ROUTING_KEYS,
    "identity": IDENTITY_VERDICT_KEYS, "auth": AUTH_VERDICT_KEYS,
    "message": MESSAGE_VERDICT_KEYS, "dedup": DEDUP_VERDICT_KEYS,
    "outbound": OUTBOUND_VERDICT_KEYS, "postback": POSTBACK_VERDICT_KEYS,
}


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-line-v1"
    assert "injected facts" in data["partial"]
    assert "no secret is ever emitted" in data["partial"]
    assert data["source"].startswith("plugins/platforms/line/adapter.py")
    assert "gateway/platforms/webhook.py" in data["source"]
    assert "gateway/AGENTS.md" in data["source"]
    assert "gateway_adapters.rs" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert data["defaults"] == {
        "body_cap": 1048576,
        "bubble_chars": 5000,
        "safe_chars": 4500,
        "max_messages": 5,
        "reply_token_ttl_s": 50,
        "image_cap": 10 * 1024 * 1024,
        "av_cap": 200 * 1024 * 1024,
        "media_token_ttl_s": 1800,
        "dedup_cap": 1000,
        "slow_threshold_s": 45.0,
        "webhook_port": 8646,
        "lifecycle_events": ["follow", "unfollow", "join", "leave"],
        "ignored_events": ["beacon", "memberJoined", "memberLeft"],
        "inbound_media_ext": {"image": ".jpg", "audio": ".m4a", "video": ".mp4", "file": ".bin"},
    }


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 90 <= len(recorded) <= 120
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
    assert (BODY_CAP, BUBBLE_CHARS, SAFE_CHARS, MAX_MESSAGES) == (1048576, 5000, 4500, 5)
    assert (REPLY_TOKEN_TTL_S, IMAGE_CAP, AV_CAP, MEDIA_TOKEN_TTL_S) == (
        50, 10 * 1024 * 1024, 200 * 1024 * 1024, 1800,
    )
    assert (DEDUP_CAP, SLOW_THRESHOLD, WEBHOOK_PORT) == (1000, 45.0, 8646)
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["sig_ok"]["decision"] == "accept"
    assert by_name["sig_oversized"]["signature"]["status"] == 413
    assert by_name["sig_hmac_mismatch"]["reason"] == "invalid_signature"
    assert by_name["route_message"]["routing"]["message_type"] == "TEXT"
    assert by_name["route_postback"]["routing"]["message_type"] == "command"
    assert by_name["route_group_join"]["reason"] == "lifecycle_event"
    assert by_name["route_beacon_ignored"]["decision"] == "ignore"
    assert by_name["route_unknown_event"]["reason"] == "unknown_event"
    assert by_name["identity_group_source"]["identity"]["chat_type"] == "group"
    assert by_name["message_sticker_keywords"]["message"]["text"] == "[sticker: hi, ok]"
    assert by_name["message_mentions_passthrough"]["message"]["mentions_stripped"] is False
    assert by_name["dedup_seen"]["reason"] == "duplicate"
    assert by_name["outbound_cache_pending"]["outbound"]["route"] == "cache"
    assert by_name["outbound_chunk_budget"]["outbound"]["chunk_count"] == 5
    assert by_name["postback_ready_push_fallback"]["postback"]["delivery"] == "push"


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
    assert by_name["auth_unknown_chat"]["auth"]["reason"] == "unknown_chat"
    assert by_name["auth_unbound_secondary"]["auth"]["reason"] == "unbound_secondary"


def test_purity_and_no_secret_or_token_is_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "LINE_CHANNEL_ACCESS_TOKEN", "LINE_CHANNEL_SECRET", "channel_access_token",
        "channel_secret", "X-Line-Signature", "Bearer ", "C:\\Users", "os.environ",
        "~/.hermes", "api.line.me", "api-data.line.me",
    ):
        assert leaked not in text, leaked
    for expected in (case["expected"] for case in cases()):
        # No decision mutates the cached prompt prefix mid-conversation.
        assert expected["prompt_cache_stable"] is True
        # Only statuses, ids, reasons and fixed notices are emitted — never a credential.
        assert tuple(expected["signature"]) == ("verified", "status", "reason")
        assert expected["signature"]["status"] in (200, 400, 401, 413)


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
