"""Python-side freshness guard for the native ``gateway_config_writes`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_config_writes_fixtures`` (the cited
real config/config_backend/config_defaults/config_migrations source lines over injected facts),
asserts the committed fixture bytes still match, and re-reads every constant/allowlist from the real
Python source with :mod:`ast`. The Rust replay lives in
``rust/hermes_backend/tests/gateway_config_writes_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_config_writes_fixtures import (
    BACKEND_ENV,
    BACKEND_KIND_RE,
    CONFIG_FILENAME,
    ENV_CONFIG_KEY_PREFIX,
    ENV_CONFIG_KEY_SUFFIXES,
    ENV_CONFIG_KEYS,
    ENV_SHAPE_RE,
    FACT_KEYS,
    KINDS,
    KNOWN_BACKENDS,
    LATEST_CONFIG_VERSION,
    LEGACY_KEY_STEPS,
    MIGRATION_STEPS,
    NON_SECRET_KEY_SUFFIXES,
    OMISSION_SHOW_LIMIT,
    SECRET_CONFIG_KEY_SUFFIXES,
    SECRET_CONFIG_KEYS,
    STAMP_INDEPENDENT_STEPS,
    SUPPORT_FLOOR_VERSION,
    VERDICT_KEYS,
    _BACKEND,
    _CONFIG,
    _ENV_ROUTING,
    _FILES,
    _MIGRATIONS_FILE,
    _READ_ERRORS,
    _RECOMPUTE,
    _assign_literal,
    _build,
    _cases,
    _config_keys_contract_entries,
    _default_config_value,
    _frozenset_literal,
    _fn_string_literals,
    _migration_steps,
    _omission_show_limit,
    _regex_pattern,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_config_writes.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "write_mode": 10,
    "read_guard": 10,
    "dotted_path": 14,
    "env_route": 12,
    "migration": 10,
    "profile_scope": 8,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Allowances are read from the pinned files, never from this test's constants."""
    assert _omission_show_limit() == OMISSION_SHOW_LIMIT
    assert _assign_literal(_MIGRATIONS_FILE, "SUPPORT_FLOOR_VERSION") == SUPPORT_FLOOR_VERSION
    assert _default_config_value("_config_version") == LATEST_CONFIG_VERSION == MIGRATION_STEPS[-1]
    assert _assign_literal(_BACKEND, "CONFIG_FILENAME") == CONFIG_FILENAME
    assert _assign_literal(_BACKEND, "BACKEND_ENV") == BACKEND_ENV
    assert _regex_pattern(_BACKEND, "_KIND_RE") == BACKEND_KIND_RE
    assert any("file" in text and "remote" in text for text in _fn_string_literals(_BACKEND, "_backend_for"))
    assert list(KNOWN_BACKENDS) == ["file", "remote"]
    assert _regex_pattern(_ENV_ROUTING, "_ENV_SHAPE_RE") == ENV_SHAPE_RE
    assert _frozenset_literal(_CONFIG, "_SECRET_CONFIG_KEYS") == frozenset(SECRET_CONFIG_KEYS)
    assert _assign_literal(_CONFIG, "_SECRET_CONFIG_KEY_SUFFIXES") == SECRET_CONFIG_KEY_SUFFIXES
    assert _assign_literal(_CONFIG, "_NON_SECRET_KEY_SUFFIXES") == NON_SECRET_KEY_SUFFIXES
    assert _frozenset_literal(_CONFIG, "_ENV_CONFIG_KEYS") == frozenset(ENV_CONFIG_KEYS)
    _env_literals = _fn_string_literals(_CONFIG, "_is_env_config_key")
    assert all(suffix in _env_literals for suffix in ENV_CONFIG_KEY_SUFFIXES)
    assert ENV_CONFIG_KEY_PREFIX in _env_literals
    assert _migration_steps() == MIGRATION_STEPS
    assert _frozenset_literal(_MIGRATIONS_FILE, "LEGACY_KEY_STEPS") == LEGACY_KEY_STEPS
    assert _frozenset_literal(_MIGRATIONS_FILE, "STAMP_INDEPENDENT_STEPS") == STAMP_INDEPENDENT_STEPS
    assert "def atomic_roundtrip_yaml_update" in _FILES.read_text(encoding="utf-8")
    assert "def atomic_roundtrip_yaml_save" in _FILES.read_text(encoding="utf-8")
    assert _assign_literal(_READ_ERRORS, "_FIX_PERMS").startswith("Fix the file permissions")
    assert "{backups}" in _assign_literal(_READ_ERRORS, "_FIX_YAML")
    assert _config_keys_contract_entries() > 0


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 64
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["omission_show_limit"] == OMISSION_SHOW_LIMIT
    assert schema["support_floor_version"] == SUPPORT_FLOOR_VERSION
    assert schema["latest_config_version"] == LATEST_CONFIG_VERSION
    assert schema["config_filename"] == CONFIG_FILENAME
    assert schema["backend_env"] == BACKEND_ENV
    assert schema["env_shape_re"] == ENV_SHAPE_RE
    assert schema["known_backends"] == list(KNOWN_BACKENDS)
    assert schema["backend_kind_re"] == BACKEND_KIND_RE
    assert schema["secret_config_keys"] == list(SECRET_CONFIG_KEYS)
    assert schema["secret_config_key_suffixes"] == list(SECRET_CONFIG_KEY_SUFFIXES)
    assert schema["non_secret_key_suffixes"] == list(NON_SECRET_KEY_SUFFIXES)
    assert schema["env_config_key_suffixes"] == list(ENV_CONFIG_KEY_SUFFIXES)
    assert schema["env_config_key_prefix"] == ENV_CONFIG_KEY_PREFIX
    assert schema["env_config_keys"] == list(ENV_CONFIG_KEYS)
    assert schema["migration_steps"] == list(MIGRATION_STEPS)
    assert schema["legacy_key_steps"] == sorted(LEGACY_KEY_STEPS)
    assert schema["stamp_independent_steps"] == sorted(STAMP_INDEPENDENT_STEPS)
    assert schema["fix_perms"] == _assign_literal(_READ_ERRORS, "_FIX_PERMS")
    assert schema["fix_yaml_template"] == _assign_literal(_READ_ERRORS, "_FIX_YAML")
    assert schema["config_keys_contract_entries"] == _config_keys_contract_entries()


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert tuple(case["expected"]) == VERDICT_KEYS[case["kind"]], case["name"]


def test_no_verdict_echoes_a_secret_value() -> None:
    """Verdicts carry key names, path names, booleans and reason codes — never a value."""
    for case in _load()["cases"]:
        text = json.dumps(case["expected"], ensure_ascii=False)
        assert "sk-" not in text, case["name"]
        assert "\x00json:" not in text, case["name"]
        for key in case["expected"]:
            assert key not in {"dp_value", "value", "secret", "password", "api_key"}, case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
