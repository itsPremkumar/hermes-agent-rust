"""Python-side freshness guard for the native ``gateway_observability`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_observability_fixtures``
(the cited source lines over injected facts), asserts the committed fixture bytes still
match, and re-reads every shape allowlist from the real Python source with :mod:`ast`.
The Rust replay lives in ``rust/hermes_backend/tests/gateway_observability_parity.rs``.

No change-detector assertions: every verdict is derived from injected facts, and a drift
in a real source shape fails the AST checks instead of being snapshot-tracked.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_observability_fixtures import (
    CHARS_PER_TOKEN,
    COMPONENT_PREFIXES,
    CREDITS_PREFIX,
    DIAGNOSTIC_LEVELS,
    EPOCH_MIN_PLAUSIBLE,
    FACT_KEYS,
    FINDING_FIELDS,
    GATEWAY_STATUS_FIELDS,
    HEALTH_FIELDS,
    KINDS,
    LEVEL_ORDER,
    NOISY_LOGGERS,
    NOTICE_DELIVERY_CHOICES,
    PRIVATE_PLATFORM_KEYS,
    PROFILE_PLATFORM_KEY_PATTERN,
    SECRET_FIELD_NAMES,
    STORM_BACKOFF_CAP_S,
    STORM_INFO_FIELDS,
    STORM_MAX_STARTS,
    STORM_WINDOW_S,
    SURFACE_CHAR_LIMIT,
    SURFACE_LINE_LIMIT,
    VERDICT_KEYS,
    WATCHDOG_EXIT_REASONS,
    _assign_literal,
    _build,
    _cases,
    _class_fields,
    _frozenset_literal,
    _func,
    _gateway_status_fields,
    _health_fields,
    _kw_defaults,
    _module_re_pattern,
    _RECOMPUTE,
    _source_has,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_observability.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "health": 5,
    "gateway_state": 13,
    "doctor": 6,
    "log_record": 8,
    "alert": 7,
    "metric": 5,
}
SECRET_MARKER = "DO-NOT-EMIT-MARKER"


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_field_lists_still_match_real_source() -> None:
    """Every allowance is read from the pinned files, never from this test's constants."""
    from gen_gateway_observability_fixtures import (
        _DOCTOR_REPORT,
        _GATEWAY_STATUS,
        _LOGGING,
        _LOGS,
        _PROMPT_SURFACE,
        _REDACT,
        _RUN_NOTIFY,
        _WARN_NOTIFY,
        _WEB_STATUS,
        _has_function,
    )

    assert _health_fields() == HEALTH_FIELDS
    assert _gateway_status_fields() == GATEWAY_STATUS_FIELDS
    assert set(_frozenset_literal(_WEB_STATUS, "_PRIVATE_PLATFORM_ENTRY_KEYS")) == set(PRIVATE_PLATFORM_KEYS)
    assert _module_re_pattern(_WEB_STATUS, "_PROFILE_PLATFORM_STATUS_KEY_RE") == PROFILE_PLATFORM_KEY_PATTERN
    assert set(_frozenset_literal(_GATEWAY_STATUS, "WATCHDOG_EXIT_REASONS")) == set(WATCHDOG_EXIT_REASONS)
    assert _assign_literal(_GATEWAY_STATUS, "_EPOCH_MIN_PLAUSIBLE") == EPOCH_MIN_PLAUSIBLE
    assert _class_fields(_GATEWAY_STATUS, "StormInfo") == STORM_INFO_FIELDS
    assert _kw_defaults(_GATEWAY_STATUS, "record_start_and_check_storm") == {
        "max_starts": STORM_MAX_STARTS, "window_s": STORM_WINDOW_S,
        "backoff_cap_s": STORM_BACKOFF_CAP_S,
    }
    assert _class_fields(_DOCTOR_REPORT, "Finding") == FINDING_FIELDS
    assert _source_has(_DOCTOR_REPORT, "check_bool", "return bool(cond)")
    assert _assign_literal(_LOGGING, "COMPONENT_PREFIXES") == dict(COMPONENT_PREFIXES)
    assert tuple(_assign_literal(_LOGGING, "_NOISY_LOGGERS")) == NOISY_LOGGERS
    assert _source_has(_LOGGING, "canonical_logger_name", 'removeprefix("hermes_agent.")')
    assert _has_function(_LOGGING, "redact_detached_stdio") and _has_function(_REDACT, "redact_sensitive_text")
    assert _assign_literal(_LOGS, "_LEVEL_ORDER") == LEVEL_ORDER
    assert _source_has(_LOGS, "_matches_filters", "_LEVEL_ORDER.get(level, 0)")
    assert _source_has(_WARN_NOTIFY, "is_diagnostic_notice", CREDITS_PREFIX)
    assert _source_has(_WARN_NOTIFY, "present_notification", "warning_notifications_enabled")
    assert _source_has(_RUN_NOTIFY, "_deliver_platform_notice", "notice_delivery")
    assert _source_has(_RUN_NOTIFY, "_deliver_platform_notice", '"public", "private"')
    assert _assign_literal(_PROMPT_SURFACE, "CHARS_PER_TOKEN") == CHARS_PER_TOKEN
    assert _kw_defaults(_PROMPT_SURFACE, "summarize") == {
        "line_limit": SURFACE_LINE_LIMIT, "char_limit": SURFACE_CHAR_LIMIT,
    }
    assert _has_function(_PROMPT_SURFACE, "_signed") and _has_function(_PROMPT_SURFACE, "_tok")
    assert _func(_WARN_NOTIFY, "is_diagnostic_notice") is not None
    assert set(DIAGNOSTIC_LEVELS) == {"warn", "error"}
    assert set(NOTICE_DELIVERY_CHOICES) == {"public", "private"}
    assert set(SECRET_FIELD_NAMES) >= {"api_key", "token", "password", "secret"}


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 44
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["health_fields"] == list(HEALTH_FIELDS)
    assert schema["gateway_status_fields"] == list(GATEWAY_STATUS_FIELDS)
    assert set(schema["private_platform_keys"]) == set(PRIVATE_PLATFORM_KEYS)
    assert schema["profile_platform_key_pattern"] == PROFILE_PLATFORM_KEY_PATTERN
    assert set(schema["watchdog_exit_reasons"]) == set(WATCHDOG_EXIT_REASONS)
    assert schema["epoch_min_plausible"] == EPOCH_MIN_PLAUSIBLE
    assert schema["storm_info_fields"] == list(STORM_INFO_FIELDS)
    assert schema["storm_max_starts"] == STORM_MAX_STARTS
    assert schema["storm_window_s"] == STORM_WINDOW_S
    assert schema["storm_backoff_cap_s"] == STORM_BACKOFF_CAP_S
    assert schema["finding_fields"] == list(FINDING_FIELDS)
    assert schema["level_order"] == LEVEL_ORDER
    assert schema["component_prefixes"] == {k: list(v) for k, v in COMPONENT_PREFIXES.items()}
    assert schema["noisy_loggers"] == list(NOISY_LOGGERS)
    assert schema["secret_field_names"] == list(SECRET_FIELD_NAMES)
    assert schema["diagnostic_levels"] == list(DIAGNOSTIC_LEVELS)
    assert schema["credits_prefix"] == CREDITS_PREFIX
    assert schema["notice_delivery_choices"] == list(NOTICE_DELIVERY_CHOICES)
    assert schema["chars_per_token"] == CHARS_PER_TOKEN
    assert schema["surface_line_limit"] == SURFACE_LINE_LIMIT
    assert schema["surface_char_limit"] == SURFACE_CHAR_LIMIT
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert set(case["expected"]) <= set(VERDICT_KEYS[case["kind"]]), case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]


def test_no_raw_secret_reaches_a_verdict() -> None:
    for case in _load()["cases"]:
        expected = json.dumps(case["expected"], ensure_ascii=False)
        assert SECRET_MARKER not in expected, case["name"]
        if case["kind"] == "log_record" and case["expected"]["redacted"]:
            assert case["expected"]["safe_message"] != case["input"]["message"], case["name"]
