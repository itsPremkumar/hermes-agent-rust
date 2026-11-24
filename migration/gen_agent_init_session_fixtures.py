"""Record deterministic F4 session-init/resume decisions from pinned Python.

`agent/agent_init_session.py` has exactly four real defs (found by grep, no invented helpers):

* ``_publish_session_id`` (:8-24) — publishes the session id to a ContextVar bridge, with a legacy
  ``os.environ["HERMES_SESSION_ID"]`` fallback that is suppressed for delegated children.
* ``writer_interface`` (:27-31) — returns ``persistence`` when there is a store, a persistence
  handle and the handle is writable, else ``None``.
* ``stand_in_interface`` (:34-43) — returns the ``_store`` handle a writable
  ``hermes_state._SessionDB`` forwards to, else ``None``.
* ``agent_interface`` (:46-48) — ``writer_interface(agent.persistence, agent._session_db)``.

The two impure boundaries are injected as literal facts and ported as PARTIAL decision cores:

* ``_publish_session_id`` writes a ContextVar and ``os.environ`` — the Rust port replays only the
  *route decision* (contextvar / env-fallback / no-publish) from three injected booleans; no real
  ContextVar or environment write happens in Rust.
* ``stand_in_interface`` reads ``sys.modules["hermes_state"]`` and does an ``isinstance`` check —
  the Rust port takes the module-present / isinstance / read-only / store-handle results as facts.

The REAL functions are imported from the pinned source file and executed on injected stubs; every
observed value comes from the real Python body, not a re-implementation. No filesystem, clock,
network, LLM, real environment or real secret is read or written.

The Rust replay is ``rust/hermes_core/tests/agent_init_session_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_agent_init_session_fixtures.py
"""

from __future__ import annotations

import importlib.util
import json
import sys
import types
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "agent_init_session.json"


def _load_real_module() -> types.ModuleType:
    """Load the real ``agent_init_session.py`` under a private name.

    The file imports only ``os`` and ``sys`` at module scope, so no dependency stubs are needed;
    loading by path avoids executing the full ``agent`` package facade. The two impure module
    lookups used inside the helpers are replaced at call time in :func:`_drive`.
    """
    spec = importlib.util.spec_from_file_location(
        "agent_init_session_under_test", _REPO / "agent" / "agent_init_session.py"
    )
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load agent/agent_init_session.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_real = _load_real_module()


def _mod(name: str, **attrs: object) -> types.ModuleType:
    module = types.ModuleType(name)
    for key, value in attrs.items():
        setattr(module, key, value)
    return module


def _writer(label: str, read_only: bool) -> types.SimpleNamespace:
    """A stand-in for a persistence handle: carries a serializable label and ``read_only``."""
    return types.SimpleNamespace(handle=label, read_only=read_only)


