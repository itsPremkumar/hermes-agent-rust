"""Record deterministic pure session-lineage adoption decisions from pinned Python.

Regenerate with:
  python migration/gen_lineage_adoption_fixtures.py

Writes migration/fixtures/lineage_adoption.json. The Rust port in
`hermes_backend::lineage_adoption` replays these byte-for-byte in
`rust/hermes_backend/tests/lineage_adoption_parity.rs`.

Source of truth (all pure over injected facts; no clock, FS, env, DB or network reads):
  - lineage_adoption._result_dict — the ``import_sessions`` dict; the id lists
    appear only on success.
  - lineage_adoption._import_entry — ``{**session.as_dict(), "messages": [wire rows]}``.
  - lineage_adoption.adopt_session_lineage — the adoption/eligibility decisions:
    ``adopted = ok and (imported + skipped) == len(segments)``, the export-time
    divergence guard ``donor_count > local_count`` for already-present segments,
    and ``donor_retired = adopted and retire_donor and not donor_ahead and
    all(_retire_donor_segment(...))``.
  - lineage_adoption._retire_donor_segment — refuses a retire when
    ``donor_now > local_now`` or on exception (equal-count divergence is accepted).

The real ``adopt_session_lineage`` and its helpers are EXECUTED here against
minimal fake stores: every store read returns an injected count, and the donor's
``sessions.end`` can be made to raise. Nothing touches a real store. The Rust
side receives only the injected numbers, so it never opens a DB or reads state.

The ``not found`` early return has a different dict shape (an ``error`` key);
``_normalize`` folds both shapes into the single verdict shape Rust returns.
"""

from __future__ import annotations

import inspect
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import lineage_adoption as la  # noqa: E402
from persistence.housekeeping.maintenance import ImportResult  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "lineage_adoption.json"
SESSION_ID = "20260102_030405_a1b2c3"


def _wire(row: dict[str, Any]) -> Any:
    """A fake exported message whose ``as_wire_row`` returns the injected dict."""
    return SimpleNamespace(as_wire_row=lambda: row)


def _local_messages(reads: dict[str, list[int]]) -> Any:
    """Successive ``read_transcript`` lengths per segment: [export-time, retire-time]."""

    state = {sid: list(values) for sid, values in reads.items()}

    class Messages:
        def read_transcript(self, sid, row):
            values = state.get(sid, [0])
            count = values.pop(0) if len(values) > 1 else values[0]
            return [None] * count

    return Messages()


def _donor_messages(counts: dict[str, int]) -> Any:
    class Messages:
        def read_transcript(self, sid, row):
            return [None] * counts.get(sid, 0)

    return Messages()


def _store(present: dict[str, Any], reads: dict[str, list[int]], import_result: ImportResult) -> Any:
    class Sessions:
        def get(self, sid):
            return present.get(sid)

    return SimpleNamespace(
        sessions=Sessions(),
        messages=_local_messages(reads),
        maintenance=SimpleNamespace(import_sessions=lambda entries: import_result),
    )


def _donor(payload: Any, counts: dict[str, int], end_raises: tuple[str, ...]) -> Any:
    class Sessions:
        def reopen(self, sid):
            pass

        def end(self, sid, reason):
            assert reason == la.END_REASON_ADOPTED, reason
            if sid in end_raises:
                raise RuntimeError("stamp failed")

        def set_archived(self, sid, flag, notify):
            pass

    return SimpleNamespace(
        sessions=Sessions(),
        messages=_donor_messages(counts),
        maintenance=SimpleNamespace(
            export_session_lineage=lambda sid, include_inactive=False: payload
        ),
    )


def _normalize(result: dict[str, Any]) -> dict[str, Any]:
    """Fold the two Python return shapes into the single Rust verdict shape."""
    if "error" in result:
        return {
            "ok": result["ok"],
            "imported": 0,
            "skipped": 0,
            "detached": 0,
            "imported_ids": None,
            "skipped_ids": None,
            "errors": [],
            "adopted": result["adopted"],
            "donor_retired": result["donor_retired"],
            "error": result["error"],
        }
    return {
        "ok": result["ok"],
        "imported": result["imported"],
        "skipped": result["skipped"],
        "detached": result["detached"],
        "imported_ids": result.get("imported_ids"),
        "skipped_ids": result.get("skipped_ids"),
        "errors": result["errors"],
        "adopted": result["adopted"],
        "donor_retired": result["donor_retired"],
        "error": None,
    }


def _result(
    *,
    ok: bool,
    imported: int,
    skipped: int,
    detached: int = 0,
    imported_ids: tuple[str, ...] = (),
    skipped_ids: tuple[str, ...] = (),
    errors: tuple[str, ...] = (),
) -> ImportResult:
    return ImportResult(
        ok=ok,
        imported=imported,
        skipped=skipped,
        detached=detached,
        imported_ids=imported_ids,
        skipped_ids=skipped_ids,
        errors=errors,
    )


