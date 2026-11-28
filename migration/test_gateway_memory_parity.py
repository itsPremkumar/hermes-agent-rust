"""Python-side freshness guard for the native gateway-memory fixtures.

Re-runs every recorded MEMORY.md / USER.md boundary case through the AST-asserted
Python mirror on each invocation -- including source-shape assertions against
the real memory store, provider, prompt-cache boundary and compression files --
and checks the committed fixture still matches. The Rust replay lives in
``rust/hermes_backend/tests/gateway_memory_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_memory_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_memory.json"

EXPECTED_COUNTS = {
    "normalize": 7,
    "read": 6,
    "write": 11,
    "scope": 6,
    "boundary": 8,
    "commit": 8,
}


def _load() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    kind = case["kind"]
    if kind not in gen.MIRRORS:
        raise AssertionError(f"unknown case kind {kind}")
    return gen.MIRRORS[kind](case["facts"])


def test_fixture_matches_pinned_sources() -> None:
    cases = _load()
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == EXPECTED_COUNTS, counts

    # build_cases() calls assert_source_shapes(): drift in any pinned source
    # fails this test even before the fixture bytes are compared.
    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 46
    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)
    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python shapes; re-run "
            f"gen_gateway_memory_fixtures.py and commit the refreshed fixture"
        )


def test_case_names_unique_and_kinds_complete() -> None:
    cases = _load()
    names = [case["name"] for case in cases]
    assert len(names) == len(set(names))
    assert sum(EXPECTED_COUNTS.values()) == len(cases)
    for case in cases:
        assert set(case) == {"name", "kind", "facts", "expected"}
        assert case["expected"] == _recompute(case)


def test_fail_closed_on_foreign_profile_and_unregistered_boundary() -> None:
    by_name = {case["name"]: case for case in _load()}

    foreign_read = by_name["read_foreign_profile_denied"]["expected"]
    assert foreign_read["decision"] == "denied_foreign_profile"
    foreign_write = by_name["write_foreign_profile_denied"]["expected"]
    assert foreign_write["decision"] == "denied_foreign_profile"
    assert not foreign_write["changed"]
    foreign_scope = by_name["scope_foreign_caller_denied"]["expected"]
    assert foreign_scope["denied"] and not foreign_scope["may_serve"]

    unregistered = by_name["boundary_unregistered_denied"]["expected"]
    assert unregistered["action"] == "denied_unregistered_boundary"
    assert not unregistered["injected"] and not unregistered["cache_break"]
    commit_denied = by_name["commit_unregistered_boundary_denied"]["expected"]
    assert commit_denied["decision"] == "denied"
    assert commit_denied["order"] == [] and not commit_denied["memory_publish"]


def test_memory_revision_never_breaks_the_cached_prefix() -> None:
    by_name = {case["name"]: case for case in _load()}
    frozen = by_name["boundary_live_write_keeps_frozen_snapshot"]["expected"]
    assert frozen["action"] == "frozen_snapshot"
    assert frozen["injected"] and not frozen["cache_break"]
    assert frozen["preserve_identity"]

    deferred = by_name["boundary_builder_drift_deferred"]["expected"]
    assert deferred["action"] == "deferred_to_compression" and not deferred["cache_break"]

    equal = by_name["boundary_compression_equal_keeps_identity"]["expected"]
    assert equal["action"] == "rebuilt_at_compression" and not equal["cache_break"]
    assert equal["preserve_identity"]

    drift = by_name["boundary_compression_drift_is_the_sanctioned_break"]["expected"]
    assert drift["cache_break"] and not drift["preserve_identity"]

    seeded = by_name["boundary_retained_seeded_prompt_keeps_prefix"]["expected"]
    assert not seeded["cache_break"] and seeded["preserve_identity"]

    assert "memory_revision" not in gen.CACHE_BREAK_CAUSES
    assert "compression" in gen.CACHE_BREAK_CAUSES


def test_commit_order_puts_memory_publish_before_the_cache_boundary() -> None:
    by_name = {case["name"]: case for case in _load()}
    ordered = by_name["commit_full_ordered_sequence"]["expected"]
    assert ordered["decision"] == "ordered" and ordered["memory_publish"]
    assert ordered["order"] == [
        "refusal_gates",
        "memory_publish",
        "transcript_commit",
        "session_rebind",
        "cache_boundary",
    ]
    skipped = by_name["commit_no_memory_flush_skips_publish"]["expected"]
    assert not skipped["memory_publish"]
    assert "memory_publish" not in skipped["order"]
    assert skipped["order"][-1] == "cache_boundary"
    for name in (
        "commit_unadmitted_deferred",
        "commit_refusal_gate_refused",
        "commit_checkpoint_unavailable_refused",
    ):
        assert by_name[name]["expected"]["order"] == []


def test_normalize_and_write_caps_match_python_defaults() -> None:
    by_name = {case["name"]: case for case in _load()}
    empty = by_name["normalize_empty_file"]["expected"]
    assert empty["empty"] and empty["limit"] == gen.MEMORY_CHAR_LIMIT
    user = by_name["normalize_user_default_cap"]["expected"]
    assert user["limit"] == gen.USER_CHAR_LIMIT and user["header"] == gen.USER_HEADER
    dedupe = by_name["normalize_dedupe_first_wins"]["expected"]
    assert dedupe["entries"] == ["alpha", "beta"] and dedupe["duplicates_dropped"] == 2
    over = by_name["normalize_over_cap_warns_never_truncates"]["expected"]
    assert over["over_cap"] and len(over["entries"]) == 1  # never truncated

    over_budget = by_name["write_over_budget_checked_on_final_state"]["expected"]
    assert over_budget["decision"] == "over_budget"
    assert over_budget["failure_class"] == "over_budget"
    terminal = by_name["write_retry_cap_is_terminal"]["expected"]
    assert terminal["decision"] == "terminal_retry_cap" and terminal["terminal"]
    single = by_name["write_single_remove_of_last_entry_allowed"]["expected"]
    assert single["decision"] == "committed" and single["changed"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
