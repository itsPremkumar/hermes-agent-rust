"""Record deterministic F8 runtime-session-compression **pure decisions**.

The real module ``agent/runtime_session_compression.py`` has exactly one
module-level function (``_handoff_rows``) and a side-effectful mixin. This
generator drives the *real* code for every expectation:

* ``_handoff_rows`` (the one real pure def) is imported and CALLED verbatim;
* ``get_session``'s readable-id permission gate is driven through a fake
  ``self`` whose ``scope`` / ``_apply`` / ``_session`` are injected stand-ins;
* ``_compression_receipt_journal``'s outbox-scope gate is driven the same way;
* ``set_compression_fallback_streak`` / ``set_compression_ineffective_count`` /
  ``set_compression_recovery_deadline`` supply their numeric-normalization cores;
* ``archive_and_compact`` is driven with a capturing ``_apply`` so the real
  carried / unresolved / CAS field projections are recorded (its real
  ``apply_row_annotations`` import is patched to a no-op).

``HANDOFF_MESSAGE_FIELDS`` is read from the real
``persistence.workers.vocabulary`` and recorded as an injected field list.
No filesystem, environment, clock, network, LLM call or real secret is read;
every input is an opaque fact. The Rust port is
``rust/hermes_backend/src/runtime_session_compression.rs``; its replay is
``rust/hermes_backend/tests/runtime_session_compression_parity.rs``; the
freshness guard is ``migration/test_runtime_session_compression_parity.py``.

Run with the pinned python (PYTHONPATH = repo root):
    <test python> migration/gen_runtime_session_compression_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.runtime_session_compression as rsc  # noqa: E402
import agent.runtime_session_store as rss  # noqa: E402
from persistence.workers.vocabulary import HANDOFF_MESSAGE_FIELDS  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "runtime_session_compression.json"
FIELDS = sorted(HANDOFF_MESSAGE_FIELDS)


class _Mixin(rsc.RuntimeSessionCompressionMixin):
    """The real mixin with all side effects replaced by injected stand-ins."""

    def __init__(self, scope: dict[str, Any], apply_impl: Any) -> None:
        self.scope = scope
        self._apply = apply_impl
        self._session = lambda *_a, **_k: None


def _py(raw: dict[str, Any]) -> Any:
    """Decode a fixture's opaque raw value into a real Python value."""
    kind = raw["kind"]
    if kind in ("int", "float", "bool", "str"):
        return raw["value"]
    if kind == "null":
        return None
    raise AssertionError(f"unexpected raw kind: {kind}")


def _raw(kind: str, value: Any = None) -> dict[str, Any]:
    return {"kind": kind, "value": value}


# --- expectations, all computed by the REAL Python code --------------------

def _session_access_expected(f: dict[str, Any]) -> str:
    seen: list[tuple[str, dict[str, Any]]] = []

    def apply(op: str, payload: dict[str, Any]) -> dict[str, Any]:
        seen.append((op, payload))
        if op == "compression.lineage":
            return {"readable_ids": f["readable_ids"]}
        if op == "compression.context":
            return {"session": {"id": f["requested_session_id"]}}
        raise AssertionError(f"unexpected op: {op}")

    obj = _Mixin({"session_id": f["own_session_id"]}, apply)
    try:
        obj.get_session(f["requested_session_id"])
        return "allowed"
    except rss.WorkerPersistenceError as exc:
        assert str(exc) == "permission_denied", str(exc)
        return "permission_denied"


def _receipt_expected(f: dict[str, Any]) -> dict[str, Any]:
    original = f["candidate_scope_session_id"]
    candidate: dict[str, Any] = {"scope": {"session_id": original, "tenant": "local"}, "tag": "c"}
    result: dict[str, Any] = {}
    if f["assignment_parent"] is not None:
        result["worker_assignment"] = {
            "parent": f["assignment_parent"],
            "session_id": f["assignment_session_id"],
        }
    obj = _Mixin(
        {"session_id": f["own_session_id"]},
        lambda *_a, **_k: (_ for _ in ()).throw(AssertionError("no _apply expected")),
    )
    try:
        out = obj._compression_receipt_journal(candidate, result)
        assigned = out["scope"]["session_id"]
        verdict = "redirected" if assigned != original else "pass_through"
        return {"verdict": verdict, "scope_session_id": assigned}
    except rss.WorkerPersistenceError as exc:
        assert str(exc) == "outbox_scope_mismatch", str(exc)
        return {"verdict": "outbox_scope_mismatch", "scope_session_id": original}


