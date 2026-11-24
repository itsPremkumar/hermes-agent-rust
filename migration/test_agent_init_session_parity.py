"""Python-side freshness guard for the native session-init fixtures.

Re-runs the four pinned real functions (``agent.agent_init_session._publish_session_id``,
``writer_interface``, ``stand_in_interface`` and ``agent_interface``) over each recorded literal
case and checks the publish route plus the three interface-handle outcomes still match
``migration/fixtures/agent_init_session.json``. The generator, imported here, injects every
impure boundary; a pinned-source change fails this guard until fixtures are regenerated. The Rust
replay is ``rust/hermes_core/tests/agent_init_session_parity.rs``.

Freshness only — no crate build, no network, clock, real environment, filesystem write, secret or
LLM read.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_agent_init_session_fixtures import CASES, _drive, _expected  # noqa: E402

FIXTURE = _HERE / "fixtures" / "agent_init_session.json"

FACT_KEYS = {
    "session_id",
    "contextvar_bridge_ok",
    "delegation_check_ok",
    "delegated_child",
    "persistence_handle",
    "persistence_read_only",
    "store_present",
    "hermes_state_imported",
    "session_db_is_session_db",
    "session_db_read_only",
    "session_db_store_handle",
    "agent_persistence_handle",
    "agent_persistence_read_only",
    "agent_session_db_present",
}

EXPECTED_KEYS = {
    "publish_route",
    "writer_interface",
    "stand_in_interface",
    "agent_interface",
}

BOOL_KEYS = {
    "contextvar_bridge_ok",
    "delegation_check_ok",
    "delegated_child",
    "persistence_read_only",
    "store_present",
    "hermes_state_imported",
    "session_db_is_session_db",
    "session_db_read_only",
    "agent_persistence_read_only",
    "agent_session_db_present",
}


def test_agent_init_session_fixture_matches_python_source() -> None:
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

        # _publish_session_id decision core (:8-24), pinned independently of the generator.
        if facts["contextvar_bridge_ok"]:
            route = "contextvar"
        elif facts["delegation_check_ok"] and facts["delegated_child"]:
            route = "none"
        else:
            route = "env_fallback"
        assert observed["publish_route"] == route, name

        # writer_interface (:27-31), pinned independently of the generator.
        assert observed["writer_interface"] == (
            facts["persistence_handle"]
            if (
                facts["store_present"]
                and facts["persistence_handle"] is not None
                and not facts["persistence_read_only"]
            )
            else None
        ), name

        # stand_in_interface (:34-43), pinned independently of the generator.
        assert observed["stand_in_interface"] == (
            facts["session_db_store_handle"]
            if (
                facts["hermes_state_imported"]
                and facts["session_db_is_session_db"]
                and not facts["session_db_read_only"]
            )
            else None
        ), name

        # agent_interface (:46-48) = writer_interface(agent.persistence, agent._session_db).
        assert observed["agent_interface"] == (
            facts["agent_persistence_handle"]
            if (
                facts["agent_session_db_present"]
                and facts["agent_persistence_handle"] is not None
                and not facts["agent_persistence_read_only"]
            )
            else None
        ), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact bundle — no live state, clocks, env writes or secrets."""
    raw = FIXTURE.read_text(encoding="utf-8").lower()
    assert "sk-" not in raw
    assert "api_key" not in raw
    assert "secret" not in raw

    cases = json.loads(raw)
    for case in cases:
        assert isinstance(case["name"], str), case["name"]
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        for key in BOOL_KEYS:
            assert isinstance(case["facts"][key], bool), (case["name"], key)
        for key in (
            "persistence_handle",
            "session_db_store_handle",
            "agent_persistence_handle",
        ):
            assert case["facts"][key] is None or isinstance(case["facts"][key], str), (
                case["name"],
                key,
            )
        assert isinstance(case["facts"]["session_id"], str), case["name"]
        assert isinstance(case["expected"], dict), case["name"]
        assert set(case["expected"]) == EXPECTED_KEYS, case["name"]
        assert case["expected"]["publish_route"] in {
            "contextvar",
            "env_fallback",
            "none",
        }, case["name"]


def test_real_source_has_exactly_four_functions() -> None:
    """The pinned module exposes exactly the four defs this slice ports — no more, no less."""
    import ast

    source = (_REPO / "agent" / "agent_init_session.py").read_text(encoding="utf-8")
    defs = [
        node.name
        for node in ast.parse(source).body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    ]
    assert defs == [
        "_publish_session_id",
        "writer_interface",
        "stand_in_interface",
        "agent_interface",
    ]
