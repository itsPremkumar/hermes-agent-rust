"""Python-side freshness guard for the native ``gateway_google_chat`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_google_chat_fixtures`` (the cited
real Google Chat / access_policy / gateway-AGENTS facts), asserts the committed fixture bytes still
match, and re-reads every constant/field list from the pinned sources with :mod:`ast`. The Rust
replay lives in ``rust/hermes_backend/tests/gateway_google_chat_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_google_chat_fixtures import (
    ACCESS_OPTIN_TRUTHY,
    CARD_WIDGET_TYPES,
    FACT_KEYS,
    GC_CARD_ID_DEFAULT,
    GC_CHAT_API_LIMIT,
    GC_CLARIFY_MAX_LABEL_COLS,
    GC_DEFAULT_MAX_BYTES,
    GC_DM_SPACE_TYPES,
    GC_DRIVE_FILE_SOURCE,
    GC_LEGACY_USER_IDENTITY,
    GC_MIME_MESSAGE_TYPES,
    GC_MAX_TEXT_LENGTH,
    GC_REPLY_MESSAGE_OPTION,
    GC_SETUP_COMMAND,
    GC_THREAD_KEYS,
    GC_TRUSTED_ATTACHMENT_HOSTS,
    GC_TYPING_CONSUMED_SENTINEL,
    KINDS,
    OAUTH_SCOPES,
    VERDICT_KEYS,
    _ACCESS,
    _ADAPTER,
    _build,
    _cases,
    _CARDS,
    _CONTRACTS,
    _GATEWAY_AGENTS,
    _OAUTH,
    _RECOMPUTE,
    _SETUP,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_google_chat.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "routing": 13,
    "authorization": 12,
    "presentation": 10,
    "attachment": 10,
    "identity": 12,
    "command": 10,
    "delivery": 10,
    "refusal": 9,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Every allowance is re-read from the pinned files, never from this test's constants."""
    from gen_gateway_google_chat_fixtures import _class_literal, _dict_keys, _frozenset_literal, _literal_assign

    assert _literal_assign(_ADAPTER, "_MAX_TEXT_LENGTH") == GC_MAX_TEXT_LENGTH == 4000
    assert GC_CHAT_API_LIMIT == 4096
    assert GC_DEFAULT_MAX_BYTES == 16 * 1024 * 1024
    assert tuple(_literal_assign(_ADAPTER, "_TRUSTED_ATTACHMENT_HOSTS")) == GC_TRUSTED_ATTACHMENT_HOSTS
    assert _class_literal(_ADAPTER, "_LEGACY_USER_IDENTITY") == GC_LEGACY_USER_IDENTITY
    assert _literal_assign(_ADAPTER, "_TYPING_CONSUMED_SENTINEL") == GC_TYPING_CONSUMED_SENTINEL
    assert GC_REPLY_MESSAGE_OPTION == "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD"
    assert GC_THREAD_KEYS == ("thread_id", "thread_name", "thread_ts")
    assert GC_DM_SPACE_TYPES == ("DIRECT_MESSAGE", "DM")
    assert GC_MIME_MESSAGE_TYPES == (("image/", "photo"), ("audio/", "audio"), ("video/", "video"))
    assert GC_SETUP_COMMAND == "/setup-files"
    assert GC_DRIVE_FILE_SOURCE == "DRIVE_FILE"
    assert GC_CARD_ID_DEFAULT == "hermes-card"
    assert GC_CLARIFY_MAX_LABEL_COLS == 48

    assert _dict_keys(_CARDS, "_WIDGET_RENDERERS") == CARD_WIDGET_TYPES
    assert "cardId" in _text(_CARDS)
    assert "parts = raw_text.split(maxsplit=1)" in _text(_SETUP)
    assert tuple(_literal_assign(_OAUTH, "SCOPES")) == OAUTH_SCOPES
    assert _frozenset_literal(_ACCESS, "OPTIN_TRUTHY") == ACCESS_OPTIN_TRUTHY

    agents = _text(_GATEWAY_AGENTS)
    assert "One identity per inbound event, canonicalized FIRST." in agents
    assert "Intake vs delivery adapter." in agents
    assert "Multiplex profile-scoped env reads MUST fail closed" in agents
    assert "Google Chat HTTP events" in agents and "ParkedRouteRefused` (503)" in agents
    contracts = _text(_CONTRACTS)
    assert "A contract MIRROR:" in contracts and "def decide" not in contracts


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 86
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["max_text_length"] == GC_MAX_TEXT_LENGTH
    assert schema["trusted_attachment_hosts"] == list(GC_TRUSTED_ATTACHMENT_HOSTS)
    assert schema["reply_message_option"] == GC_REPLY_MESSAGE_OPTION
    assert schema["oauth_scopes"] == list(OAUTH_SCOPES)
    assert schema["card_widget_types"] == list(CARD_WIDGET_TYPES)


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
        print(f"gateway_google_chat: {len(_TESTS)} freshness checks passed (direct invocation)")
    else:
        raise SystemExit(pytest.main([__file__, "-v"]))