def _result_case(id: str, result: ImportResult) -> dict[str, Any]:
    expected = la._result_dict(result)
    return {
        "id": id,
        "result": {
            "ok": result.ok,
            "imported": result.imported,
            "skipped": result.skipped,
            "detached": result.detached,
            "imported_ids": list(result.imported_ids),
            "skipped_ids": list(result.skipped_ids),
            "errors": list(result.errors),
        },
        "expected": {
            "ok": expected["ok"],
            "imported": expected["imported"],
            "skipped": expected["skipped"],
            "detached": expected["detached"],
            "imported_ids": expected.get("imported_ids"),
            "skipped_ids": expected.get("skipped_ids"),
            "errors": expected["errors"],
        },
    }


def result_cases() -> list[dict[str, Any]]:
    return [
        _result_case(
            "clean_success",
            _result(ok=True, imported=3, skipped=0, detached=1,
                    imported_ids=("a1", "b2", "c3"), skipped_ids=(), errors=()),
        ),
        _result_case(
            "idempotent_all_skipped",
            _result(ok=True, imported=0, skipped=2,
                    imported_ids=(), skipped_ids=("a1", "b2")),
        ),
        _result_case(
            "refused_hides_id_lists",
            _result(ok=False, imported=1, skipped=0, detached=0,
                    imported_ids=("a1",), skipped_ids=("b2",), errors=("bad payload",)),
        ),
        _result_case(
            "detached_only",
            _result(ok=True, imported=1, skipped=1, detached=2,
                    imported_ids=("a1",), skipped_ids=("b2",)),
        ),
        _result_case(
            "refused_with_errors",
            _result(ok=False, imported=0, skipped=0,
                    errors=("duplicate id", "message limit")),
        ),
    ]


def _import_entry_case(id: str, session: dict[str, Any], rows: list[dict[str, Any]]) -> dict[str, Any]:
    segment = SimpleNamespace(
        session=SimpleNamespace(as_dict=lambda: session),
        messages=[_wire(row) for row in rows],
    )
    expected = la._import_entry(segment)
    return {"id": id, "session": session, "messages": rows, "expected": expected}


def import_entry_cases() -> list[dict[str, Any]]:
    return [
        _import_entry_case(
            "attaches_wire_rows",
            {"id": "a1", "source": "import", "archived": 0},
            [{"role": "user", "text": "hi"}, {"role": "assistant", "text": "hello"}],
        ),
        _import_entry_case(
            "empty_messages",
            {"id": "b2", "source": "tui"},
            [],
        ),
        _import_entry_case(
            "overwrites_existing_messages_key",
            {"id": "c3", "messages": "stale"},
            [{"role": "user", "text": "fresh"}],
        ),
    ]


def _verdict_case(
    id: str,
    *,
    segments: list[dict[str, Any]],
    import_result: ImportResult,
    retire_donor: bool = True,
    donor_found: bool = True,
    end_raises: tuple[str, ...] = (),
    session_id: str = SESSION_ID,
) -> dict[str, Any]:
    """Drive the real adopt_session_lineage with injected store facts."""
    payload = SimpleNamespace(
        segments=tuple(
            SimpleNamespace(
                session=SimpleNamespace(
                    id=spec["id"],
                    as_dict=lambda sid=spec["id"]: {"id": sid, "source": "import"},
                ),
                messages=[_wire(m) for m in spec["messages"]],
            )
            for spec in segments
        )
    ) if donor_found else None
    present = {spec["id"]: object() for spec in segments if spec["present"]}
    reads = {
        spec["id"]: [spec["local_export"], spec["local_retire"]]
        for spec in segments
    }
    donor_counts = {spec["id"]: spec["donor_retire"] for spec in segments}

    store = _store(present, reads, import_result)
    donor = _donor(payload, donor_counts, end_raises)
    actual = la.adopt_session_lineage(store, donor, session_id, retire_donor=retire_donor)

    facts = {
        "session_id": session_id,
        "donor_found": donor_found,
        "import_ok": import_result.ok,
        "imported": import_result.imported,
        "skipped": import_result.skipped,
        "detached": import_result.detached,
        "imported_ids": list(import_result.imported_ids),
        "skipped_ids": list(import_result.skipped_ids),
        "errors": list(import_result.errors),
        "retire_donor": retire_donor,
        "segments": [
            {
                "id": spec["id"],
                "present_locally": spec["present"],
                "donor_export_count": len(spec["messages"]),
                "local_export_count": spec["local_export"],
                "retire_donor_now": spec["donor_retire"],
                "retire_local_now": spec["local_retire"],
                "retire_raises": spec["id"] in end_raises,
            }
            for spec in segments
        ],
    }
    return {"id": id, "facts": facts, "expected": _normalize(actual)}


