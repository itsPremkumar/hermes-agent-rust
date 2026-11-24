"""Record the F8 runtime-session-store pure contract from the pinned Python.

This is a **read-only** generator: it imports the real helpers from
``agent.runtime_session_store`` and drives them with injected facts only. Every
side effect is replaced by an injected stand-in via ``unittest.mock.patch``:

* ``_worker_process`` -> an injected process flag (no real registration);
* ``messages`` / ``annotations`` -> injected JSON rows (no store, no RPC, no
  filesystem, and copies are used so the real in-place mutation is observed
  without touching caller data);
* ``sys._getframe`` -> an injected ``f_back`` chain of plain frame stand-ins
  (no interpreter stack inspection);
* ``asyncio.get_running_loop`` -> an injected success/`RuntimeError`;
* ``ThreadPoolExecutor`` -> a synchronous fake pool that records submissions
  (no real thread, no context mutation beyond the real ``copy_context``).

Expected values are verdict names, booleans, message rows and a rendered
caller-summary string — never a secret, a real path, a clock value or network
state. The Rust port is ``rust/hermes_backend/src/runtime_session_store.rs``;
its replay is ``rust/hermes_backend/tests/runtime_session_store_parity.rs``; the
freshness guard is ``migration/test_runtime_session_store_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_runtime_session_store_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.runtime_session_store as st  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "runtime_session_store.json"

_REAL_HELPERS = (
    "is_worker_process",
    "apply_row_annotations",
    "_caller_summary",
    "call_off_event_loop",
)


# --- injected stand-ins -----------------------------------------------------

class _Frame:
    """A plain stand-in for one Python frame on the injected `f_back` chain."""

    def __init__(self, module: str | None, function: str, line: int, back: _Frame | None):
        self.f_globals = {} if module is None else {"__name__": module}
        self.f_code = SimpleNamespace(co_name=function)
        self.f_lineno = line
        self.f_back = back


def _frame_chain(specs: list[dict[str, Any]]) -> _Frame | None:
    """Link head-first frame specs into the chain `_getframe(2)` would return."""
    frame: _Frame | None = None
    for spec in reversed(specs):
        frame = _Frame(spec.get("module"), spec["function"], spec["line"], frame)
    return frame


class _Future:
    def __init__(self, value: Any):
        self._value = value

    def result(self) -> Any:
        return self._value


class _FakePool:
    """Synchronous stand-in for the one-worker off-loop executor."""

    submits: list[tuple[Any, tuple[Any, ...], dict[str, Any]]] = []

    def __init__(self, *, max_workers: int, thread_name_prefix: str):
        assert max_workers == 1
        assert thread_name_prefix == "worker-persist-off-loop"

    def __enter__(self) -> _FakePool:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> bool:
        return False

    def submit(self, runner: Any, fn: Any, *args: Any, **kwargs: Any) -> _Future:
        self.submits.append((runner, args, kwargs))
        return _Future(runner(fn, *args, **kwargs))


def _ping(value: str, *, suffix: str = "") -> str:
    return value + suffix


# --- case builders (each expected value comes from the REAL helper) ----------

def _case(case_id: str, kind: str, expected: dict[str, Any], **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "worker_process": False,
        "messages": [],
        "annotations": [],
        "event_loop_running": False,
        "caller_frames": [],
        "caller_limit": 8,
    }
    facts.update(overrides)
    return {"id": case_id, "kind": kind, "facts": facts, "expected": expected}


def _worker_case(case_id: str, value: bool) -> dict[str, Any]:
    with patch.object(st, "_worker_process", value):
        observed = st.is_worker_process()
    return _case(case_id, "is_worker_process", {"value": observed}, worker_process=value)


def _annotations_case(
    case_id: str, messages: list[dict[str, Any]], annotations: list[dict[str, Any]]
) -> dict[str, Any]:
    # Copies: the real helper mutates rows in place; the recorded inputs stay pristine.
    observed = [dict(row) for row in messages]
    try:
        st.apply_row_annotations(observed, [dict(row) for row in annotations])
    except ValueError:
        # Python 3.10+ `zip(strict=True)` rejects unequal lengths; Rust reports a verdict.
        expected = {"verdict": "annotation_length_mismatch"}
    else:
        expected = {"verdict": "annotations_applied", "messages": observed}
    return _case(
        case_id,
        "apply_row_annotations",
        expected,
        messages=messages,
        annotations=annotations,
    )


def _summary_case(
    case_id: str, frames: list[dict[str, Any]], limit: int | None = None
) -> dict[str, Any]:
    head = _frame_chain(frames)

    class _FakeSys:
        @staticmethod
        def _getframe(depth: int) -> _Frame | None:
            assert depth == 2
            return head

    with patch.object(st, "sys", _FakeSys):
        observed = st._caller_summary() if limit is None else st._caller_summary(limit=limit)
    return _case(
        case_id,
        "caller_summary",
        {"summary": observed},
        caller_frames=frames,
        caller_limit=8 if limit is None else limit,
    )


def _off_loop_case(case_id: str, running: bool) -> dict[str, Any]:
    _FakePool.submits = []

    def _loop_probe() -> Any:
        if running:
            return object()  # a running loop is truthy; its identity is not used
        raise RuntimeError("no running event loop")

    with (
        patch.object(st, "asyncio", SimpleNamespace(get_running_loop=_loop_probe)),
        patch.object(st, "ThreadPoolExecutor", _FakePool),
    ):
        result = st.call_off_event_loop(_ping, "ping", suffix="!")
    assert result == "ping!", result
    verdict = "hop_to_thread" if _FakePool.submits else "call_inline"
    if running:
        assert len(_FakePool.submits) == 1
    else:
        assert not _FakePool.submits
    return _case(
        case_id,
        "call_off_event_loop",
        {"verdict": verdict},
        event_loop_running=running,
    )


# --- the 23 deterministic cases ---------------------------------------------

def build_cases() -> list[dict[str, Any]]:
    return [
        _worker_case("worker_owner_process", False),
        _worker_case("worker_registered_process", True),
        _annotations_case("annotations_no_rows", [], []),
        _annotations_case(
            "annotations_set_new_key",
            [{"role": "user", "content": "hello"}],
            [{"reasoning": "compacted"}],
        ),
        _annotations_case(
            "annotations_replace_in_place",
            [{"role": "user", "content": "hello"}],
            [{"role": "assistant"}],
        ),
        _annotations_case(
            "annotations_null_pops_key",
            [{"role": "assistant", "reasoning": "old", "content": "x"}],
            [{"reasoning": None}],
        ),
        _annotations_case(
            "annotations_null_missing_key_is_noop",
            [{"role": "user"}],
            [{"absent": None}],
        ),
        _annotations_case(
            "annotations_mixed_stamps",
            [{"role": "assistant", "reasoning": "stale", "usage": {"n": 1}, "keep": "yes"}],
            [{"reasoning": "fresh", "usage": None, "added": 7}],
        ),
        _annotations_case(
            "annotations_nested_value",
            [{"role": "tool", "parts": [1, {"k": "v"}]}],
            [{"parts": {"deep": [True, False]}}],
        ),
        _annotations_case(
            "annotations_unicode_keys_and_values",
            [{"role": "user", "内容": "旧"}],
            [{"内容": "新", "résumé": "✓"}],
        ),
        _annotations_case(
            "annotations_three_rows",
            [
                {"role": "user", "tag": "a"},
                {"role": "assistant", "tag": "b"},
                {"role": "tool", "tag": "c"},
            ],
            [{"tag": None}, {"tag": "B"}, {"extra": [1, 2]}],
        ),
        _annotations_case(
            "annotations_mismatch_second_longer",
            [{"role": "user"}],
            [{"a": 1}, {"b": 2}],
        ),
        _annotations_case(
            "annotations_mismatch_first_longer",
            [{"role": "user"}, {"role": "assistant"}],
            [{"a": 1}],
        ),
        _summary_case("summary_no_frames", []),
        _summary_case(
            "summary_single_external_frame",
            [{"module": "gateway.relay", "function": "dispatch", "line": 17}],
        ),
        _summary_case(
            "summary_skips_store_frames",
            [
                {"module": "agent.runtime_session_store", "function": "_save", "line": 301},
                {"module": "agent.runtime_session_compression", "function": "append", "line": 44},
                {"module": "tools.delegate", "function": "run", "line": 9},
            ],
        ),
        _summary_case(
            "summary_limit_counts_only_rendered_frames",
            [
                {"module": "agent.runtime_session_lifecycle", "function": "end", "line": 1},
                {"module": "one", "function": "f", "line": 2},
                {"module": "agent.runtime_session_store", "function": "_apply", "line": 3},
                {"module": "two", "function": "g", "line": 4},
                {"module": "three", "function": "h", "line": 5},
            ],
            limit=2,
        ),
        _summary_case(
            "summary_missing_module_is_question_mark",
            [{"module": None, "function": "unknown", "line": 42}],
        ),
        _summary_case(
            "summary_default_limit_eight",
            [{"module": f"pkg.m{i}", "function": f"f{i}", "line": i} for i in range(10)],
        ),
        _summary_case(
            "summary_all_store_frames",
            [
                {"module": "agent.runtime_session_store", "function": "retry_pending", "line": 333},
                {"module": "agent.runtime_session_store", "function": "_apply", "line": 315},
            ],
        ),
        _summary_case(
            "summary_zero_limit",
            [{"module": "pkg", "function": "f", "line": 1}],
            limit=0,
        ),
        _off_loop_case("off_loop_no_running_loop", False),
        _off_loop_case("off_loop_running_loop", True),
    ]


def _verify_python_contract() -> None:
    """Pin the four real helpers; drift fails generation."""
    for name in _REAL_HELPERS:
        assert callable(getattr(st, name)), f"missing real helper: {name}"


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-runtime-session-store-v1",
        "partial": (
            "pure decisions only: worker flag, message/annotation rows, stack frames "
            "and the loop probe are injected facts; no fs, db, env, clock, network, "
            "thread pool or secret values"
        ),
        "source": (
            "agent.runtime_session_store::is_worker_process + apply_row_annotations "
            "+ _caller_summary + call_off_event_loop(decision core)"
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
