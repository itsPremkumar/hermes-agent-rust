"""Python-side freshness guard for the native ``gateway_state`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_state_fixtures`` (the
cited ``tui_gateway/methods_session.py`` / ``session_registry.py`` /
``session_history.py`` / ``prompt_turn.py`` source lines over injected facts), asserts
the committed fixture bytes still match, and re-reads every shape allowlist from the
real Python source with :mod:`ast`. The Rust replay lives in
``rust/hermes_backend/tests/gateway_state_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_state_fixtures import (
    CREATE_RESULT_FIELDS,
    DENIED_SOURCES,
    FACT_KEYS,
    KINDS,
    LISTING_ORDERS,
    MINTED_KEY_PATTERN,
    RUNTIME_HEX_LEN,
    SEED_MESSAGE_FIELDS,
    SEED_ROLES,
    SESSION_ROW_FIELDS,
    STORED_HEX_LEN,
    VERDICT_KEYS,
    _assign_literal,
    _build,
    _cases,
    _class_fields,
    _dict_keys,
    _func,
    _module_level_assign,
    _new_runtime_hex_len,
    _RECOMPUTE,
    _return_dict,
    _seed_roles,
    _session_order_values,
    _session_row_fields,
    _tree,
    _CONTRACTS_SESSIONS,
    _METHODS_SESSION,
    _SESSION_IDS,
    _SESSION_REGISTRY,
    _SESSIONS_PY,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_state.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "mint": 7,
    "idem": 4,
    "create": 7,
    "info": 4,
    "append": 5,
    "list": 6,
    "recent": 3,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_field_lists_still_match_real_source() -> None:
    """The allowances are read from the pinned files, never from this test's constants."""
    assert _session_row_fields() == SESSION_ROW_FIELDS
    assert _class_fields(_CONTRACTS_SESSIONS, "SeedMessage") == SEED_MESSAGE_FIELDS
    assert _class_fields(_CONTRACTS_SESSIONS, "SessionCreateResult") == CREATE_RESULT_FIELDS
    assert _seed_roles() == SEED_ROLES
    assert tuple(_assign_literal(_SESSIONS_PY, "INTERNAL_LISTING_SOURCES")) == DENIED_SOURCES
    assert _session_order_values() == LISTING_ORDERS
    assert _module_level_assign("_MINTED_SESSION_KEY_RE") == MINTED_KEY_PATTERN
    assert _assign_literal(_SESSION_IDS, "DEFAULT_HEX_LEN") == STORED_HEX_LEN
    assert _new_runtime_hex_len() == RUNTIME_HEX_LEN
    # Guard against a future edit that introduces a second `return {...}` in the row summary.
    assert len(_dict_keys(_return_dict(_func(_METHODS_SESSION, "_session_row_summary")))) == 8
    assert _tree(_SESSION_REGISTRY) is not None  # parsed without importing the gateway


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 36
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["session_row_fields"] == list(SESSION_ROW_FIELDS)
    assert schema["seed_message_fields"] == list(SEED_MESSAGE_FIELDS)
    assert schema["create_result_fields"] == list(CREATE_RESULT_FIELDS)
    assert schema["seed_roles"] == list(SEED_ROLES)
    assert schema["denied_sources"] == list(DENIED_SOURCES)
    assert schema["listing_orders"] == list(LISTING_ORDERS)
    assert schema["minted_key_pattern"] == MINTED_KEY_PATTERN
    assert schema["stored_hex_len"] == STORED_HEX_LEN
    assert schema["runtime_hex_len"] == RUNTIME_HEX_LEN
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
