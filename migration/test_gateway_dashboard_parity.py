"""Python-side freshness guard for the native ``gateway_dashboard`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_dashboard_fixtures`` (the
pinned ``hermes_cli`` source shapes read with :mod:`ast`), asserts the committed fixture
bytes still match, and re-reads every shape/detail from the real source. The Rust replay
lives in ``rust/hermes_backend/tests/gateway_dashboard_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_dashboard_fixtures import (
    BODY_MODEL_FIELDS,
    CATALOG,
    CRON_UPDATABLE_FIELDS,
    ERROR_KINDS,
    FACT_KEYS,
    STATUS_BY_KIND,
    _assert_source_facts,
    _build,
    _literal_call_arg,
    _match_route,
    _mirror_decide,
    _Refusal,
    _PUBLIC_PATHS,
    _CRON_ROUTER,
    _CREDENTIAL_VALUES,
    _COMMON,
    _WEB_MODELS,
    _class_fields,
    _compile_pattern,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_dashboard.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "ok": 17,
    "bad_request": 7,
    "not_found": 4,
    "unauthorized": 3,
    "forbidden": 3,
    "conflict": 2,
    "surface_disabled": 1,
    "fire_invalid": 1,
    "fire_missing": 1,
}
TOTAL_CASES = 39


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_field_lists_still_match_real_source() -> None:
    """Allowances come from the pinned files, never from this test's constants."""
    _assert_source_facts()  # re-run every import-time ast assertion against the source
    assert set(_literal_call_arg(_PUBLIC_PATHS, "PUBLIC_API_PATHS")) >= {"/api/cron/fire"}
    assert set(_literal_call_arg(_CRON_ROUTER, "_DASHBOARD_UPDATABLE_FIELDS")) == set(
        CRON_UPDATABLE_FIELDS
    )
    for name, fields in BODY_MODEL_FIELDS.items():
        assert _class_fields(name) == fields
    assert _compile_pattern(_COMMON, "_LEGACY_MASK_RE") == r".{4}\.\.\..{4}"
    assert _compile_pattern(_CREDENTIAL_VALUES, "_ELLIPSIS_MASK_RE").startswith(r"\S{0,8}")
    assert _compile_pattern(_CREDENTIAL_VALUES, "_STARS_RE") == r"\*{3,}\S{0,4}"
    assert _WEB_MODELS.exists()


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in EXPECTED_COUNTS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == TOTAL_CASES
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["error_kinds"] == list(ERROR_KINDS)
    assert schema["status_by_kind"] == STATUS_BY_KIND == {
        "unauthorized": 401, "forbidden": 403, "not_found": 404, "bad_request": 400,
        "conflict": 409, "surface_disabled": 404, "fire_invalid": 401, "fire_missing": 400,
    }
    assert schema["cron_updatable_fields"] == list(CRON_UPDATABLE_FIELDS)
    assert schema["body_model_fields"] == {k: list(v) for k, v in BODY_MODEL_FIELDS.items()}
    assert schema["public_api_write_paths"] == ["/api/cron/fire"]
    assert len(schema["catalog"]) == len(CATALOG)
    for row, entry in zip(CATALOG, schema["catalog"]):
        assert entry == {
            "id": row[0], "method": row[1], "path": row[2], "body": row[3], "auth": row[4],
            "profile": row[5], "secret_guard": row[6], "idempotency": row[7],
            "error_body": row[8],
        }


def test_every_case_carries_the_exact_fact_and_error_shapes() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert set(case["expected"]) == {"status", "body"}, case["name"]
        kind = case["kind"]
        assert kind in EXPECTED_COUNTS, case["name"]
        assert case["expected"]["status"] == STATUS_BY_KIND.get(kind, 200), case["name"]
        body = case["expected"]["body"]
        matched = _match_route(case["request"]["method"], case["request"]["path"])
        if kind in ERROR_KINDS or kind == "surface_disabled":
            key = "error" if matched and matched[0]["error_body"] == "error" else "detail"
            assert set(body) == {key}, case["name"]
            assert str(body[key]), case["name"]
        else:
            assert set(body) <= {"ok", "deleted", "skipped_active", "already_absent",
                                 "revision", "generation", "status", "job_id", "bot_name"}, case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        try:
            body = _mirror_decide(case["input"], case["request"])
            status = 200
        except _Refusal as exc:
            matched = _match_route(case["request"]["method"], case["request"]["path"])
            key = "error" if matched and matched[0]["error_body"] == "error" else "detail"
            status = STATUS_BY_KIND[exc.kind]
            body = {key: exc.detail}
        assert case["expected"] == {"status": status, "body": body}, case["name"]


def test_authorization_and_profile_helpers_stay_faithful() -> None:
    from gen_gateway_dashboard_fixtures import _authorized, _resolved_profile

    base = {"session_token": True, "surface_enabled": True}
    assert _authorized(base, "session") is True
    assert _authorized({"auth_gate": True}, "session") is False
    assert _authorized({"auth_gate": True, "gate_session": True}, "session_explicit") is True
    assert _authorized({"native_principal": True}, "session") is True
    assert _authorized({"fire_jwt_valid": True}, "cron_fire_jwt") is True
    assert _authorized({}, "cron_fire_jwt") is False
    assert _resolved_profile({"body": " work ", "query": "other"}) == "work"
    assert _resolved_profile({"query": " other "}) == "other"


def test_redaction_shapes_stay_faithful() -> None:
    from gen_gateway_dashboard_fixtures import (
        _is_redacted_credential_preview,
        _is_redacted_credential_value,
        _is_secret_config_key,
    )

    assert _is_redacted_credential_preview("***")
    assert _is_redacted_credential_preview("sk-p...7890")
    assert not _is_redacted_credential_preview("sk-live-abcdefgh")
    assert _is_redacted_credential_value("sk-pro...WXYZ")
    assert _is_redacted_credential_value("Bearer ***")
    assert not _is_redacted_credential_value("${OPENAI_API_KEY}")
    assert not _is_redacted_credential_value("sk-live-abcdefgh")
    assert _is_secret_config_key("api_key") and not _is_secret_config_key("api_key_url")
