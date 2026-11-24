"""Record the F8 runtime-session-child pure contract from the pinned Python.

This is a **read-only** generator: it imports the four real defs from
``agent.runtime_session_child`` and drives them with injected facts only. Every
side effect is replaced by an injected stand-in via ``unittest.mock.patch``:

* a scope dict stands in for the store's bound scope (no store construction);
* ``RuntimeSessionLifecycleMixin.create_session`` records the forwarded call
  instead of applying a ``session.create`` receipt;
* ``finish``/``close`` record the guard outcome (no lock, no outbox owner I/O);
* ``secrets.token_urlsafe`` returns an injected opaque string (no real secret);
* ``call_off_event_loop`` returns an injected ``child.reserve`` reply and
  records the call (no event loop probe, no thread hop);
* ``ChildSessionStore`` is a recorder class (no store, no worker spawn);
* ``PurePosixPath`` supplies the outbox parent (no filesystem access).

Expected values are verdict names, rendered call arguments, refusal messages
and merged scope rows — never a real secret, path, clock value or network
state. The Rust port is ``rust/hermes_backend/src/runtime_session_child.rs``;
its replay is ``rust/hermes_backend/tests/runtime_session_child_parity.rs``;
the freshness guard is ``migration/test_runtime_session_child_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_runtime_session_child_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path, PurePosixPath
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.runtime_session_child as rc  # noqa: E402
import agent.runtime_session_lifecycle as lifecycle  # noqa: E402
import agent.runtime_session_store as session_store  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "runtime_session_child.json"

_REAL_CLASS_DEFS = ("reserved_session_id", "create_session", "close")
_REAL_MODULE_DEF = "reserve_child_store"
_REFUSAL_VERDICTS = {
    "delegation_capacity": "refused_delegation_capacity",
    "delegation_depth_exceeded": "refused_delegation_depth_exceeded",
}
_DEFAULT_PARENT_SCOPE = {
    "session_id": "parent-session",
    "profile_id": "default",
    "secret": "parent-secret-fact",
}
_DEFAULT_OUTBOX_PARENT = "/hermes/sessions/agent-main"
_INJECTED_SECRET = "opaque-child-secret-fact"


# --- injected stand-ins -----------------------------------------------------

def _bare_store(
    scope: dict[str, Any], *, closed: bool = False, failure: Any = False
) -> rc.ChildSessionStore:
    """A store instance with no constructor: only the observed fields are set."""
    store = object.__new__(rc.ChildSessionStore)
    store.scope = scope
    store._outbox_owner = SimpleNamespace(closed=closed)
    store.failure = failure
    return store


class _RecordedChildStore:
    """Recorder for the store the real helper constructs at the end."""

    made: list[_RecordedChildStore] = []

    def __init__(self, rpc: Any, scope: dict[str, Any], outbox: Any):
        self.rpc = rpc
        self.scope = scope
        self.outbox = outbox
        _RecordedChildStore.made.append(self)


# --- case builders (each expected value comes from the REAL helper) ----------

def _facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "scope": {"session_id": "agent:main", "profile_id": "default"},
        "create_session_id": "child-session-1",
        "create_source": "webui",
        "create_fields": {},
        "outbox_closed": False,
        "failure": False,
        "reserve_result": {
            "child": {
                "session_id": "child-session-1",
                "execution_id": "agent:main/child:suffix-a",
                "generation": 3,
            }
        },
        "secret": _INJECTED_SECRET,
        "parent_scope": dict(_DEFAULT_PARENT_SCOPE),
        "outbox_parent": _DEFAULT_OUTBOX_PARENT,
    }
    facts.update(overrides)
    return facts


def _case(
    case_id: str, kind: str, expected: dict[str, Any], **overrides: Any
) -> dict[str, Any]:
    return {"id": case_id, "kind": kind, "facts": _facts(**overrides), "expected": expected}


def _reserved_case(case_id: str, scope: dict[str, Any]) -> dict[str, Any]:
    try:
        value = _bare_store(scope).reserved_session_id
    except KeyError:
        # Python raises; Rust reports a verdict rather than panicking.
        expected = {"verdict": "session_id_missing", "value": None}
    else:
        expected = {"verdict": "session_id_found", "value": value}
    return _case(case_id, "reserved_session_id", expected, scope=scope)


def _create_case(
    case_id: str, fields: dict[str, Any], *, session_id: str = "child-session-1"
) -> dict[str, Any]:
    captured: dict[str, Any] = {}

    def fake_create(self: Any, sid: str, source: str, **kwargs: Any) -> str:
        captured.update(session_id=sid, source=source, kwargs=kwargs)
        return "recorded-create-receipt"

    with patch.object(lifecycle.RuntimeSessionLifecycleMixin, "create_session", fake_create):
        _bare_store({}).create_session(session_id, "webui", **fields)

    assert captured["source"] == "subagent", "caller source must be overridden"
    assert set(captured["kwargs"]) == {"model", "model_config", "system_prompt"}, (
        "extra caller fields must be dropped"
    )
    expected = {
        "verdict": "subagent_create",
        "session_id": captured["session_id"],
        "source": captured["source"],
        "model": captured["kwargs"]["model"],
        "model_config": captured["kwargs"]["model_config"],
        "system_prompt": captured["kwargs"]["system_prompt"],
    }
    return _case(
        case_id,
        "create_session",
        expected,
        create_session_id=session_id,
        create_fields=fields,
    )


def _close_case(case_id: str, *, closed: bool, failure: Any) -> dict[str, Any]:
    calls: list[str] = []

    def fake_finish(self: Any) -> str:
        calls.append("finish")
        return "recorded-finish"

    def fake_close(self: Any) -> None:
        calls.append("close")

    with (
        patch.object(session_store.RuntimeSessionStore, "finish", fake_finish),
        patch.object(session_store.RuntimeSessionStore, "close", fake_close),
    ):
        _bare_store({}, closed=closed, failure=failure).close()

    finished = calls == ["finish", "close"]
    closed_only = calls == ["close"]
    assert finished or closed_only, f"unexpected guard calls: {calls}"
    expected = {
        "verdict": "finish_then_close" if finished else "close_only",
        "finish": finished,
        "close": True,
    }
    return _case(
        case_id,
        "close",
        expected,
        outbox_closed=closed,
        failure=failure,
    )


def _reserve_case(
    case_id: str,
    *,
    result: dict[str, Any],
    parent_scope: dict[str, Any] | None = None,
    outbox_parent: str = _DEFAULT_OUTBOX_PARENT,
    secret: str = _INJECTED_SECRET,
) -> dict[str, Any]:
    parent_scope = _DEFAULT_PARENT_SCOPE if parent_scope is None else parent_scope
    calls: list[tuple[Any, tuple[Any, ...], dict[str, Any]]] = []
    tokens: list[int] = []

    def fake_call(fn: Any, *args: Any, **kwargs: Any) -> dict[str, Any]:
        calls.append((fn, args, kwargs))
        return result

    def fake_token(length: int) -> str:
        tokens.append(length)
        return secret

    parent = SimpleNamespace(
        _apply=lambda *args, **kwargs: None,
        scope=dict(parent_scope),
        path=PurePosixPath(outbox_parent) / "parent-row",
        rpc=lambda *args, **kwargs: None,
    )
    _RecordedChildStore.made = []
    with (
        patch.object(rc.secrets, "token_urlsafe", fake_token),
        patch.object(rc, "call_off_event_loop", fake_call),
        patch.object(rc, "ChildSessionStore", _RecordedChildStore),
    ):
        try:
            child = rc.reserve_child_store(parent)
        except ValueError as exc:
            refused = result["refused"]
            expected = {
                "verdict": _REFUSAL_VERDICTS.get(refused, "refused_unknown"),
                "message": str(exc),
            }
        except (KeyError, IndexError, TypeError):
            # Python raises on a malformed child row; Rust reports a verdict.
            expected = {"verdict": "reservation_incomplete", "message": None}
        else:
            assert isinstance(child, _RecordedChildStore)
            expected = {"verdict": "child_reserved", "scope": child.scope, "outbox": str(child.outbox)}

    assert tokens == [32], "token_urlsafe(32) must be asked exactly once"
    assert len(calls) == 1, "reservation must make one off-loop call"
    fn, args, _ = calls[0]
    assert fn is parent._apply
    assert args == ("child.reserve", {"secret": secret})
    expected = {
        "verdict": expected["verdict"],
        "request": {"secret": secret},
        "message": expected.get("message"),
        "scope": expected.get("scope"),
        "outbox": expected.get("outbox"),
    }
    return _case(
        case_id,
        "reserve_child_store",
        expected,
        reserve_result=result,
        parent_scope=parent_scope,
        outbox_parent=outbox_parent,
        secret=secret,
    )


# --- the 25 deterministic cases ---------------------------------------------

def build_cases() -> list[dict[str, Any]]:
    return [
        # reserved_session_id (3)
        _reserved_case("id_present_string", {"session_id": "agent:main", "profile_id": "default"}),
        _reserved_case("id_present_number", {"session_id": 42}),
        _reserved_case("id_missing", {"profile_id": "default"}),
        # create_session (8)
        _create_case("create_no_fields", {}),
        _create_case(
            "create_model_and_prompt",
            {"model": "test-model", "system_prompt": "be terse"},
        ),
        _create_case(
            "create_all_constructor_keys",
            {
                "model_config": {
                    "max_iterations": 250,
                    "max_tokens": 4096,
                    "reasoning_config": {"effort": "high"},
                    "yolo_mode": True,
                }
            },
        ),
        _create_case(
            "create_filters_unknown_keys",
            {
                "model_config": {
                    "max_iterations": 12,
                    "temperature": 0.4,
                    "reasoning_config": None,
                    "yolo_mode": False,
                    "api_key": "should-not-pass",
                }
            },
        ),
        _create_case("create_empty_config_is_null", {"model_config": {}}),
        _create_case("create_none_config", {"model_config": None}),
        _create_case(
            "create_extra_fields_dropped",
            {
                "model": "m1",
                "user_id": "user-1",
                "cwd": "/workspace",
                "model_config": {"max_tokens": 10},
            },
        ),
        _create_case(
            "create_falsy_allowed_values",
            {"model_config": {"yolo_mode": False, "max_iterations": 0}},
        ),
        # close (5)
        _close_case("close_open_no_failure", closed=False, failure=False),
        _close_case("close_closed_no_failure", closed=True, failure=False),
        _close_case("close_open_with_failure", closed=False, failure="outbox write failed"),
        _close_case("close_closed_with_failure", closed=True, failure="outbox write failed"),
        _close_case("close_open_empty_failure", closed=False, failure=""),
        # reserve_child_store (9)
        _reserve_case(
            "reserve_success_basic",
            result={
                "child": {
                    "session_id": "child-session-1",
                    "execution_id": "agent:main/child:suffix-a",
                    "generation": 3,
                }
            },
        ),
        _reserve_case(
            "reserve_success_scope_override",
            result={
                "child": {
                    "session_id": "new-child-session",
                    "execution_id": "agent:main/child:nested:suffix-b",
                    "profile_id": "satellite",
                }
            },
            parent_scope={"session_id": "old-parent-session", "secret": "parent-secret-fact"},
        ),
        _reserve_case("reserve_refusal_capacity", result={"refused": "delegation_capacity"}),
        _reserve_case(
            "reserve_refusal_depth",
            result={"refused": "delegation_depth_exceeded"},
        ),
        _reserve_case(
            "reserve_refusal_unknown",
            result={"refused": "maintenance_draining"},
        ),
        _reserve_case("reserve_refusal_empty_reason", result={"refused": ""}),
        _reserve_case(
            "reserve_execution_id_no_colon",
            result={"child": {"session_id": "c", "execution_id": "plainid"}},
        ),
        _reserve_case(
            "reserve_multi_colon_suffix",
            result={"child": {"execution_id": "agent:main/child:nested:tail", "generation": 1}},
        ),
        _reserve_case("reserve_missing_child", result={}),
    ]


def _verify_python_contract() -> None:
    """Pin the four real defs; drift fails generation."""
    for name in _REAL_CLASS_DEFS:
        assert hasattr(rc.ChildSessionStore, name), f"missing real def: {name}"
    assert callable(getattr(rc, _REAL_MODULE_DEF)), f"missing real def: {_REAL_MODULE_DEF}"
    from persistence.workers.vocabulary import WORKER_CONSTRUCTOR_CONFIG_KEYS

    assert set(WORKER_CONSTRUCTOR_CONFIG_KEYS) == {
        "max_iterations",
        "max_tokens",
        "reasoning_config",
        "yolo_mode",
    }, "constructor key set drifted"


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-runtime-session-child-v1",
        "partial": (
            "pure decisions only: scope rows, create fields, close guard, an opaque "
            "secret and the child.reserve reply are injected facts; no process spawn, "
            "fs, env, clock, network, LLM, event loop or real secret values"
        ),
        "source": (
            "agent.runtime_session_child::ChildSessionStore.reserved_session_id "
            "+ create_session + close + reserve_child_store(decision core)"
        ),
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