def verdict_cases() -> list[dict[str, Any]]:
    def seg(id, msgs, present=False, local_export=0, local_retire=0, donor_retire=0):
        # An absent (freshly imported) segment is NOT read at export time, so its
        # first and only read happens at retire time; collapse the two counts.
        if not present and local_export == 0:
            local_export = local_retire
        return {
            "id": id, "messages": msgs, "present": present,
            "local_export": local_export, "local_retire": local_retire,
            "donor_retire": donor_retire,
        }

    rows = lambda n: [{"role": "user", "text": f"m{i}"} for i in range(n)]
    return [
        _verdict_case(
            "not_found", segments=[], donor_found=False,
            import_result=_result(ok=True, imported=0, skipped=0),
        ),
        _verdict_case(
            "clean_full_adoption_retires_donor",
            segments=[seg("a1", rows(1), local_retire=1, donor_retire=1),
                      seg("b2", rows(2), local_retire=2, donor_retire=2),
                      seg("c3", rows(3), local_retire=3, donor_retire=3)],
            import_result=_result(ok=True, imported=3, skipped=0,
                                  imported_ids=("a1", "b2", "c3")),
        ),
        _verdict_case(
            "idempotent_all_skipped",
            segments=[seg("a1", rows(2), present=True, local_export=2, local_retire=2, donor_retire=2),
                      seg("b2", rows(1), present=True, local_export=1, local_retire=1, donor_retire=1)],
            import_result=_result(ok=True, imported=0, skipped=2, skipped_ids=("a1", "b2")),
        ),
        _verdict_case(
            "partial_import_not_adopted",
            segments=[seg("a1", rows(1), donor_retire=1), seg("b2", rows(1), donor_retire=1)],
            import_result=_result(ok=True, imported=1, skipped=0, imported_ids=("a1",)),
        ),
        _verdict_case(
            "import_failure_blocks_adoption",
            segments=[seg("a1", rows(1)), seg("b2", rows(1))],
            import_result=_result(ok=False, imported=1, skipped=1, errors=("bad payload",)),
        ),
        _verdict_case(
            "export_time_donor_ahead_blocks_retire",
            segments=[seg("a1", rows(5), present=True, local_export=3, local_retire=5, donor_retire=5)],
            import_result=_result(ok=True, imported=0, skipped=1, skipped_ids=("a1",)),
        ),
        _verdict_case(
            "retire_donor_false_keeps_donor",
            segments=[seg("a1", rows(2), donor_retire=2)],
            retire_donor=False,
            import_result=_result(ok=True, imported=1, skipped=0, imported_ids=("a1",)),
        ),
        _verdict_case(
            "retire_time_donor_growth_blocks_retire",
            segments=[seg("a1", rows(2), local_retire=2, donor_retire=5)],
            import_result=_result(ok=True, imported=1, skipped=0, imported_ids=("a1",)),
        ),
        _verdict_case(
            "retire_exception_blocks_retire",
            segments=[seg("a1", rows(1), local_retire=1, donor_retire=1),
                      seg("b2", rows(1), local_retire=1, donor_retire=1)],
            end_raises=("b2",),
            import_result=_result(ok=True, imported=2, skipped=0, imported_ids=("a1", "b2")),
        ),
        _verdict_case(
            "detached_rows_do_not_change_adoption",
            segments=[seg("a1", rows(1), local_retire=1, donor_retire=1),
                      seg("b2", rows(1), local_retire=1, donor_retire=1)],
            import_result=_result(ok=True, imported=1, skipped=1, detached=2,
                                  imported_ids=("a1",), skipped_ids=("b2",)),
        ),
        _verdict_case(
            "equal_count_divergence_is_accepted",
            segments=[seg("a1", rows(4), present=True, local_export=4, local_retire=4, donor_retire=4)],
            import_result=_result(ok=True, imported=0, skipped=1, skipped_ids=("a1",)),
        ),
        _verdict_case(
            "absent_segment_ahead_is_ignored",
            segments=[seg("a1", rows(10), present=False, local_export=0, local_retire=10, donor_retire=10),
                      seg("b2", rows(1), present=True, local_export=1, local_retire=1, donor_retire=1)],
            import_result=_result(ok=True, imported=1, skipped=1,
                                  imported_ids=("a1",), skipped_ids=("b2",)),
        ),
    ]


def collect() -> dict[str, Any]:
    return {
        "scope_notes": (
            "pure session-lineage adoption/eligibility decisions over injected facts; "
            "no clock, FS, env, DB, network or threads. Expected values are produced by "
            "the real pinned lineage_adoption helpers driven with fake stores."
        ),
        "constants": {
            "end_reason": la.END_REASON_ADOPTED,
            "default_retire_donor": inspect.signature(
                la.adopt_session_lineage
            ).parameters["retire_donor"].default,
        },
        "result_dicts": result_cases(),
        "import_entries": import_entry_cases(),
        "verdicts": verdict_cases(),
    }


def main() -> None:
    data = collect()
    total = sum(len(data[key]) for key in ("result_dicts", "import_entries", "verdicts"))
    assert 15 <= total <= 25, total
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(data, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
