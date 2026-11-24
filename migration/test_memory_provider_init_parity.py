"""Python-side freshness guard for the native memory-provider-init fixtures.

Re-runs the five pinned real helpers (``agent.agent_init_memory_provider``'s
``_unavailable_warning_key`` / ``_warn_once`` / ``_warn_memory_provider_unavailable`` /
``resolve_memory_provider`` / ``_stored_transcript_kwargs``) over each recorded literal case and
checks the verdict still matches ``migration/fixtures/memory_provider_init.json``. The generator,
imported here, patches every impure collaborator; a pinned-source change fails this guard until
fixtures are regenerated. The Rust replay is ``rust/hermes_core/tests/memory_provider_init_parity.rs``.

Freshness only — no crate build, no plugin import, no network, clock, env, real session store or
user sink, and no filesystem write beyond reading the fixture.
"""

from __future__ import annotations

import inspect
import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.agent_init_memory_provider as aim  # noqa: E402
from gen_memory_provider_init_fixtures import CASES, _drive, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "memory_provider_init.json"

FACT_KEYS = {
    "name",
    "kind",
    "home_key",
    "warned_keys",
    "message",
    "reason",
    "db_present",
    "session_message_count",
    "assistant_row_id",
    "first_load_available",
    "parked_notice",
    "provider_dir_before",
    "recovered",
    "second_load_available",
    "provider_dir_after",
    "provider_is_available",
    "unavailable_reason",
    "unavailable_reason_failed",
}

EXPECTED_KEYS = {
    "warning_key",
    "warn_decision",
    "unavailable_message",
    "transcript_kwargs",
    "resolve",
}

RESOLVE_KEYS = {
    "resolved",
    "emitted_messages",
    "warned_keys_after",
    "reason_probed",
    "availability_probed",
}


def test_memory_provider_init_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        facts = case["facts"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name
        assert case["expected"] == _drive(facts), name

        observed = case["expected"]
        # Independently pin the five ported decisions (not through the generator's result).
        assert observed["warning_key"] == [
            facts["home_key"], facts["name"], facts["kind"]
        ], name

        assert observed["warn_decision"]["emitted"] == (
            tuple(observed["warning_key"]) not in {tuple(k) for k in facts["warned_keys"]}
        ), name
        assert observed["warn_decision"]["key"] == observed["warning_key"], name

        expected_count = facts["session_message_count"] if facts["db_present"] else 0
        assert observed["transcript_kwargs"] == {
            "resumed": expected_count > 0 and facts["assistant_row_id"] is not None,
            "message_count": expected_count,
        }, name

        suffix = (" " + facts["reason"]) if facts["reason"] else ""
        assert observed["unavailable_message"].endswith(
            "service environment." + suffix
        ), name

        resolved = observed["resolve"]
        assert resolved["resolved"] in {"provider", "none"}, name
        assert all(
            len(key) == 3 for key in resolved["warned_keys_after"]
        ), name
        assert resolved["warned_keys_after"] == sorted(resolved["warned_keys_after"]), name
        if resolved["reason_probed"]:
            assert resolved["resolved"] == "none", name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact bundle — no paths to live state, clocks or secrets."""
    raw = FIXTURE.read_text(encoding="utf-8").lower()
    assert "sk-" not in raw
    assert "api_key" not in raw
    assert "secret" not in raw

    cases = json.loads(raw)
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in (
            "db_present",
            "first_load_available",
            "provider_dir_before",
            "recovered",
            "second_load_available",
            "provider_dir_after",
            "provider_is_available",
            "unavailable_reason_failed",
        ):
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        assert isinstance(case["facts"]["warned_keys"], list), case["name"]
        assert isinstance(case["facts"]["session_message_count"], int), case["name"]
        assert isinstance(case["expected"], dict), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert set(case["expected"]["resolve"]) == RESOLVE_KEYS, case["name"]


def test_real_helper_names_are_pinned() -> None:
    """The six real defs in agent_init_memory_provider.py are the migration source."""
    helpers = {
        name
        for name, value in inspect.getmembers(aim, inspect.isfunction)
        if value.__module__ == aim.__name__
    }
    assert helpers == {
        "_unavailable_warning_key",
        "_warn_once",
        "_warn_memory_provider_unavailable",
        "resolve_memory_provider",
        "_stored_transcript_kwargs",
        "_memory_provider_init_kwargs",
    }
    assert inspect.signature(aim._unavailable_warning_key).parameters["kind"].default == "unavailable"
    assert inspect.signature(aim._warn_once).parameters["kind"].default == "unavailable"
