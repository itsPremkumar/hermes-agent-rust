"""Python-side freshness guard for the native ``gateway_qqbot`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_qqbot_fixtures`` (the cited real
QQ Bot / access_policy / gateway-AGENTS facts), asserts the committed fixture bytes still match,
and re-reads every constant/field list from the pinned sources with :mod:`ast`. The Rust replay
lives in ``rust/hermes_backend/tests/gateway_qqbot_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_qqbot_fixtures import (
    FACT_KEYS,
    KINDS,
    QQ_APPROVAL_CHOICES,
    QQ_APPROVAL_PREFIX,
    QQ_AUTHZ,
    QQ_DEDUP_MAX_SIZE,
    QQ_DEDUP_WINDOW_SECONDS,
    QQ_INTENTS,
    QQ_INBOUND_EVENTS,
    QQ_MAX_MESSAGE_LENGTH,
    QQ_MEDIA_TYPE_FILE,
    QQ_MEDIA_TYPE_IMAGE,
    QQ_MEDIA_TYPE_VIDEO,
    QQ_MEDIA_TYPE_VOICE,
    QQ_MSG_TYPE_INPUT_NOTIFY,
    QQ_MSG_TYPE_MARKDOWN,
    QQ_MSG_TYPE_MEDIA,
    QQ_MSG_TYPE_TEXT,
    QQ_OPTIN_TRUTHY,
    QQ_SCENE_NAMES,
    QQ_TEXT_SENDERS,
    QQ_UPDATE_PREFIX,
    QQ_VOICE_EXTENSIONS,
    VERDICT_KEYS,
    _ACCESS,
    _ADAPTER,
    _build,
    _cases,
    _CONTRACTS,
    _GATEWAY_ENV,
    _GATEWAY_AGENTS,
    _KEYBOARDS,
    _RECOMPUTE,
    _CONSTANTS,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_qqbot.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "routing": 17,
    "authorization": 13,
    "identity": 10,
    "command": 10,
    "media": 13,
    "dedupe": 9,
    "reply": 8,
    "delivery": 12,
    "refusal": 10,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def test_schema_constants_still_match_real_source() -> None:
    """Every allowance is re-read from the pinned files, never from this test's constants."""
    from gen_gateway_qqbot_fixtures import _any_assignment, _class_literal, _frozenset_literal, _literal_assign

    assert _literal_assign(_CONSTANTS, "MAX_MESSAGE_LENGTH") == QQ_MAX_MESSAGE_LENGTH == 4000
    assert _literal_assign(_CONSTANTS, "DEDUP_WINDOW_SECONDS") == QQ_DEDUP_WINDOW_SECONDS == 300
    assert _literal_assign(_CONSTANTS, "DEDUP_MAX_SIZE") == QQ_DEDUP_MAX_SIZE == 1000
    assert (_literal_assign(_CONSTANTS, "MSG_TYPE_TEXT"),
            _literal_assign(_CONSTANTS, "MSG_TYPE_MARKDOWN"),
            _literal_assign(_CONSTANTS, "MSG_TYPE_INPUT_NOTIFY"),
            _literal_assign(_CONSTANTS, "MSG_TYPE_MEDIA")) == (
        QQ_MSG_TYPE_TEXT, QQ_MSG_TYPE_MARKDOWN, QQ_MSG_TYPE_INPUT_NOTIFY, QQ_MSG_TYPE_MEDIA) == (0, 2, 6, 7)
    assert (_literal_assign(_CONSTANTS, "MEDIA_TYPE_IMAGE"),
            _literal_assign(_CONSTANTS, "MEDIA_TYPE_VIDEO"),
            _literal_assign(_CONSTANTS, "MEDIA_TYPE_VOICE"),
            _literal_assign(_CONSTANTS, "MEDIA_TYPE_FILE")) == (
        QQ_MEDIA_TYPE_IMAGE, QQ_MEDIA_TYPE_VIDEO, QQ_MEDIA_TYPE_VOICE,
        QQ_MEDIA_TYPE_FILE) == (1, 2, 3, 4)
    assert QQ_INTENTS == 1_174_409_216
    assert tuple(_literal_assign(_ADAPTER, "_VOICE_EXTENSIONS")) == QQ_VOICE_EXTENSIONS
    assert tuple(sorted(_class_literal(_ADAPTER, "_INBOUND_HANDLERS"))) == QQ_INBOUND_EVENTS
    assert tuple(sorted(_class_literal(_ADAPTER, "_TEXT_SENDERS"))) == QQ_TEXT_SENDERS
    assert _class_literal(_ADAPTER, "_APPROVAL_BUTTON_TO_CHOICE") == QQ_APPROVAL_CHOICES
    assert _class_literal(_KEYBOARDS, "_SCENE_NAMES") == QQ_SCENE_NAMES
    assert _frozenset_literal(_ACCESS, "OPTIN_TRUTHY") == QQ_OPTIN_TRUTHY
    assert _class_literal(_GATEWAY_ENV, "AUTHZ") == QQ_AUTHZ
    assert _any_assignment(_KEYBOARDS, "APPROVAL_BUTTON_PREFIX").value == QQ_APPROVAL_PREFIX
    assert _any_assignment(_KEYBOARDS, "UPDATE_PROMPT_PREFIX").value == QQ_UPDATE_PREFIX
    assert QQ_AUTHZ["allowed_users_env"] == "QQ_ALLOWED_USERS"
    assert QQ_AUTHZ["allow_all_env"] == "QQ_ALLOW_ALL_USERS"
    assert QQ_AUTHZ["group_allowed_chats_env"] == "QQ_GROUP_ALLOWED_USERS"
    assert QQ_AUTHZ["allowlist_suppresses_pairing"] is True

    agents = _text(_GATEWAY_AGENTS)
    assert "One identity per inbound event, canonicalized FIRST." in agents
    assert "Intake vs delivery adapter." in agents
    assert "Multiplex profile-scoped env reads MUST fail closed" in agents
    contracts = _text(_CONTRACTS)
    assert "A contract MIRROR:" in contracts and "def decide" not in contracts


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 102
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["max_message_length"] == QQ_MAX_MESSAGE_LENGTH
    assert schema["dedup_window_seconds"] == QQ_DEDUP_WINDOW_SECONDS
    assert schema["dedup_max_size"] == QQ_DEDUP_MAX_SIZE
    assert schema["intents"] == QQ_INTENTS
    assert schema["inbound_events"] == list(QQ_INBOUND_EVENTS)
    assert schema["text_senders"] == list(QQ_TEXT_SENDERS)
    assert schema["voice_extensions"] == list(QQ_VOICE_EXTENSIONS)
    assert schema["optin_truthy"] == list(QQ_OPTIN_TRUTHY)
    assert schema["approval_prefix"] == QQ_APPROVAL_PREFIX
    assert schema["update_prefix"] == QQ_UPDATE_PREFIX


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert tuple(case["expected"]) == VERDICT_KEYS[case["kind"]], case["name"]


def test_no_case_leaks_a_secret_into_its_verdict() -> None:
    for case in _load()["cases"]:
        marker = case["input"]["secret_marker"]
        if marker:
            assert marker not in json.dumps(case["expected"], ensure_ascii=False), case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]


_TESTS = (
    test_schema_constants_still_match_real_source,
    test_counts_and_allowlists,
    test_every_case_carries_the_exact_fact_shape,
    test_no_case_leaks_a_secret_into_its_verdict,
    test_whole_fixture_matches_pinned_helpers,
    test_every_case_recomputes_from_injected_facts,
    test_generator_matches_recorded_cases,
)

if __name__ == "__main__":
    try:
        import pytest
    except ImportError:
        for test in _TESTS:
            test()
        print(f"gateway_qqbot: {len(_TESTS)} freshness checks passed (direct invocation)")
    else:
        raise SystemExit(pytest.main([__file__, "-v"]))