def _numeric_expected(method_name: str, op: str, raw: dict[str, Any]) -> Any:
    captured: dict[str, Any] = {}

    def apply(key: str, payload: dict[str, Any]) -> dict[str, Any]:
        assert key == op, (key, op)
        captured.update(payload)
        return {}

    obj = _Mixin({"session_id": "sess-1"}, apply)
    method = getattr(obj, method_name)
    try:
        method("sess-1", _py(raw))
    except (ValueError, TypeError):
        return None
    return captured["value"]


def _archive_expected(f: dict[str, Any]) -> dict[str, Any]:
    captured: dict[str, Any] = {}

    def apply(op: str, payload: dict[str, Any]) -> dict[str, Any]:
        assert op == "compression.archive", op
        captured.update(payload)
        return {"annotations": [], "value": True}

    obj = _Mixin({"session_id": "parent-1"}, apply)
    with patch.object(rss, "apply_row_annotations", lambda *_a, **_k: None):
        obj.archive_and_compact(
            "parent-1",
            f["compacted"],
            carried_messages=f["carried"],
            unresolved_held=f["unresolved"],
            held_for_cas=f["cas"],
        )
    return {
        "handoff_rows": captured["messages"],
        "carried_rows": captured["carried_messages"],
        "unresolved_rows": captured["unresolved_held"],
        "cas_rows": captured["held_for_cas"],
    }


# --- cases -----------------------------------------------------------------

