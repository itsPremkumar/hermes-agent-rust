"""Record deterministic dead-connection decisions from the pinned Python.

F4 port of the CPU-bound decision layer of
``agent/agent_runtime_helpers_dead_connections.py``: the non-blocking socket-peek classification,
the per-pool dead-socket count, and the primary + cached-request client sweep with its best-effort
probe loop, warning aggregation and cleanup dispatch. Every read is injected as a literal fact —
no real socket, clock, env, filesystem, network, config, agent method, logger or LLM is touched.

The REAL functions are imported from the real source file and *executed* on injected fakes:

* ``_socket_is_dead`` (:13-25) — fake socket records `setblocking` / `recv` and raises injected
  `BlockingIOError` / `OSError`.
* ``_count_dead_pool_sockets`` (:28-31) — ``_iter_pool_sockets`` is stubbed in ``sys.modules``
  to yield the injected fake sockets.
* ``cleanup_dead_connections`` (:34-93) — fake agent carries injected clients / cache / cleanup
  hooks; the module logger is a recording fake.

``socket`` (imported inside ``_socket_is_dead``) is replaced with a tiny constants-only stub so no
real socket module is even loaded. The verdict is reconstructed purely from what the REAL function
observes through those fakes (pool-walk calls, debug/warning log records, cleanup-hook calls and
its return value), not from a re-implementation.

The Rust replay is ``rust/hermes_core/tests/dead_connections_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_dead_connections_fixtures.py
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

OUT = _REPO / "migration" / "fixtures" / "dead_connections.json"


def _load_real_module() -> types.ModuleType:
    """Load the real source file (stdlib-only imports, no side effects at import time)."""
    spec = importlib.util.spec_from_file_location(
        "dead_connections_under_test",
        _REPO / "agent" / "agent_runtime_helpers_dead_connections.py",
    )
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load agent/agent_runtime_helpers_dead_connections.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_real_module = _load_real_module()

SOCKET_OUTCOMES = ("eof", "data", "would_block", "error")
COUNT_CASES: tuple[tuple[str, ...], ...] = (
    (),
    ("data",),
    ("would_block",),
    ("eof",),
    ("error",),
    ("eof", "data", "error", "would_block", "eof"),
    ("error", "error", "data"),
)


# ---- recording fakes for the side-effecting boundaries ----------------------


class _FakeLogger:
    def __init__(self) -> None:
        self.records: list[tuple[str, str, tuple[object, ...]]] = []

    def debug(self, msg: str, *args: object, **kwargs: object) -> None:
        self.records.append(("debug", msg, args))

    def warning(self, msg: str, *args: object, **kwargs: object) -> None:
        self.records.append(("warning", msg, args))


class _FakeSocket:
    def __init__(self, outcome: str, trace: list[str]) -> None:
        self.outcome = outcome
        self.trace = trace
        self.blocking_calls: list[bool] = []

    def setblocking(self, flag: bool) -> None:
        self.blocking_calls.append(bool(flag))

    def recv(self, count: int, flags: int) -> bytes:
        self.trace.append(f"recv:{self.outcome}")
        if self.outcome == "eof":
            return b""
        if self.outcome == "data":
            return b"x"
        if self.outcome == "would_block":
            raise BlockingIOError("no data available")
        if self.outcome == "error":
            raise OSError("connection reset")
        raise AssertionError(f"unknown socket outcome {self.outcome!r}")


class _FakeClient:
    def __init__(
        self, name: str, sockets: list[str], raises: bool, trace: list[str]
    ) -> None:
        self.name = name
        self.sockets = sockets
        self.raises = raises
        self.trace = trace


def _make_iter_pool_sockets(trace: list[str]):
    def iter_pool_sockets(client: _FakeClient):
        trace.append(f"pool:{client.name}")
        if client.raises:
            raise OSError("pool walk failed")
        return iter([_FakeSocket(outcome, trace) for outcome in client.sockets])

    return iter_pool_sockets


def _sockets_of(probe: dict) -> list[str]:
    return list(probe["sockets"]) if probe["type"] == "sockets" else []


def _raises_of(probe: dict) -> bool:
    return probe["type"] == "raised"


class _FakeAgent:
    def __init__(self, facts: dict, trace: list[str]) -> None:
        self.client = (
            _FakeClient(
                "primary",
                _sockets_of(facts["primary_probe"]),
                _raises_of(facts["primary_probe"]),
                trace,
            )
            if facts["has_primary"]
            else None
        )
        self.primary_cleanup_raises = facts["primary_cleanup_raises"]
        self.request_cleanup_raises = facts["request_cleanup_raises"]
        self.cleanup_calls: list[tuple[str, str]] = []

        request = None
        if facts["has_request_client"]:
            if facts["request_is_primary"]:
                request = self.client
            else:
                request = _FakeClient(
                    "request",
                    _sockets_of(facts["request_probe"]),
                    _raises_of(facts["request_probe"]),
                    trace,
                )
        self._request_client_cache = {"client": request} if request is not None else None

    def _replace_primary_openai_client(self, reason: str) -> None:
        self.cleanup_calls.append(("primary", reason))
        if self.primary_cleanup_raises:
            raise RuntimeError("replace failed")

    def _close_cached_request_openai_client(self, reason: str) -> None:
        self.cleanup_calls.append(("request", reason))
        if self.request_cleanup_raises:
            raise RuntimeError("close failed")


def _module_stubs(iter_fn) -> dict[str, object]:
    """Constants-only `socket` stub plus the two `agent.*` import-time stubs."""
    fake_socket = types.SimpleNamespace(MSG_PEEK=2, MSG_DONTWAIT=64)
    agent_pkg = types.ModuleType("agent")
    agent_pkg.__path__ = [str(_REPO / "agent")]
    runtime = types.ModuleType("agent.agent_runtime_helpers")
    runtime._iter_pool_sockets = iter_fn
    return {
        "socket": fake_socket,
        "agent": agent_pkg,
        "agent.agent_runtime_helpers": runtime,
    }


# ---- expected verdicts, produced by executing the REAL functions -------------


def _expected_socket(outcome: str) -> dict:
    trace: list[str] = []
    sock = _FakeSocket(outcome, trace)
    with patch.dict(sys.modules, {"socket": types.SimpleNamespace(MSG_PEEK=2, MSG_DONTWAIT=64)}):
        dead = _real_module._socket_is_dead(sock)
    return {"outcome": outcome, "dead": dead}


def _expected_count(sockets: tuple[str, ...]) -> dict:
    trace: list[str] = []
    client = _FakeClient("count", list(sockets), False, trace)
    with patch.dict(sys.modules, _module_stubs(_make_iter_pool_sockets(trace))):
        count = _real_module._count_dead_pool_sockets(client)
    return {"sockets": list(sockets), "count": count}


def _expected(facts: dict) -> dict:
    logger = _FakeLogger()
    trace: list[str] = []
    agent = _FakeAgent(facts, trace)
    with (
        patch.object(_real_module, "logger", logger),
        patch.dict(sys.modules, _module_stubs(_make_iter_pool_sockets(trace))),
    ):
        returned = _real_module.cleanup_dead_connections(agent)

    def args_for(level: str, prefix: str) -> tuple[object, ...] | None:
        return next(
            (args for log_level, msg, args in logger.records if log_level == level and msg.startswith(prefix)),
            None,
        )

    probe_args = "Dead connection check error for %s client"
    cleanup_args = "Dead connection cleanup error for %s client"
    warn = args_for("warning", "Found %d dead connection(s)")
    return {
        # The pool-walk fake records exactly the clients the real function built, in order.
        "clients": [entry[5:] for entry in trace if entry.startswith("pool:")],
        "probe_errors": [
            args[0]
            for level, msg, args in logger.records
            if level == "debug" and msg == probe_args
        ],
        "total_dead": warn[0] if warn else 0,
        "labels": warn[1] if warn else "",
        "warning_logged": warn is not None,
        "cleanups": [call[0] for call in agent.cleanup_calls],
        "cleanup_errors": [
            args[0]
            for level, msg, args in logger.records
            if level == "debug" and msg == cleanup_args
        ],
        "returned": returned,
    }


# ---- deterministic cases ---------------------------------------------------


def probe(sockets: tuple[str, ...] = (), *, raised: bool = False) -> dict:
    """Injected pool-probe outcome — a literal, never a live socket/client."""
    return {"type": "raised"} if raised else {"type": "sockets", "sockets": list(sockets)}


def case(
    name: str,
    *,
    has_primary: bool = True,
    has_request_client: bool = False,
    request_is_primary: bool = False,
    primary_probe_value: dict | None = None,
    request_probe_value: dict | None = None,
    primary_cleanup_raises: bool = False,
    request_cleanup_raises: bool = False,
) -> dict:
    return {
        "name": name,
        "facts": {
            "has_primary": has_primary,
            "has_request_client": has_request_client,
            "request_is_primary": request_is_primary,
            "primary_probe": primary_probe_value or probe(),
            "request_probe": request_probe_value or probe(),
            "primary_cleanup_raises": primary_cleanup_raises,
            "request_cleanup_raises": request_cleanup_raises,
        },
    }


CASES = [
    # 1. No clients at all (:57-58).
    case("no_clients", has_primary=False),
    # 2-6. A single primary client: healthy peeks vs each dead branch (:16-22).
    case("primary_only_healthy", primary_probe_value=probe(("data", "would_block"))),
    case("primary_only_eof_dead", primary_probe_value=probe(("eof",))),
    case("primary_error_socket_dead", primary_probe_value=probe(("error",))),
    case("primary_would_block_healthy", primary_probe_value=probe(("would_block",))),
    case(
        "primary_mixed_counts",
        primary_probe_value=probe(("eof", "data", "error", "would_block", "eof")),
    ),
    # 7-8. Cached request client and the identity guard (:49-56).
    case(
        "request_only",
        has_primary=False,
        has_request_client=True,
        request_probe_value=probe(("eof",)),
    ),
    case(
        "request_is_primary_skipped",
        has_request_client=True,
        request_is_primary=True,
        primary_probe_value=probe(("eof",)),
        request_probe_value=probe(("eof", "eof")),
    ),
    # 9-11. Both pools, all three dead/healthy combinations (:74-80).
    case(
        "both_dead",
        has_request_client=True,
        primary_probe_value=probe(("eof",)),
        request_probe_value=probe(("error",)),
    ),
    case(
        "primary_dead_request_healthy",
        has_request_client=True,
        primary_probe_value=probe(("eof",)),
        request_probe_value=probe(("data",)),
    ),
    case(
        "primary_healthy_request_dead",
        has_request_client=True,
        primary_probe_value=probe(("data",)),
        request_probe_value=probe(("eof",)),
    ),
    # 12-14. Best-effort probe failures (:60-70).
    case(
        "primary_probe_raises_request_dead",
        has_request_client=True,
        primary_probe_value=probe(raised=True),
        request_probe_value=probe(("eof",)),
    ),
    case(
        "both_probes_raise",
        has_request_client=True,
        primary_probe_value=probe(raised=True),
        request_probe_value=probe(raised=True),
    ),
    case("primary_probe_raises_only", primary_probe_value=probe(raised=True)),
    # 15. Empty pool yields no dead client (:31, :71-72).
    case("empty_pool", primary_probe_value=probe(())),
    # 16-18. Cleanup hooks that raise do not stop the sweep (:82-92).
    case(
        "cleanup_primary_raises",
        primary_probe_value=probe(("eof",)),
        primary_cleanup_raises=True,
    ),
    case(
        "cleanup_request_raises",
        has_request_client=True,
        request_probe_value=probe(("eof",)),
        request_cleanup_raises=True,
    ),
    case(
        "cleanup_both_raise",
        has_request_client=True,
        primary_probe_value=probe(("eof",)),
        request_probe_value=probe(("eof",)),
        primary_cleanup_raises=True,
        request_cleanup_raises=True,
    ),
    # 19-20. Probe failure and cleanup failure in the same sweep.
    case(
        "probe_raise_and_cleanup_raise",
        has_request_client=True,
        primary_probe_value=probe(raised=True),
        request_probe_value=probe(("eof",)),
        request_cleanup_raises=True,
    ),
    case(
        "request_probe_raises_primary_dead",
        has_request_client=True,
        primary_probe_value=probe(("eof",)),
        request_probe_value=probe(raised=True),
    ),
    # 21-22. Multiple dead sockets per pool and every decision at once.
    case(
        "primary_multi_dead_multi_request",
        has_request_client=True,
        primary_probe_value=probe(("eof", "eof")),
        request_probe_value=probe(("error", "eof")),
    ),
    case(
        "combined_probe_raise_cap_and_cleanup",
        has_request_client=True,
        primary_probe_value=probe(("error", "data", "eof")),
        request_probe_value=probe(raised=True),
        primary_cleanup_raises=True,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    payload = {
        "socket_matrix": [_expected_socket(outcome) for outcome in SOCKET_OUTCOMES],
        "count_matrix": [_expected_count(sockets) for sockets in COUNT_CASES],
        "cases": cases,
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
