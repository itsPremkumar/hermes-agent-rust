"""Freshness guard for the untrusted-skill / JIT-projection fixture.

Re-reads the pinned Python source via :mod:`ast` (import of the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with
the stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_skill_guard_parity.rs``. Freshness only —
no crate build, filesystem walk, environment read, clock or network.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_skill_guard_fixtures import (
    ACT_KEYS,
    DESC_LIMIT,
    FACT_KEYS,
    FM_KEYS,
    INSTRUCTION_MARKER,
    INVOCATION_PREFIX,
    MAX_WATCHED_SCOPES,
    PATH_KEYS,
    PROJECTION_KEYS,
    RELOAD_KEYS,
    SCANNER_VERSION,
    SCOPE_KEYS,
    SIG_KEYS,
    SINGLE_SKILL_MARKER,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_skill_guard.json"

_FAIL_CLOSED = frozenset(
    {
        "community_critical_blocked",
        "trusted_dangerous_force_still_blocked",
        "agent_created_dangerous_ask",
        "symlink_escape_blocks",
        "absolute_symlink_escape",
        "broken_symlink_blocks",
        "traversal_escape",
        "absolute_candidate_escape",
        "malformed_frontmatter_no_fence",
        "description_too_long",
        "marketing_description",
    }
)


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == "hermes-gateway-skill-guard-v1"
    assert data["scanner_version"] == SCANNER_VERSION == "skills-guard-v16"
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("tools/skills_guard.py::")


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 24 <= len(recorded) <= 32
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        assert tuple(case["input"]["frontmatter"]) == FM_KEYS, name
        assert tuple(case["input"]["path"]) == PATH_KEYS, name
        assert tuple(case["input"]["activation"]) == ACT_KEYS, name
        assert tuple(case["input"]["signature"]) == SIG_KEYS, name
        assert tuple(case["input"]["projection"]) == PROJECTION_KEYS, name
        for item in case["input"]["signature"]["scopes"]:
            assert tuple(item) == SCOPE_KEYS, name
        assert tuple(case["expected"]["reload"]) == RELOAD_KEYS, name
        for row in case["expected"]["signature_rows"]:
            assert tuple(row) == SCOPE_KEYS, name


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_python_defaults_and_pinned_markers() -> None:
    assert INVOCATION_PREFIX == "[IMPORTANT: The user has invoked the "
    assert SINGLE_SKILL_MARKER == "The full skill content is loaded below.]"
    assert INSTRUCTION_MARKER.startswith("The user has provided the following instruction")
    assert DESC_LIMIT == 60
    assert MAX_WATCHED_SCOPES == 32


def test_fail_closed_and_cache_boundary_vocabulary() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert _FAIL_CLOSED <= by_name.keys()
    for name in _FAIL_CLOSED:
        assert by_name[name]["fail_closed"] is True, name
        assert by_name[name]["activated"] is False, name

    for expected in by_name.values():
        # A skill scope change never touches the cached system-prompt prefix or toolsets.
        assert expected["prefix_stable"] is True
        assert expected["system_prompt_cache_invalidated"] is False
        assert expected["toolsets_changed"] is False
        assert expected["reload"]["prefix_invalidated"] is False
        projection = expected["projection"]
        assert projection["role"] == "user"
        assert projection["system_prompt_mutated"] is False
        assert projection["toolsets_changed"] is False
        if projection["boundary_registered"]:
            message = projection["message"]
            prefix = projection["stable_prefix"]
            assert message.startswith(prefix)
            assert len(message) > len(prefix)
            assert prefix.endswith(INSTRUCTION_MARKER)
            assert projection["volatile_tail"] == message[len(prefix) :]
        else:
            assert projection["stable_prefix"] == ""

    assert by_name["builtin_single_skill_boundary"]["projection"]["boundary_registered"] is True
    assert by_name["empty_instruction_no_boundary"]["projection"]["boundary_registered"] is False
    assert by_name["instruction_with_runtime_note"]["projection"]["volatile_tail"].endswith(
        "[Runtime note: session resumed]"
    )
    assert len(by_name["scope_cap_32"]["signature_rows"]) == MAX_WATCHED_SCOPES + 1


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in ("OPENAI_API_KEY", "api_key", "C:\\Users", "os.environ", "skills-sh token"):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
