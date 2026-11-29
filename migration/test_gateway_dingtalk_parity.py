"""Freshness guard for the DINGTALK adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with the
stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_dingtalk_parity.rs``. Freshness only — no
crate build, dingtalk SDK, HMAC, network, clock, filesystem walk, env read or secret access.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_dingtalk_fixtures import (  # noqa: E402
    ALLOWLIST_SUPPRESSES_PAIRING,
    AUTHZ_KEYS,
    AUTHZ_VERDICT_KEYS,
    DEFAULT_DEDUP_CACHE_SIZE,
    DEFAULT_DEDUP_TTL_MS,
    DEFAULT_REQUIRE_MENTION,
    DEDUP_KEYS,
    DEDUP_VERDICT_KEYS,
    EVENT_KEYS,
    FACT_KEYS,
    MAX_MESSAGE_LENGTH,
    MEDIA_KEYS,
    MEDIA_VERDICT_KEYS,
    MESSAGE_KEYS,
    MESSAGE_VERDICT_KEYS,
    REPLAY_WINDOW_S,
    ROUTING_KEYS,
    SCHEMA,
    SESSION_WEBHOOKS_MAX,
    SHAPE_KEYS,
    SHAPE_VERDICT_KEYS,
    SIGNATURE_KEYS,
    SIGNATURE_VERDICT_KEYS,
    SIGNATURE_FAMILIES,
    TARGET_KEYS,
    TARGET_VERDICT_KEYS,
    VERDICT_KEYS,
    WEBHOOK_HOSTS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_dingtalk.json"

_FAIL_CLOSED = {
    "authz_unbound_secondary": "unbound_secondary",
    "authz_unserved_route": "unserved_profile",
    "authz_unknown_chat": "unknown_chat",
    "authz_wrong_bot": "wrong_bot",
    "authz_user_denied": "user_denied",
    "authz_group_not_allowlisted": "group_not_allowlisted",
    "authz_dm_pairing_denied": "dm_not_paired",
    "signature_stale_replay": "stale_timestamp",
    "signature_body_only_v1": "body_only_replayable",
}
_FACT_SHAPES = {
    "event": EVENT_KEYS, "signature": SIGNATURE_KEYS, "message": MESSAGE_KEYS,
    "authz": AUTHZ_KEYS, "shape": SHAPE_KEYS, "media": MEDIA_KEYS,
    "dedup": DEDUP_KEYS, "target": TARGET_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_KEYS, "signature": SIGNATURE_VERDICT_KEYS,
    "message": MESSAGE_VERDICT_KEYS, "authz": AUTHZ_VERDICT_KEYS,
    "shape": SHAPE_VERDICT_KEYS, "media": MEDIA_VERDICT_KEYS,
    "dedup": DEDUP_VERDICT_KEYS, "target": TARGET_VERDICT_KEYS,
}
_REFUSALS = "refuse"


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-dingtalk-v1"
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("plugins/platforms/dingtalk/adapter.py")
    assert "gateway/platforms/webhook.py" in data["source"]
    assert "gateway/platforms/_shared.py" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert data["defaults"] == {
        "max_message_length": 20_000,
        "session_webhooks_max": 500,
        "dedup_cache_size": 1000,
        "dedup_ttl_ms": 300_000,
        "replay_window_s": 300,
        "max_media_bytes": 20 * 1024 * 1024,
        "require_mention": False,
        "allowlist_suppresses_pairing": True,
        "webhook_hosts": ["api.dingtalk.com", "oapi.dingtalk.com"],
    }
    assert (MAX_MESSAGE_LENGTH, SESSION_WEBHOOKS_MAX) == (20_000, 500)
    assert (DEFAULT_DEDUP_CACHE_SIZE, DEFAULT_DEDUP_TTL_MS, REPLAY_WINDOW_S) == (
        1000, 300_000, 300,
    )
    assert DEFAULT_REQUIRE_MENTION is False
    assert ALLOWLIST_SUPPRESSES_PAIRING is True
    assert WEBHOOK_HOSTS == ("api.dingtalk.com", "oapi.dingtalk.com")
    assert SIGNATURE_FAMILIES == ("github", "gitlab", "linear", "standard", "v2")


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 60 <= len(recorded) <= 110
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


def test_python_defaults_and_decision_vocabulary() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["route_text"]["decision"] == "accept"
    assert by_name["route_text"]["routing"]["message_type"] == "text"
    assert by_name["route_image"]["routing"]["message_type"] == "photo"
    assert by_name["route_card_callback"]["routing"]["synthetic_text"].startswith("/card ")
    assert by_name["route_system_ignored"]["decision"] == "ignore"
    assert by_name["message_at_preserved_email"]["message"]["at_preserved"] is True
    assert by_name["message_command_at_bot"]["message"]["command"] == "deploy"
    assert by_name["message_empty_dropped"]["reason"] == "empty_message"
    assert by_name["signature_v2_verified"]["signature"]["verified"] is True
    assert by_name["shape_markdown_default"]["shape"]["msg_type"] == "markdown"
    assert by_name["shape_card_ready"]["shape"]["msg_type"] == "action_card"
    assert by_name["shape_numbered_list_blank_line"]["shape"]["text"] == (
        "intro\n\n1. first\n2. second"
    )
    assert by_name["shape_truncation"]["shape"]["truncated"] is True
    assert by_name["media_voice_stt"]["media"]["upload_type"] == "stt_text"
    assert by_name["dedup_seen_in_ttl"]["dedup"]["duplicate"] is True
    assert by_name["dedup_expired"]["dedup"]["reason"] == "expired"
    assert by_name["target_ai_card_group"]["target"]["deliver_model"] == (
        "im_group_open_deliver_model"
    )


def test_fail_closed_refusals_and_no_wrong_bot_delivery() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert set(_FAIL_CLOSED) <= by_name.keys()
    for name, reason in _FAIL_CLOSED.items():
        expected = by_name[name]
        assert expected["decision"] == _REFUSALS, name
        assert expected["reason"] == reason, name
        assert expected["prompt_cache_stable"] is True, name
    assert by_name["authz_wrong_bot"]["no_wrong_bot_delivery"] is False
    assert by_name["authz_dm_allowed"]["no_wrong_bot_delivery"] is True
    assert by_name["authz_unknown_chat"]["target"]["reason"] == "unknown_chat"


def test_cache_and_secret_boundary_invariants() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    for expected in (case["expected"] for case in cases()):
        assert expected["prompt_cache_stable"] is True
        assert expected["signature"]["no_secret_emitted"] is True
        assert expected["message"]["at_preserved"] is True
        assert expected["media"]["local_upload_allowed"] is False
    assert by_name["dedup_cache_eviction"]["dedup"]["evicted"] == ["m_old"]
    assert by_name["dedup_cache_eviction"]["dedup"]["retained"] == ["m_mid", "m_new"]
    assert by_name["dedup_webhook_eviction"]["dedup"]["webhook_evicted"] == ["c_old"]
    assert by_name["shape_card_ready"]["shape"]["actions"] == ["a", "b"]


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "DINGTALK_CLIENT_SECRET", "DINGTALK_CLIENT_ID", "client_secret", '"access_token":',
        '"secret":', "https://", "C:\\Users", "os.environ", "~/.hermes",
    ):
        assert leaked not in text, leaked


if __name__ == "__main__":
    try:
        import pytest
    except ImportError:
        tests = [
            value
            for name, value in sorted(globals().items())
            if name.startswith("test_") and callable(value)
        ]
        failures: list[tuple[str, str]] = []
        for test in tests:
            try:
                test()
            except Exception as exc:
                failures.append((test.__name__, str(exc)))
        for name, message in failures:
            print(f"FAIL {name}: {message}")
        print(f"{len(tests) - len(failures)}/{len(tests)} freshness checks passed")
        raise SystemExit(1 if failures else 0)
    else:
        raise SystemExit(pytest.main([__file__, "-v"]))
