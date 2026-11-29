"""Python-side freshness guard for the native ``gateway_wecom_whatsapp`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_wecom_whatsapp_fixtures`` (the cited
real WeCom / WhatsApp / webhook / profile_channels facts), asserts the committed fixture bytes still
match, and re-reads every constant/field list from the pinned sources with :mod:`ast`. The Rust
replay lives in ``rust/hermes_backend/tests/gateway_wecom_whatsapp_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_wecom_whatsapp_fixtures import (
    ACCESS_OPTIN_TRUTHY,
    FACT_KEYS,
    KINDS,
    PC_ALIASES,
    PC_CREDENTIAL_SUFFIXES,
    PC_GATEWAY_OWNER_KEYS,
    PC_GATEWAY_POLICY_KEYS,
    PC_POLICY_MARKERS,
    PC_SHARED_WITH_TOOLS,
    SG_FAMILY_ORDER,
    SG_INSECURE,
    SG_SCHEME_FAMILIES,
    SG_SCHEMES,
    VERDICT_KEYS,
    WA_DEFAULT_REPLY_PREFIX,
    WA_MAX_MESSAGE_LENGTH,
    WA_OWNER_REPLY_PREFIX,
    WA_TEXT_INJECT_CAP,
    WC_ABSOLUTE_MAX_BYTES,
    WC_CALLBACK_BODY_CAP,
    WC_CALLBACK_PORT,
    WC_DEDUP_MAX_SIZE,
    WC_DEDUP_TTL,
    WC_FILE_MAX_BYTES,
    WC_IMAGE_MAX_BYTES,
    WC_MAX_MESSAGE_LENGTH,
    WC_MAX_UPLOAD_CHUNKS,
    WC_UPLOAD_CHUNK_SIZE,
    WC_VIDEO_MAX_BYTES,
    WC_VOICE_MAX_BYTES,
    WC_VOICE_SUPPORTED_MIMES,
    WEBHOOK_DEFAULT_BODY_CAP,
    WEBHOOK_IDEMPOTENCY_TTL,
    _build,
    _cases,
    _CLI_AGENTS,
    _GATEWAY_AGENTS,
    _RECOMPUTE,
    _WC_ADAPTER,
    _WC_CALLBACK,
    _WC_MEDIA,
    _WA_ADAPTER,
    _WA_COMMON,
    _WEBHOOK,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_wecom_whatsapp.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "signature": 13,
    "routing": 10,
    "authorization": 14,
    "mention": 10,
    "media": 10,
    "identity": 10,
    "credential": 10,
    "refusal": 9,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Every allowance is re-read from the pinned files, never from this test's constants."""
    from gen_gateway_wecom_whatsapp_fixtures import (
        _assign_text,
        _dict_keys,
        _literal_assign,
        _set_literal,
    )

    assert _dict_keys(_WEBHOOK, "_SIGNATURE_SCHEMES") == SG_SCHEMES
    assert _literal_assign(_WEBHOOK, "_INSECURE_NO_AUTH") == SG_INSECURE
    assert _literal_assign(_WEBHOOK, "_RATE_WINDOW_SECONDS") == 60.0
    assert "self._idempotency_ttl: int = 3600" in _WEBHOOK.read_text(encoding="utf-8")
    assert (WEBHOOK_DEFAULT_BODY_CAP, WEBHOOK_IDEMPOTENCY_TTL) == (1_048_576, 3600)

    assert _literal_assign(_WC_ADAPTER, "MAX_MESSAGE_LENGTH") == WC_MAX_MESSAGE_LENGTH
    assert _literal_assign(_WC_ADAPTER, "DEDUP_MAX_SIZE") == WC_DEDUP_MAX_SIZE
    assert _literal_assign(_WC_CALLBACK, "_MAX_BODY") == WC_CALLBACK_BODY_CAP
    assert _literal_assign(_WC_CALLBACK, "MESSAGE_DEDUP_TTL_SECONDS") == WC_DEDUP_TTL
    assert _literal_assign(_WC_CALLBACK, "DEFAULT_PORT") == WC_CALLBACK_PORT
    assert _assign_text(_WC_MEDIA, "IMAGE_MAX_BYTES") == "10 * 1024 * 1024"
    assert _assign_text(_WC_MEDIA, "FILE_MAX_BYTES") == "20 * 1024 * 1024"
    assert (WC_IMAGE_MAX_BYTES, WC_VIDEO_MAX_BYTES) == (10 * 1024 * 1024, 10 * 1024 * 1024)
    assert WC_VOICE_MAX_BYTES == 2 * 1024 * 1024
    assert WC_ABSOLUTE_MAX_BYTES == WC_FILE_MAX_BYTES == 20 * 1024 * 1024
    assert (WC_UPLOAD_CHUNK_SIZE, WC_MAX_UPLOAD_CHUNKS) == (512 * 1024, 100)
    assert _set_literal(_WC_MEDIA, "VOICE_SUPPORTED_MIMES") == WC_VOICE_SUPPORTED_MIMES

    from gen_gateway_wecom_whatsapp_fixtures import _class_literal

    assert _class_literal(_WA_COMMON, "MAX_MESSAGE_LENGTH") == WA_MAX_MESSAGE_LENGTH
    assert _class_literal(_WA_COMMON, "DEFAULT_REPLY_PREFIX") == WA_DEFAULT_REPLY_PREFIX
    assert _assign_text(_WA_ADAPTER, "_MAX_TEXT_INJECT_BYTES") == "100 * 1024"
    assert WA_TEXT_INJECT_CAP == 100 * 1024
    assert _literal_assign(_WA_ADAPTER, "_OWNER_REPLY_PREFIX") == WA_OWNER_REPLY_PREFIX

    assert ACCESS_OPTIN_TRUTHY == ("1", "true", "yes")
    assert PC_ALIASES["sms"] == ("TWILIO_",)
    assert PC_SHARED_WITH_TOOLS["email"] == ("EMAIL_",)
    assert PC_GATEWAY_POLICY_KEYS == ("GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS")
    assert "_HOME_ADDRESS" in PC_POLICY_MARKERS
    assert "_SERVICE_ACCOUNT_JSON" in PC_CREDENTIAL_SUFFIXES
    assert PC_GATEWAY_OWNER_KEYS == ("multiplex_profiles", "profile_routes")
    assert SG_SCHEME_FAMILIES == {
        "generic": ("standard", "v2"),
        "github": ("github",),
        "gitlab": ("gitlab", "standard"),
        "linear": ("linear",),
    }
    assert SG_FAMILY_ORDER[-1] == "v1"
    assert "One identity per inbound event, canonicalized FIRST." in _GATEWAY_AGENTS.read_text(encoding="utf-8")
    assert "Intake vs delivery adapter." in _GATEWAY_AGENTS.read_text(encoding="utf-8")
    assert "stripped only when the source runs that adapter" in _CLI_AGENTS.read_text(encoding="utf-8")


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
    assert schema["signature_schemes"] == list(SG_SCHEMES)
    assert schema["webhook_default_body_cap"] == WEBHOOK_DEFAULT_BODY_CAP
    assert schema["wecom_max_message_length"] == WC_MAX_MESSAGE_LENGTH
    assert schema["wecom_image_max_bytes"] == WC_IMAGE_MAX_BYTES
    assert schema["whatsapp_max_message_length"] == WA_MAX_MESSAGE_LENGTH
    assert schema["whatsapp_text_inject_cap"] == WA_TEXT_INJECT_CAP
    assert schema["profile_shared_with_tools"] == {k: list(v) for k, v in PC_SHARED_WITH_TOOLS.items()}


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
