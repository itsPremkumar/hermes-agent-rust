"""Record deterministic session-lifecycle **pure decisions** from the pinned Python.

The plan names ``agent/runtime_session_lifecycle.py`` as the source. The real pure
decisions are split across a few modules, all mirrored below over injected facts:

* ``agent/runtime_session_lifecycle.py`` — ``end_session`` (the session-end stamp),
  ``_title_result`` (fail closed on ``result['error']``), and the ``set_auto_title`` /
  ``set_session_title_source`` source validation (``derived``/``llm`` vs
  ``user``/``derived``/``llm``). These are the pure state-transition verdicts of the
  named module; the ``_apply`` calls themselves are side effects and are not ported.
* ``gateway/run_agent_cache.py`` — ``_evict_cached_agent`` (the release-path verdict:
  pending sentinel / mid-turn defer / plain soft release / commit-then-release at a
  boundary), ``_commit_memory_before_soft_evict`` (memory-flush eligibility), and
  ``_run_release_in_profile_scope`` (whether a release must enter the OWNING profile's
  scope — the caller binds it, the agent never derives its home from ``os.environ``).
* ``gateway/agent_cache_pressure.py::transcript_persistence_caught_up`` — the
  ``_last_flushed_db_idx >= len(_session_messages)`` persistence guard on eviction.

Every decision mirror below follows the cited source lines verbatim; every external
fact is supplied by the case's ``input``. No clock, env var, DB, file, socket, thread
or network read. Run with the pinned test python:

    <test python> migration/gen_session_lifecycle_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]

OUT = _REPO / "migration" / "fixtures" / "session_lifecycle.json"

_VERDICTS = ("end", "soft_release", "commit_release", "defer", "skip")
_SCOPE_BINDINGS = ("enter_owner", "keep_current")
_KINDS = ("verdict", "flush", "scope", "persistence", "title_source", "title_result")


def _lifecycle_verdict(f: dict) -> str:
    """`end_session` stamp plus `_evict_cached_agent` (run_agent_cache.py:873-886).

    An explicit session end wins outright; a pending sentinel or a missing agent is a
    no-op; a mid-turn agent is deferred only when `release_after_turn` has a state to
    register it in; a boundary evict commits on_session_end memory before releasing.
    """
    if f["ending"]:
        return "end"
    if not f["has_agent"] or f["pending_sentinel"]:
        return "skip"
    if f["mid_turn"]:
        if f["release_after_turn"] and f["has_session_state"]:
            return "defer"
        return "skip"
    if f["commit_memory"]:
        return "commit_release"
    return "soft_release"


def _memory_flush_allowed(f: dict) -> bool:
    """`_commit_memory_before_soft_evict` guard (run_agent_cache.py:945-953).

    The agent must expose `commit_memory_session`; a MemoryProvider is enough on its
    own, but the context engine only ends a session at a real boundary.
    """
    if not f["has_agent"] or not f["can_commit_memory"]:
        return False
    has_provider = f["has_memory_provider"]
    has_engine = f["boundary"] and f["has_context_engine"]
    return bool(has_provider or has_engine)


def _release_scope_for(f: dict) -> str:
    """`_run_release_in_profile_scope` (run_agent_cache.py:920-942).

    Multiplexing off → nullcontext (keep the caller's scope). Under multiplex, an
    unbound thread scope or a request turn under a DIFFERENT profile's home must
    enter the owning profile's scope. The owner home is injected as already resolved
    (`current_home_matches_owner`); this helper never reads `os.environ` or a store.
    """
    if not f["multiplex_active"]:
        return "keep_current"
    if not f["current_scope_bound"]:
        return "enter_owner"
    if f["session_key_present"] and not f["current_home_matches_owner"]:
        return "enter_owner"
    return "keep_current"


def _transcript_caught_up(f: dict) -> bool:
    """`transcript_persistence_caught_up` (agent_cache_pressure.py:198-207).

    A skipped eviction costs memory, a wrong one costs the conversation, so unknown
    shapes (no list, non-int index) are NOT caught up. Bools are not ints here.
    """
    flushed = f["flushed_db_idx"]
    is_int = isinstance(flushed, int) and not isinstance(flushed, bool)
    return f["messages_is_list"] and is_int and flushed >= f["message_count"]


def _title_source_valid(f: dict) -> bool:
    """`set_auto_title` / `set_session_title_source` (runtime_session_lifecycle.py:25-45).

    Automatic titles accept only ``derived``/``llm``; an explicit title source also
    accepts ``user``. Anything else raises ValueError in Python (fail closed).
    """
    allowed = ("derived", "llm") if f["automatic"] else ("user", "derived", "llm")
    return f["source"] in allowed


def _title_result_ok(f: dict) -> bool:
    """`RuntimeSessionLifecycleMixin._title_result` (runtime_session_lifecycle.py:31-35)."""
    return not f["error"]


def _facts(**overrides) -> dict:
    """A complete injected-fact bundle; cases override only what they exercise."""
    base = {
        # release-path verdict
        "ending": False,
        "has_agent": True,
        "pending_sentinel": False,
        "mid_turn": False,
        "release_after_turn": False,
        "has_session_state": True,
        "commit_memory": False,
        # memory-flush eligibility
        "can_commit_memory": True,
        "has_memory_provider": True,
        "has_context_engine": True,
        "boundary": False,
        # profile scope binding
        "multiplex_active": True,
        "current_scope_bound": True,
        "session_key_present": True,
        "current_home_matches_owner": True,
        # transcript persistence
        "messages_is_list": True,
        "flushed_db_idx": 8,
        "message_count": 8,
        # title lifecycle (runtime_session_lifecycle.py)
        "source": "derived",
        "automatic": True,
        "error": False,
    }
    base.update(overrides)
    return base


_RECOMPUTE = {
    "verdict": _lifecycle_verdict,
    "flush": _memory_flush_allowed,
    "scope": _release_scope_for,
    "persistence": _transcript_caught_up,
    "title_source": _title_source_valid,
    "title_result": _title_result_ok,
}


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict, expected) -> None:
        cases.append(
            {
                "kind": kind,
                "name": name,
                "input": facts,
                "expected": _RECOMPUTE[kind](facts),
            }
        )

    # ── release-path verdict (8) ────────────────────────────────────────────────
    add("verdict", "end_session_stamps_end", _facts(ending=True), "end")
    add("verdict", "evict_no_agent", _facts(has_agent=False), "skip")
    add("verdict", "evict_pending_sentinel", _facts(pending_sentinel=True), "skip")
    add("verdict", "evict_mid_turn_no_defer", _facts(mid_turn=True), "skip")
    add(
        "verdict",
        "evict_mid_turn_defer",
        _facts(mid_turn=True, release_after_turn=True),
        "defer",
    )
    add(
        "verdict",
        "evict_mid_turn_defer_no_state",
        _facts(mid_turn=True, release_after_turn=True, has_session_state=False),
        "skip",
    )
    add("verdict", "evict_plain_soft_release", _facts(), "soft_release")
    add("verdict", "evict_boundary_commit_release", _facts(commit_memory=True), "commit_release")

    # ── memory-flush eligibility (5) ───────────────────────────────────────────
    add("flush", "flush_no_agent", _facts(has_agent=False), False)
    add("flush", "flush_no_commit_method", _facts(can_commit_memory=False), False)
    add("flush", "flush_provider_only", _facts(), True)
    add("flush", "flush_engine_only_non_boundary", _facts(has_memory_provider=False), False)
    add(
        "flush",
        "flush_engine_on_boundary",
        _facts(has_memory_provider=False, boundary=True),
        True,
    )

    # ── profile scope binding (5) ──────────────────────────────────────────────
    add("scope", "scope_single_profile", _facts(multiplex_active=False), "keep_current")
    add("scope", "scope_multiplex_bound_owner", _facts(), "keep_current")
    add("scope", "scope_multiplex_unbound_thread", _facts(current_scope_bound=False), "enter_owner")
    add(
        "scope",
        "scope_multiplex_foreign_home",
        _facts(current_home_matches_owner=False),
        "enter_owner",
    )
    add(
        "scope",
        "scope_multiplex_no_key_foreign_home",
        _facts(current_home_matches_owner=False, session_key_present=False),
        "keep_current",
    )

    # ── transcript persistence (3) ─────────────────────────────────────────────
    add("persistence", "persistence_caught_up", _facts(), True)
    add("persistence", "persistence_lagging", _facts(flushed_db_idx=7), False)
    add("persistence", "persistence_unknown_shape", _facts(flushed_db_idx=None), False)

    # ── title lifecycle (4) ────────────────────────────────────────────────────
    add("title_source", "title_auto_derived", _facts(source="derived"), True)
    add("title_source", "title_auto_user_rejected", _facts(source="user"), False)
    add("title_result", "title_result_ok", _facts(error=False), True)
    add("title_result", "title_result_error", _facts(error=True), False)

    return cases


def _build() -> dict:
    return {
        "schema": {
            "verdicts": list(_VERDICTS),
            "scope_bindings": list(_SCOPE_BINDINGS),
            "kinds": list(_KINDS),
            "note": (
                "All facts injected (release path, memory/flush capability, owning "
                "profile scope, transcript persistence, title source/result). Pure "
                "mirrors of the pinned Python; no clock/env/DB/fs/thread/LLM read."
            ),
        },
        "cases": _cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
