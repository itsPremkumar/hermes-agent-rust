"""Python-side freshness guard for the native ``gateway_teams`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_teams_fixtures`` (the cited real
Teams adapter / msgraph webhook / teams_pipeline facts), asserts the committed fixture bytes still
match, and re-reads every constant/field list from the pinned sources with :mod:`ast`. The Rust
replay lives in ``rust/hermes_backend/tests/gateway_teams_parity.rs``.

Run with any stdlib-only python (pytest is optional):
    <test python> migration/test_gateway_teams_parity.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path

from gen_gateway_teams_fixtures import (
    ACTIVE_STATES,
    BASE_MEDIA_MAX_BYTES,
    BASE_MEDIA_KIND_KEYS,
    BASE_TRUTHY,
    FACT_KEYS,
    GRAPH_AUTHORITY,
    GRAPH_MAX_BODY_BYTES,
    GRAPH_MAX_SEEN_RECEIPTS,
    GRAPH_REQUIRED_ENV,
    GRAPH_SCOPE,
    GRAPH_TOKEN_SKEW,
    KINDS,
    MEETING_SENTINELS,
    PIPELINE_TRANSCRIPT_MIN_CHARS,
    SW_ENV_KEYS,
    TEAMS_APPROVAL_CHOICES,
    TEAMS_BF_TOKEN_SCOPE,
    TEAMS_CHAT_TYPES,
    TEAMS_EA_CMD_BUDGET,
    TEAMS_EA_PREVIEWS_KEPT,
    TEAMS_MAX_BODY_BYTES,
    TEAMS_MAX_MESSAGE_LENGTH,
    TEAMS_PORT,
    TEAMS_SERVICE_HOSTS,
    TEAMS_SERVICE_URL,
    TEAMS_WEBHOOK_PATH,
    TERMINAL_STATES,
    VERDICT_KEYS,
    _ADAPTER,
    _AUTH,
    _BASE,
    _GATEWAY_AGENTS,
    _MEETINGS,
    _MSGRAPH,
    _PIPELINE,
    _RECOMPUTE,
    _STORE,
    _SUMMARY,
    _build,
    _cases,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_teams.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "activity": 10,
    "webhook": 12,
    "authorization": 11,
    "card": 9,
    "meeting": 11,
    "media": 10,
    "identity": 9,
    "delivery": 10,
    "refusal": 9,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Every allowance is re-read from the pinned files, never from this test's constants."""
    from gen_gateway_teams_fixtures import (
        _any_assignment,
        _assign_text,
        _class_literal,
        _dict_keys,
        _frozenset_literal,
        _literal_assign,
        _set_literal,
    )

    assert _literal_assign(_ADAPTER, "_DEFAULT_PORT") == TEAMS_PORT == 3978
    assert _literal_assign(_ADAPTER, "_MAX_BODY_BYTES") == TEAMS_MAX_BODY_BYTES == 1_048_576
    assert _literal_assign(_ADAPTER, "_WEBHOOK_PATH") == TEAMS_WEBHOOK_PATH == "/api/messages"
    assert _literal_assign(_ADAPTER, "_DEFAULT_TEAMS_SERVICE_URL") == TEAMS_SERVICE_URL
    assert _frozenset_literal(_ADAPTER, "_ALLOWED_TEAMS_SERVICE_HOSTS") == TEAMS_SERVICE_HOSTS
    assert _literal_assign(_ADAPTER, "_BF_TOKEN_SCOPE") == TEAMS_BF_TOKEN_SCOPE
    assert _class_literal(_ADAPTER, "MAX_MESSAGE_LENGTH") == TEAMS_MAX_MESSAGE_LENGTH == 28000
    assert _class_literal(_ADAPTER, "_EA_CMD_BUDGET") == TEAMS_EA_CMD_BUDGET == 2000
    assert _class_literal(_ADAPTER, "_EA_PREVIEWS_KEPT") == TEAMS_EA_PREVIEWS_KEPT == 256
    assert _dict_keys(_ADAPTER, "_CHAT_TYPES") == tuple(sorted(TEAMS_CHAT_TYPES))
    assert _dict_keys(_ADAPTER, "_APPROVAL_CHOICES") == tuple(sorted(TEAMS_APPROVAL_CHOICES))
    assert "if getattr(activity.from_, \"id\", None) in bot_ids:" in _ADAPTER.read_text(encoding="utf-8")
    assert "msg_type = next((t for kind, t in _MEDIA_KIND_PRECEDENCE if kind in media_kinds), MessageType.TEXT)" in _ADAPTER.read_text(encoding="utf-8")

    assert _literal_assign(_MSGRAPH, "DEFAULT_PORT") == 8646
    assert _literal_assign(_MSGRAPH, "DEFAULT_WEBHOOK_PATH") == "/msgraph/webhook"
    assert _literal_assign(_MSGRAPH, "DEFAULT_MAX_SEEN_RECEIPTS") == GRAPH_MAX_SEEN_RECEIPTS == 5000
    assert _literal_assign(_MSGRAPH, "DEFAULT_MAX_BODY_BYTES") == GRAPH_MAX_BODY_BYTES == 1_048_576
    assert _literal_assign(_STORE, "_BUCKETS") == (
        "subscriptions", "notification_receipts", "event_timestamps", "jobs", "sink_records")

    assert _literal_assign(_AUTH, "DEFAULT_GRAPH_SCOPE") == GRAPH_SCOPE
    assert _literal_assign(_AUTH, "DEFAULT_GRAPH_AUTHORITY_URL") == GRAPH_AUTHORITY
    assert _literal_assign(_AUTH, "DEFAULT_TOKEN_SKEW_SECONDS") == GRAPH_TOKEN_SKEW == 120
    assert _literal_assign(_AUTH, "_REQUIRED_ENV") == GRAPH_REQUIRED_ENV
    assert _frozenset_literal(_MEETINGS, "_RESOURCE_SENTINELS") == MEETING_SENTINELS
    assert "completed" in TERMINAL_STATES and "received" in ACTIVE_STATES
    assert ast.literal_eval(_any_assignment(_PIPELINE, "transcript_min_chars")) == PIPELINE_TRANSCRIPT_MIN_CHARS == 80
    assert _dict_keys(_SUMMARY, "_ENV_KEYS") == tuple(sorted(SW_ENV_KEYS))
    assert _set_literal(_BASE, "_TRUTHY") == BASE_TRUTHY
    assert _frozenset_literal(_BASE, "_MEDIA_KIND_KEYS") == BASE_MEDIA_KIND_KEYS
    assert _assign_text(_BASE, "DEFAULT_INBOUND_MEDIA_MAX_BYTES") == "128 * 1024 * 1024"
    assert BASE_MEDIA_MAX_BYTES == 128 * 1024 * 1024

    agents = _GATEWAY_AGENTS.read_text(encoding="utf-8")
    assert "One identity per inbound event, canonicalized FIRST." in agents
    assert "Intake vs delivery adapter." in agents
    assert "Multiplex profile-scoped env reads MUST fail closed" in agents


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 91
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["teams_service_hosts"] == list(TEAMS_SERVICE_HOSTS)
    assert schema["teams_chat_types"] == dict(TEAMS_CHAT_TYPES)
    assert schema["teams_media_precedence"] == [list(pair) for pair in (
        ("document", "document"), ("image", "photo"), ("video", "video"), ("audio", "audio"))]
    assert schema["graph_required_env"] == list(GRAPH_REQUIRED_ENV)
    assert schema["meeting_resource_sentinels"] == list(MEETING_SENTINELS)
    assert schema["pipeline_terminal_states"] == sorted(TERMINAL_STATES)
    assert schema["pipeline_active_states"] == sorted(ACTIVE_STATES)
    assert schema["base_inbound_media_max_bytes"] == BASE_MEDIA_MAX_BYTES


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert tuple(case["expected"]) == VERDICT_KEYS[case["kind"]], case["name"]


def test_no_case_leaks_a_secret_or_url_into_its_verdict() -> None:
    for case in _load()["cases"]:
        payload = json.dumps(case["expected"], ensure_ascii=False)
        marker = case["input"]["secret_marker"]
        token = case["input"]["wh_validation_token"]
        webhook_url = case["input"]["dv_webhook_url"]
        if marker:
            assert marker not in payload, case["name"]
        if token:
            assert token not in payload, case["name"]
        if webhook_url:
            assert webhook_url not in payload, case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]


if __name__ == "__main__":
    # Freshness can be checked without pytest: call the guards directly.
    checks = [
        test_schema_constants_still_match_real_source,
        test_counts_and_allowlists,
        test_every_case_carries_the_exact_fact_shape,
        test_no_case_leaks_a_secret_or_url_into_its_verdict,
        test_whole_fixture_matches_pinned_helpers,
        test_every_case_recomputes_from_injected_facts,
        test_generator_matches_recorded_cases,
    ]
    for check in checks:
        check()
        print(f"PASS {check.__name__}")
    print("all gateway_teams freshness guards passed")