def _drive(facts: dict) -> dict:
    """Execute the four REAL pinned functions over injected stubs; return observed outcomes."""
    observed: dict = {}

    # ---- _publish_session_id(:8-24) -------------------------------------------------------
    environ: dict[str, str] = {}
    contextvar_calls: list[str] = []

    def succeed(sid: str) -> None:
        contextvar_calls.append(sid)

    def fail_session(_sid: str) -> None:
        raise RuntimeError("injected ContextVar bridge failure")

    def fail_delegation() -> bool:
        raise RuntimeError("injected delegation-context check failure")

    gateway_ctx = _mod(
        "gateway.session_context",
        set_current_session_id=succeed if facts["contextvar_bridge_ok"] else fail_session,
    )
    delegation_ctx = _mod(
        "agent.delegation_context",
        is_delegated_child_context=(
            (lambda: facts["delegated_child"])
            if facts["delegation_check_ok"]
            else fail_delegation
        ),
    )
    gateway_pkg = _mod("gateway")
    gateway_pkg.__path__ = []  # type: ignore[attr-defined]
    agent_pkg = _mod("agent")
    agent_pkg.__path__ = []  # type: ignore[attr-defined]

    with (
        patch.dict(sys.modules, {
            "gateway": gateway_pkg,
            "gateway.session_context": gateway_ctx,
            "agent": agent_pkg,
            "agent.delegation_context": delegation_ctx,
        }),
        patch.object(_real, "os", types.SimpleNamespace(environ=environ)),
    ):
        _real._publish_session_id(facts["session_id"])

    contextvar_published = contextvar_calls == [facts["session_id"]]
    env_published = environ.get("HERMES_SESSION_ID") == facts["session_id"]
    if contextvar_published:
        observed["publish_route"] = "contextvar"
    elif env_published:
        observed["publish_route"] = "env_fallback"
    else:
        observed["publish_route"] = "none"

    # ---- writer_interface(:27-31) ---------------------------------------------------------
    persistence = (
        _writer(facts["persistence_handle"], facts["persistence_read_only"])
        if facts["persistence_handle"] is not None
        else None
    )
    store = object() if facts["store_present"] else None
    writer_result = _real.writer_interface(persistence, store)
    observed["writer_interface"] = (
        writer_result.handle if writer_result is not None else None
    )

    # ---- stand_in_interface(:34-43) -------------------------------------------------------
    session_db_cls = type("_SessionDB", (), {})
    if facts["session_db_is_session_db"]:
        session_db = session_db_cls()
        session_db.read_only = facts["session_db_read_only"]  # type: ignore[attr-defined]
        session_db._store = facts["session_db_store_handle"]  # type: ignore[attr-defined]
    else:
        session_db = _writer(
            str(facts["session_db_store_handle"]), facts["session_db_read_only"]
        )
    modules = dict(sys.modules)
    if facts["hermes_state_imported"]:
        modules["hermes_state"] = _mod("hermes_state", _SessionDB=session_db_cls)
    else:
        modules.pop("hermes_state", None)
    with patch.object(_real, "sys", types.SimpleNamespace(modules=modules)):
        stand_in_result = _real.stand_in_interface(session_db)
    observed["stand_in_interface"] = stand_in_result

    # ---- agent_interface(:46-48) ----------------------------------------------------------
    agent = types.SimpleNamespace()
    agent.persistence = (
        _writer(facts["agent_persistence_handle"], facts["agent_persistence_read_only"])
        if facts["agent_persistence_handle"] is not None
        else None
    )
    agent._session_db = object() if facts["agent_session_db_present"] else None
    agent_result = _real.agent_interface(agent)
    observed["agent_interface"] = agent_result.handle if agent_result is not None else None

    return observed


def _expected(facts: dict) -> dict:
    """Re-run the real functions and cross-check each decision against the injected facts."""
    observed = _drive(facts)

    if facts["contextvar_bridge_ok"]:
        route = "contextvar"
    elif facts["delegation_check_ok"] and facts["delegated_child"]:
        route = "none"
    else:
        route = "env_fallback"
    assert observed["publish_route"] == route, (facts["session_id"], "publish_route")

    writer = (
        facts["persistence_handle"]
        if (
            facts["store_present"]
            and facts["persistence_handle"] is not None
            and not facts["persistence_read_only"]
        )
        else None
    )
    assert observed["writer_interface"] == writer, (facts["session_id"], "writer_interface")

    stand_in = (
        facts["session_db_store_handle"]
        if (
            facts["hermes_state_imported"]
            and facts["session_db_is_session_db"]
            and not facts["session_db_read_only"]
        )
        else None
    )
    assert observed["stand_in_interface"] == stand_in, (facts["session_id"], "stand_in_interface")

    agent = (
        facts["agent_persistence_handle"]
        if (
            facts["agent_session_db_present"]
            and facts["agent_persistence_handle"] is not None
            and not facts["agent_persistence_read_only"]
        )
        else None
    )
    assert observed["agent_interface"] == agent, (facts["session_id"], "agent_interface")
    return observed


def _case(name: str, **overrides: object) -> dict:
    facts = {
        "session_id": "session-1",
        "contextvar_bridge_ok": False,
        "delegation_check_ok": True,
        "delegated_child": False,
        "persistence_handle": None,
        "persistence_read_only": False,
        "store_present": False,
        "hermes_state_imported": False,
        "session_db_is_session_db": False,
        "session_db_read_only": False,
        "session_db_store_handle": None,
        "agent_persistence_handle": None,
        "agent_persistence_read_only": False,
        "agent_session_db_present": False,
    }
    facts.update(overrides)
    return {"name": name, "facts": facts}


