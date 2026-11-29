"""Python-side freshness guard for the native ``gateway_whatsapp_cloud`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_whatsapp_cloud_fixtures`` (the cited
real WhatsApp Cloud / webhook / access-policy facts), asserts the committed fixture bytes still
match, and re-reads every constant/field list from the pinned sources with :mod:`ast`. The Rust
replay lives in ``rust/hermes_backend/tests/gateway_whatsapp_cloud_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_whatsapp_cloud_fixtures import (
    ACCESS_OPTIN_TRUTHY,
    CLOUD_API_VERSION,
    CLOUD_AUTHZ,
    CLOUD_BSUID_RE,
    CLOUD_CONTENTLESS_KINDS,
    CLOUD_DEFAULT_MIME,
    CLOUD_DEFAULT_PATH,
    CLOUD_DEFAULT_PORT,
    CLOUD_GRAPH_BASE,
    CLOUD_HTTP_PREFIXES,
    CLOUD_INBOUND_MEDIA_KINDS,
    CLOUD_INTERACTIVE_PREFIXES,
    CLOUD_INTERACTIVE_STATE_SIZE,
    CLOUD_MEDIA_ID_RE_TEXT,
    CLOUD_MEDIA_LIMITS,
    CLOUD_MESSAGE_TYPE_BY_KIND,
    CLOUD_MESSAGES_FIELD,
    CLOUD_PHONE_ALLOW_RE,
    CLOUD_PHONE_DIGITS_RE,
    CLOUD_REENGAGEMENT_CODE,
    CLOUD_TEXT_INJECT_CAP,
    CLOUD_TEXT_INJECT_EXTS,
    CLOUD_WAMID_DEDUP_SIZE,
    CLOUD_WEBHOOK_MAX_BODY,
    FACT_KEYS,
    KINDS,
    VERDICT_KEYS,
    WA_MAX_MESSAGE_LENGTH,
    _build,
    _cases,
    _RECOMPUTE,
    _ACCESS,
    _CLOUD_ADAPTER,
    _CLOUD_DOCS,
    _CLOUD_ENV,
    _GATEWAY_AGENTS,
    _WA_COMMON,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_whatsapp_cloud.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "webhook": 12,
    "event": 12,
    "identity": 11,
    "authz": 12,
    "tap": 11,
    "media": 13,
    "shape": 8,
    "target": 10,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Every allowance is re-read from the pinned files, never from this test's constants."""
    from gen_gateway_whatsapp_cloud_fixtures import (
        _class_literal,
        _dict_attr_assign,
        _dict_int_assign,
        _literal_assign,
        _regex_pattern,
        _set_literal,
    )

    assert _literal_assign(_CLOUD_ADAPTER, "DEFAULT_API_VERSION") == CLOUD_API_VERSION
    assert _literal_assign(_CLOUD_ADAPTER, "GRAPH_API_BASE") == CLOUD_GRAPH_BASE
    assert _literal_assign(_CLOUD_ADAPTER, "DEFAULT_WEBHOOK_PATH") == CLOUD_DEFAULT_PATH
    assert _literal_assign(_CLOUD_ADAPTER, "DEFAULT_WEBHOOK_PORT") == CLOUD_DEFAULT_PORT
    assert _assign_text_cap() == CLOUD_WEBHOOK_MAX_BODY
    assert (_literal_assign(_CLOUD_ADAPTER, "WAMID_DEDUP_CACHE_SIZE"),
            _literal_assign(_CLOUD_ADAPTER, "INTERACTIVE_STATE_CACHE_SIZE")) == (
        CLOUD_WAMID_DEDUP_SIZE, CLOUD_INTERACTIVE_STATE_SIZE)
    assert _dict_int_assign(_CLOUD_ADAPTER, "_MEDIA_SIZE_LIMITS") == CLOUD_MEDIA_LIMITS
    assert CLOUD_MEDIA_LIMITS["image"] == 5 * 1024 * 1024
    assert CLOUD_MEDIA_LIMITS["document"] == 100 * 1024 * 1024
    assert CLOUD_MEDIA_LIMITS["sticker"] == 100 * 1024
    assert CLOUD_TEXT_INJECT_CAP == 100 * 1024
    assert _dict_attr_assign(_CLOUD_ADAPTER, "_MESSAGE_TYPE_BY_KIND") == CLOUD_MESSAGE_TYPE_BY_KIND
    assert _set_literal(_CLOUD_ADAPTER, "_INBOUND_MEDIA_KINDS") == CLOUD_INBOUND_MEDIA_KINDS
    assert _set_literal(_CLOUD_ADAPTER, "_CONTENTLESS_KINDS") == CLOUD_CONTENTLESS_KINDS
    assert _set_literal(_CLOUD_ADAPTER, "_TEXT_INJECT_EXTS") == CLOUD_TEXT_INJECT_EXTS
    assert _regex_pattern(_CLOUD_ADAPTER, "_BSUID_RE") == CLOUD_BSUID_RE
    assert _regex_pattern(_CLOUD_ADAPTER, "_PHONE_ALLOW_ID_RE") == CLOUD_PHONE_ALLOW_RE
    assert _regex_pattern(_CLOUD_ADAPTER, "_PHONE_ALLOW_ID_DIGITS_RE") == CLOUD_PHONE_DIGITS_RE
    assert CLOUD_MEDIA_ID_RE_TEXT == r"[A-Za-z0-9._-]+"
    assert CLOUD_INTERACTIVE_PREFIXES == ("cl:", "appr:", "sc:")
    assert CLOUD_MESSAGES_FIELD == "messages"
    assert CLOUD_DEFAULT_MIME["audio"] == "audio/mpeg"
    assert CLOUD_HTTP_PREFIXES == ("http://", "https://")

    assert _class_literal(_WA_COMMON, "MAX_MESSAGE_LENGTH") == WA_MAX_MESSAGE_LENGTH
    assert WA_MAX_MESSAGE_LENGTH == 4096
    assert ACCESS_OPTIN_TRUTHY == ("1", "true", "yes")
    assert CLOUD_AUTHZ["allowlist_suppresses_pairing"] is True
    assert CLOUD_AUTHZ["allow_all_env"] == "WHATSAPP_CLOUD_ALLOW_ALL_USERS"
    assert CLOUD_REENGAGEMENT_CODE == 131047
    assert f"`{CLOUD_REENGAGEMENT_CODE}`" in _CLOUD_DOCS.read_text(encoding="utf-8")
    assert "not yet implemented" in _CLOUD_DOCS.read_text(encoding="utf-8")
    assert "One identity per inbound event, canonicalized FIRST." in _GATEWAY_AGENTS.read_text(encoding="utf-8")
    assert "Intake vs delivery adapter." in _GATEWAY_AGENTS.read_text(encoding="utf-8")


def _assign_text_cap() -> int:
    from gen_gateway_whatsapp_cloud_fixtures import _assign_text

    assert _assign_text(_CLOUD_ADAPTER, "WEBHOOK_MAX_BODY_BYTES") == "3 * 1024 * 1024"
    return 3 * 1024 * 1024


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 89
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["api_version"] == CLOUD_API_VERSION
    assert schema["graph_base"] == CLOUD_GRAPH_BASE
    assert schema["webhook_max_body_bytes"] == CLOUD_WEBHOOK_MAX_BODY
    assert schema["media_size_limits"] == CLOUD_MEDIA_LIMITS
    assert schema["text_inject_exts"] == list(CLOUD_TEXT_INJECT_EXTS)
    assert schema["interactive_prefixes"] == list(CLOUD_INTERACTIVE_PREFIXES)
    assert schema["message_type_by_kind"] == CLOUD_MESSAGE_TYPE_BY_KIND
    assert schema["reengagement_graph_code"] == CLOUD_REENGAGEMENT_CODE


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


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
