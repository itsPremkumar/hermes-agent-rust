"""Python-side freshness guard for the native ``gateway_rest`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_rest_fixtures`` (the
pinned ``hermes_cli`` / ``tui_gateway`` / ``agent`` source shapes read with :mod:`ast`),
asserts the committed fixture bytes still match, and re-reads every shape allowlist from
the real source. The Rust replay lives in
``rust/hermes_backend/tests/gateway_rest_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_rest_fixtures import (
    DENIED_SOURCES,
    DESKTOP_DEFAULT_SECTIONS,
    ERROR_BODY_KEYS,
    ERROR_KINDS,
    FACT_KEYS,
    HEALTH_FIELDS,
    INTERNAL_KEY_PREFIX,
    MASK_FLOOR,
    MASK_HEAD,
    MASK_PLACEHOLDER,
    MASK_TAIL,
    NORMALIZE_KEYS,
    PATHS,
    PROFILE_ROW_FIELDS,
    REDACT_DEPTH_CAP,
    SESSION_ROW_FIELDS,
    STATUS_FIELDS,
    VERDICT_KEYS,
    _assign_literal,
    _build,
    _cases,
    _compile_pattern,
    _config_secret_predicates,
    _health_fields,
    _mask_parameters,
    _mirror_dispatch,
    _profile_fields,
    _query_bool,
    _query_int,
    _redact_depth_cap,
    _session_fields,
    _CONFIG_PY,
    _REDACT,
    _SESSIONS_STORE,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_rest.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "/api/config": 7,
    "/api/config/defaults": 3,
    "/api/sessions": 8,
    "/api/profiles": 3,
    "/api/health": 2,
    "/api/status": 2,
    "bad_request": 2,
    "not_found": 2,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_field_lists_still_match_real_source() -> None:
    """Allowances come from the pinned files, never from this test's constants."""
    assert _profile_fields() == PROFILE_ROW_FIELDS
    assert _health_fields() == HEALTH_FIELDS
    assert _session_fields() == SESSION_ROW_FIELDS
    assert tuple(_assign_literal(_SESSIONS_STORE, "INTERNAL_LISTING_SOURCES")) == DENIED_SOURCES
    assert _redact_depth_cap() == REDACT_DEPTH_CAP
    assert _mask_parameters() == {
        "head": MASK_HEAD, "tail": MASK_TAIL, "floor": MASK_FLOOR,
        "placeholder": MASK_PLACEHOLDER, "empty": "",
    }
    exact, suffixes, non_secret = _config_secret_predicates()
    assert len(exact) == 15 and len(suffixes) == 6 and len(non_secret) == 6
    assert _compile_pattern(_REDACT, "_DISPLAY_CONTROL_RE").pattern
    assert _compile_pattern(_CONFIG_PY, "_ENV_PLACEHOLDER_RE").pattern


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in EXPECTED_COUNTS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 29
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["paths"] == list(PATHS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["profile_row_fields"] == list(PROFILE_ROW_FIELDS)
    assert schema["session_row_fields"] == list(SESSION_ROW_FIELDS)
    assert schema["health_fields"] == list(HEALTH_FIELDS)
    assert schema["status_fields"] == list(STATUS_FIELDS)
    assert schema["default_sections"] == list(DESKTOP_DEFAULT_SECTIONS)
    assert schema["normalize_keys"] == list(NORMALIZE_KEYS)
    assert schema["internal_key_prefix"] == INTERNAL_KEY_PREFIX
    assert schema["denied_sources"] == list(DENIED_SOURCES)
    assert schema["mask"] == {
        "head": MASK_HEAD, "tail": MASK_TAIL, "floor": MASK_FLOOR,
        "placeholder": MASK_PLACEHOLDER, "depth_cap": REDACT_DEPTH_CAP,
    }
    assert schema["error_kinds"] == list(ERROR_KINDS)
    assert schema["error_body_keys"] == list(ERROR_BODY_KEYS)
    assert schema["verdict_keys"]["/api/config/defaults"] == list(DESKTOP_DEFAULT_SECTIONS)
    assert schema["verdict_keys"]["/api/sessions"] == ["sessions"]
    assert schema["verdict_keys"]["/api/profiles"] == ["profiles"]
    assert schema["verdict_keys"]["/api/health"] == list(HEALTH_FIELDS)
    assert schema["verdict_keys"]["/api/status"] == list(STATUS_FIELDS)
    emitted = set()
    for case in cases:
        if case["kind"] == "/api/config":
            emitted |= set(case["expected"]["body"])
    assert schema["verdict_keys"]["/api/config"] == sorted(emitted)


def test_every_case_carries_the_exact_fact_shape() -> None:
    schema = _load()["schema"]
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        request = case["request"]
        assert request["method"] in (["GET"] if case["kind"] not in ERROR_KINDS
                                     else ["GET", "POST"])
        allow = (
            ERROR_BODY_KEYS
            if case["kind"] in ERROR_KINDS
            else VERDICT_KEYS[request["path"]]
        )
        assert set(case["expected"]["body"]) <= set(allow), case["name"]
        if case["kind"] == "/api/sessions":
            for row in case["expected"]["body"]["sessions"]:
                assert set(row) <= set(SESSION_ROW_FIELDS), case["name"]
        if case["kind"] == "/api/profiles":
            for row in case["expected"]["body"]["profiles"]:
                assert set(row) <= set(PROFILE_ROW_FIELDS), case["name"]
        assert set(schema) >= {"paths", "verdict_keys", "fact_keys"}


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        expected = case["expected"]
        try:
            body = _mirror_dispatch(case["input"], case["request"])
            status = 200
        except Exception as exc:  # the pinned refusal carries its own status/detail
            from gen_gateway_rest_fixtures import _Refusal
            assert isinstance(exc, _Refusal), case["name"]
            status = 404 if exc.kind == "not_found" else 400
            body = {"detail": exc.detail}
        assert expected == {"status": status, "body": body}, case["name"]


def test_query_default_helpers_stay_python_faithful() -> None:
    assert _query_bool({}, "include_defaults", True) is True
    assert _query_bool({"include_defaults": "false"}, "include_defaults", True) is False
    assert _query_int({}, "limit", 200) == 200
    assert _query_int({"limit": "2"}, "limit", 200) == 2