CASES = [
    # 1-5. _publish_session_id decision core (all three routes + the delegation-check failure).
    _case("publish_contextvar_ok", session_id="s-ctx", contextvar_bridge_ok=True),
    _case(
        "publish_env_fallback_root",
        session_id="s-env",
        contextvar_bridge_ok=False,
        delegation_check_ok=True,
        delegated_child=False,
    ),
    _case(
        "publish_env_fallback_check_failed",
        session_id="s-failcheck",
        delegation_check_ok=False,
        delegated_child=False,
    ),
    _case(
        "publish_none_delegated_child",
        session_id="s-child",
        delegation_check_ok=True,
        delegated_child=True,
    ),
    _case(
        "publish_env_check_failed_ignores_delegated_flag",
        session_id="s-failflag",
        delegation_check_ok=False,
        delegated_child=True,
    ),
    # 6-9. writer_interface: every guard of `store is not None and persistence is not None and
    #       not persistence.read_only`.
    _case("writer_no_store", persistence_handle="h-writer", store_present=False),
    _case("writer_no_persistence", persistence_handle=None, store_present=True),
    _case(
        "writer_read_only",
        persistence_handle="h-ro",
        store_present=True,
        persistence_read_only=True,
    ),
    _case("writer_writable", persistence_handle="h-ok", store_present=True),
    # 10-12. stand_in_interface: module import, isinstance, read_only and the _store handle.
    _case(
        "stand_in_module_missing",
        session_db_is_session_db=True,
        session_db_store_handle="h-standin",
    ),
    _case(
        "stand_in_not_session_db",
        hermes_state_imported=True,
        session_db_is_session_db=False,
        session_db_store_handle="h-standin",
    ),
    _case(
        "stand_in_read_only",
        hermes_state_imported=True,
        session_db_is_session_db=True,
        session_db_read_only=True,
        session_db_store_handle="h-standin",
    ),
    # 13-14. writable SessionDB with and without an underlying store handle.
    _case(
        "stand_in_writable_with_store",
        hermes_state_imported=True,
        session_db_is_session_db=True,
        session_db_store_handle="h-standin",
    ),
    _case(
        "stand_in_writable_no_store",
        hermes_state_imported=True,
        session_db_is_session_db=True,
        session_db_store_handle=None,
    ),
    # 15-18. agent_interface: writer_interface over getattr(agent, ...).
    _case("agent_writer_no_session_db", agent_persistence_handle="h-agent"),
    _case(
        "agent_writer_no_persistence",
        agent_session_db_present=True,
        agent_persistence_handle=None,
    ),
    _case(
        "agent_writer_read_only",
        agent_session_db_present=True,
        agent_persistence_handle="h-ro",
        agent_persistence_read_only=True,
    ),
    _case(
        "agent_writer_writable",
        agent_session_db_present=True,
        agent_persistence_handle="h-agent",
    ),
    # 19-21. Combined bundles exercising all four helpers together.
    _case(
        "combined_all_helpers_writable",
        session_id="s-combo",
        delegation_check_ok=False,
        persistence_handle="h-writer",
        store_present=True,
        hermes_state_imported=True,
        session_db_is_session_db=True,
        session_db_store_handle="h-standin",
        agent_persistence_handle="h-agent",
        agent_session_db_present=True,
    ),
    _case(
        "combined_delegated_and_read_only",
        session_id="s-combo2",
        delegated_child=True,
        persistence_handle="h-writer",
        store_present=True,
        persistence_read_only=True,
        hermes_state_imported=True,
        session_db_is_session_db=True,
        session_db_read_only=True,
        session_db_store_handle="h-standin",
        agent_persistence_handle="h-agent",
        agent_session_db_present=True,
        agent_persistence_read_only=True,
    ),
    _case(
        "combined_contextvar_and_writable",
        session_id="s-combo3",
        contextvar_bridge_ok=True,
        persistence_handle="h-writer",
        store_present=True,
        hermes_state_imported=True,
        session_db_is_session_db=True,
        session_db_store_handle="h-standin",
        agent_persistence_handle="h-agent",
        agent_session_db_present=True,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