def _cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def add(kind: str, name: str, facts: dict[str, Any], expected: Any) -> None:
        cases.append({"kind": kind, "name": name, "facts": facts, "expected": expected})

    def sa(name: str, own: str, requested: str, readable: list[str]) -> None:
        f = {
            "own_session_id": own,
            "requested_session_id": requested,
            "readable_ids": readable,
        }
        add("session_access", name, f, _session_access_expected(f))

    def rj(name: str, own: str, candidate: str, parent: Any, assigned: Any) -> None:
        f = {
            "own_session_id": own,
            "candidate_scope_session_id": candidate,
            "assignment_parent": parent,
            "assignment_session_id": assigned,
        }
        add("receipt_journal", name, f, _receipt_expected(f))

    def num(kind: str, name: str, method: str, op: str, raw: dict[str, Any]) -> None:
        add(kind, name, {"raw": raw}, _numeric_expected(method, op, raw))

    # -- _handoff_rows: the one genuinely pure module-level def (4) ----------
    hr_mixed = [
        {
            "role": "user",
            "content": "hi",
            "_db_persisted": True,
            "_micro_compact_marker": "drop",
            "mystery": "x",
        },
        {"role": "assistant", "content": "yo", "tool_calls": []},
    ]
    hr_non_dict = [
        "opaque",
        42,
        None,
        {"content": "c", "_compressed_summary_has_user_turn": True, "junk": 1},
    ]
    hr_stripped = [{"_db_persisted": 1, "_micro_compact_marker": 2}]
    add("handoff_rows", "hr_empty", {"messages": []}, {"rows": rsc._handoff_rows([])})
    add("handoff_rows", "hr_mixed", {"messages": hr_mixed}, {"rows": rsc._handoff_rows(hr_mixed)})
    add(
        "handoff_rows",
        "hr_non_dict_passthrough",
        {"messages": hr_non_dict},
        {"rows": rsc._handoff_rows(hr_non_dict)},
    )
    add(
        "handoff_rows",
        "hr_all_stripped",
        {"messages": hr_stripped},
        {"rows": rsc._handoff_rows(hr_stripped)},
    )

    # -- get_session readable-id gate (4) ------------------------------------
    sa("sa_same_session", "sess-1", "sess-1", [])
    sa("sa_in_readable_ids", "sess-1", "sess-2", ["sess-2", "sess-3"])
    sa("sa_denied", "sess-1", "sess-2", ["sess-3"])
    sa("sa_no_readable_ids", "sess-1", "sess-2", [])

    # -- _compression_receipt_journal outbox-scope gate (4) ------------------
    rj("rj_no_assignment", "parent-1", "cand-1", None, None)
    rj("rj_parent_matches", "parent-1", "parent-1", "parent-1", "child-1")
    rj("rj_parent_mismatch", "parent-1", "parent-1", "parent-2", "child-2")
    rj("rj_empty_parent", "parent-1", "cand-2", "", "child-3")

    # -- set_compression_fallback_streak: max(0, int(x)) (4) -----------------
    num("fallback_streak", "fs_positive_int", "set_compression_fallback_streak",
        "compression.fallback", _raw("int", 5))
    num("fallback_streak", "fs_negative_float", "set_compression_fallback_streak",
        "compression.fallback", _raw("float", -2.9))
    num("fallback_streak", "fs_padded_string", "set_compression_fallback_streak",
        "compression.fallback", _raw("str", " 12 "))
    num("fallback_streak", "fs_invalid_string", "set_compression_fallback_streak",
        "compression.fallback", _raw("str", "oops"))

    # -- set_compression_ineffective_count (3) -------------------------------
    num("ineffective_count", "ic_positive", "set_compression_ineffective_count",
        "compression.ineffective", _raw("int", 3))
    num("ineffective_count", "ic_zero_string", "set_compression_ineffective_count",
        "compression.ineffective", _raw("str", "0"))
    num("ineffective_count", "ic_null", "set_compression_ineffective_count",
        "compression.ineffective", _raw("null"))

    # -- set_compression_recovery_deadline (4) -------------------------------
    num("recovery_deadline", "rd_positive_float", "set_compression_recovery_deadline",
        "compression.recovery", _raw("float", 12.5))
    num("recovery_deadline", "rd_negative", "set_compression_recovery_deadline",
        "compression.recovery", _raw("float", -4.0))
    num("recovery_deadline", "rd_invalid_string", "set_compression_recovery_deadline",
        "compression.recovery", _raw("str", "later"))
    num("recovery_deadline", "rd_none", "set_compression_recovery_deadline",
        "compression.recovery", _raw("null"))

    # -- archive_and_compact field projections (2) ---------------------------
    archive_full = {
        "compacted": [
            {"role": "user", "content": "x", "_db_persisted": True, "drop_me": 1},
            "opaque",
        ],
        "carried": [{"_row_id": "r1", "content": "c", "extra": 2}, 9],
        "unresolved": [{"content": "u", "noise": True}, 7],
        "cas": [
            {"_db_persisted": True, "content": "v", "junk": "drop"},
            "opaque",
        ],
    }
    add("archive_projection", "ap_full", archive_full, _archive_expected(archive_full))
    archive_none = {"compacted": [], "carried": None, "unresolved": None, "cas": None}
    add(
        "archive_projection",
        "ap_none_optionals",
        archive_none,
        _archive_expected(archive_none),
    )

    return cases


def _verify_python_contract() -> None:
    for name in ("_handoff_rows", "RuntimeSessionCompressionMixin"):
        assert hasattr(rsc, name), f"missing real symbol: {name}"
    for name in (
        "get_session",
        "_compression_receipt_journal",
        "set_compression_fallback_streak",
        "set_compression_ineffective_count",
        "set_compression_recovery_deadline",
        "archive_and_compact",
    ):
        assert callable(getattr(rsc.RuntimeSessionCompressionMixin, name)), name
    assert "_compressed_summary_has_user_turn" in HANDOFF_MESSAGE_FIELDS


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    return {
        "schema": "hermes-runtime-session-compression-v1",
        "partial": (
            "pure handoff projection, session-access gate, receipt gate, numeric "
            "normalizers and archive field projections: scope/annotations/lease/"
            "store effects are injected facts; no fs, env, clock, network or secrets"
        ),
        "source": (
            "agent.runtime_session_compression::_handoff_rows + "
            "RuntimeSessionCompressionMixin.{get_session,_compression_receipt_journal,"
            "set_compression_fallback_streak,set_compression_ineffective_count,"
            "set_compression_recovery_deadline,archive_and_compact} + "
            "persistence.workers.vocabulary::HANDOFF_MESSAGE_FIELDS"
        ),
        "handoff_fields": FIELDS,
        "cases": _cases(),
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
