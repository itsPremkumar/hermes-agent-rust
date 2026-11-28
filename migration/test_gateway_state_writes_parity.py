"""Python-side freshness guard for the native ``gateway_state_writes`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_state_writes_fixtures`` (the cited
real persistence/authority/agent source lines over injected facts), asserts the committed fixture
bytes still match, and re-reads every constant/allowlist from the real Python source with
:mod:`ast`. The Rust replay lives in ``rust/hermes_backend/tests/gateway_state_writes_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_state_writes_fixtures import (
    ADMISSION_QUEUE_MAX,
    AUTOMATIC_END_REASONS,
    AUTOMATIC_END_REASONS_EXTRA,
    FACT_KEYS,
    JSON_SENTINEL,
    KINDS,
    PROFILE_KEY,
    RECOVERABLE_END_REASONS,
    REPLAY_MAX_AGE_SECONDS,
    RESET_END_REASONS,
    REWRITE_COLUMNS,
    SESSION_EPOCH_KEY,
    SESSION_KEY_PREFIX,
    VERDICT_KEYS,
    _assign_literal,
    _automatic_extra,
    _build,
    _cases,
    _insert_columns,
    _RECOMPUTE,
    _AUTH_COORD,
    _COMMON,
    _CORE,
    _PROMPT_AGENT,
    _PROMPT_STORE,
    _SCHEMA_DDL,
    _VOCAB,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_state_writes.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "session_upsert": 4,
    "session_end": 4,
    "message_append": 10,
    "epoch": 3,
    "admit": 5,
    "claim": 5,
    "settle": 3,
    "cancel": 3,
    "lease_acquire": 4,
    "lease_refresh": 2,
    "lease_release": 2,
    "compress_publish": 5,
    "refresh_request": 3,
    "refresh_invalidate": 3,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Allowances are read from the pinned files, never from this test's constants."""
    assert _assign_literal(_SCHEMA_DDL, "_RESET_END_REASONS") == RESET_END_REASONS
    assert _assign_literal(_COMMON, "_RECOVERABLE_END_REASONS") == RECOVERABLE_END_REASONS
    assert _automatic_extra() == AUTOMATIC_END_REASONS_EXTRA
    assert AUTOMATIC_END_REASONS == frozenset(RECOVERABLE_END_REASONS) | set(AUTOMATIC_END_REASONS_EXTRA)
    assert _assign_literal(_VOCAB, "ADMISSION_QUEUE_MAX") == ADMISSION_QUEUE_MAX
    assert _assign_literal(_AUTH_COORD, "DELEGATION_REPLAY_MAX_AGE_SECONDS") == REPLAY_MAX_AGE_SECONDS
    assert _assign_literal(_CORE, "_CONTENT_JSON_PREFIX") == JSON_SENTINEL
    assert _assign_literal(_PROMPT_STORE, "PROFILE_KEY") == PROFILE_KEY
    assert _assign_literal(_PROMPT_STORE, "SESSION_KEY_PREFIX") == SESSION_KEY_PREFIX
    assert _assign_literal(_PROMPT_AGENT, "SESSION_EPOCH_KEY") == SESSION_EPOCH_KEY
    assert len(_insert_columns()) == 27
    assert REWRITE_COLUMNS == (
        "system_prompt", "system_prompt_hash", f"model_config.{SESSION_EPOCH_KEY}"
    )


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 56
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["reset_end_reasons"] == list(RESET_END_REASONS)
    assert schema["automatic_end_reasons"] == sorted(AUTOMATIC_END_REASONS)
    assert schema["admission_queue_max"] == ADMISSION_QUEUE_MAX
    assert schema["replay_max_age_seconds"] == REPLAY_MAX_AGE_SECONDS
    assert schema["json_sentinel"] == JSON_SENTINEL
    assert schema["refresh_profile_key"] == PROFILE_KEY
    assert schema["refresh_session_key_prefix"] == SESSION_KEY_PREFIX
    assert schema["session_epoch_key"] == SESSION_EPOCH_KEY
    assert schema["rewrite_columns"] == list(REWRITE_COLUMNS)
    assert schema["insert_message_columns"] == list(_insert_columns())
    assert "conversation_generations" in schema["bump_generation_sql"]


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert tuple(case["expected"]) == VERDICT_KEYS[case["kind"]], case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
