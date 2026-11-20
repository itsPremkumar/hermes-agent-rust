"""Record deterministic kanban tool outputs from the pinned Python for the
native backend parity tests.

Nothing touches a real board, real ``~/.hermes`` or the network: a throwaway
HERMES_HOME is installed before any Hermes import, and the ``_board`` seam is
replaced by an in-memory fake that returns fixed task/run/comment/attachment
rows. The real ``tools/kanban_tools.py`` handlers still run (redaction,
metadata merge, field selection, ``_ok`` / ``_ok_landed`` shapes), so the
recorded strings are genuine Python tool results.

Schemas come from
``model_tools.get_tool_definitions(enabled_toolsets=["kanban"],
skip_tool_search_assembly=True)``; the explicit toolset opt-in is required
because kanban's ``check_fn`` hides the tools under an all/default selection.

Run with the pinned test python:
  <test python> migration/gen_kanban_fixtures.py
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_kan_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME
for _key in (
    "OPENROUTER_API_KEY", "NOUS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY", "GROQ_API_KEY",
    "DEEPSEEK_API_KEY", "MISTRAL_API_KEY", "AUXILIARY_VISION_MODEL",
    "HERMES_KANBAN_TASK", "HERMES_KANBAN_RUN_ID", "HERMES_KANBAN_DB",
    "HERMES_KANBAN_BOARD", "HERMES_TENANT",
):
    os.environ.pop(_key, None)

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402  (triggers tool discovery)
import tools.kanban_tools as kanban_mod  # noqa: E402
from hermes_cli import kanban_db_dispatch as kbd  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "kanban.json"

# The 14 names mirrored in migration/fixtures/backend_catalogs.json toolsets.
# (kanban_schedule is a Python-only 15th tool and is intentionally excluded.)
TOOLS = (
    "kanban_attach", "kanban_attach_url", "kanban_attachments", "kanban_block",
    "kanban_comment", "kanban_complete", "kanban_create", "kanban_heartbeat",
    "kanban_link", "kanban_list", "kanban_request_changes",
    "kanban_request_review", "kanban_show", "kanban_unblock",
)


# ── in-memory board fake ─────────────────────────────────────────────────────

def _task(tid: str, **overrides):
    row = dict(
        id=tid, title=f"Task {tid}", body=f"Body for {tid}", assignee="researcher",
        status="running", tenant=None, priority=0, workspace_kind="scratch",
        workspace_path=None, created_by="worker", created_at="2026-11-20T10:00:00Z",
        started_at="2026-11-20T10:01:00Z", completed_at=None, result=None,
        current_run_id=7, model_override=None, provider_override=None,
        completion_contract=None, last_failure_error=None, project_id=None,
        goal_mode=False, block_kind=None, session_id=None,
    )
    row.update(overrides)
    return SimpleNamespace(**row)


def _run(run_id: int = 7):
    return SimpleNamespace(
        id=run_id, profile="researcher", status="completed", outcome="success",
        summary="done", error=None, metadata={}, started_at="2026-11-20T10:01:00Z",
        ended_at="2026-11-20T10:05:00Z",
    )


def _comment():
    return SimpleNamespace(
        author="worker", body="Keeping this note for the next worker.",
        created_at="2026-11-20T10:02:00Z",
    )


def _event():
    return SimpleNamespace(
        kind="heartbeat", payload={"note": "still working"},
        created_at="2026-11-20T10:03:00Z", run_id=7,
    )


def _attachment():
    return SimpleNamespace(
        id="att-1", filename="report.txt", content_type="text/plain", size=5,
        uploaded_by="agent", stored_path="/tmp/kanban/att-1/report.txt",
        created_at="2026-11-20T10:04:00Z",
    )


class _ArtifactPreservationError(Exception):
    pass


class _LiveClaimError(Exception):
    pass


class _HallucinatedCardsError(Exception):
    pass


class _EmptyCompletionError(Exception):
    pass


_FAKE_KB = SimpleNamespace(
    VALID_BLOCK_KINDS=frozenset({"dependency", "needs_input", "capability", "transient"}),
    KANBAN_ATTACHMENT_MAX_BYTES=25 * 1024 * 1024,
    ArtifactPreservationError=_ArtifactPreservationError,
    LiveClaimError=_LiveClaimError,
    HallucinatedCardsError=_HallucinatedCardsError,
    EmptyCompletionError=_EmptyCompletionError,
    get_task=lambda conn, tid: _task(str(tid)) if str(tid) != "missing" else None,
    parent_ids=lambda conn, tid: [],
    child_ids=lambda conn, tid: ["child-1"] if str(tid) == "parent-1" else [],
    unsatisfied_parents=lambda conn, tid: [],
    list_comments=lambda conn, tid: [_comment()],
    list_events=lambda conn, tid: [_event()],
    list_runs=lambda conn, tid: [_run()],
    build_worker_context=lambda conn, tid: f"WORKER CONTEXT for {tid}",
    latest_run=lambda conn, tid: _run(),
    complete_task=lambda conn, tid, **kw: True,
    block_task=lambda conn, tid, **kw: True,
    schedule_task=lambda conn, tid, **kw: True,
    request_review=lambda conn, tid, **kw: (True, None),
    request_changes=lambda conn, tid, **kw: (True, "researcher"),
    heartbeat_claim=lambda conn, tid, **kw: True,
    add_comment=lambda conn, tid, **kw: 42,
    store_attachment_bytes=lambda conn, tid, *a, **kw: "att-1",
    list_attachments=lambda conn, tid: [_attachment()],
    link_tasks=lambda conn, parent_id, child_id, **kw: str(parent_id) == "gate-1",
    unblock_task=lambda conn, tid: True,
    create_task=lambda conn, **kw: "new-1",
    recompute_ready=lambda conn: 1,
    list_tasks=lambda conn, **kw: [],
)


@contextmanager
def _fake_board(board=None, quiet_close=False):
    yield _FAKE_KB, object()


_PATCHES = (
    patch.object(kanban_mod, "_board", _fake_board),
    patch.object(kanban_mod, "_persisted_identity", lambda: "worker"),
    patch.object(kanban_mod, "_redact", lambda value: str(value)),
    patch.object(kanban_mod, "_redact_metadata", lambda metadata: metadata),
    patch.object(kanban_mod, "_persisted_session_id", lambda sid: None),
    patch.object(kanban_mod, "_maybe_auto_subscribe", lambda conn, tid: False),
    patch.object(kanban_mod, "_goal_gate", lambda *a, **kw: None),
    patch.object(kanban_mod, "_download_url_with_cap",
                 lambda url, max_bytes: (b"hello", "text/plain")),
    patch.object(kbd, "heartbeat_worker", lambda *a, **kw: True),
)


def _invoke(tool: str, args: dict) -> str:
    handler = getattr(kanban_mod, f"_handle_{tool[len('kanban_'):]}")
    from contextlib import ExitStack

    with ExitStack() as stack:
        for p in _PATCHES:
            stack.enter_context(p)
        return handler(args)


def _record(result: str) -> dict:
    """Python result string -> the dict a store seam returns for byte parity."""
    value = json.loads(result)
    if not isinstance(value, dict):
        raise AssertionError(f"non-dict result for {result!r}")
    return value


def _case(name: str, tool: str, args: dict, store_backed: bool = True) -> dict:
    result = _invoke(tool, args)
    return {
        "name": name,
        "tool": tool,
        "args": args,
        "expected": result,
        "store_result": _record(result) if store_backed else None,
    }


def _cases() -> list[dict]:
    cases: list[dict] = []
    cases.append(_case("show_task", "kanban_show", {"task_id": "t-1"}))
    cases.append(_case("show_no_default", "kanban_show", {}))

    cases.append(_case("list_empty", "kanban_list", {}))
    cases.append(_case("list_limit", "kanban_list", {"limit": 5, "status": "running"}))
    cases.append(_case("list_bad_limit", "kanban_list", {"limit": 0}, store_backed=False))

    cases.append(_case("complete_summary", "kanban_complete",
                       {"task_id": "t-1", "summary": "Finished the work"}))
    cases.append(_case("complete_no_evidence", "kanban_complete",
                       {"task_id": "t-1"}, store_backed=False))

    cases.append(_case("block_kind", "kanban_block",
                       {"task_id": "t-1", "reason": "Need a decision", "kind": "needs_input"}))
    cases.append(_case("block_no_reason", "kanban_block",
                       {"task_id": "t-1"}, store_backed=False))

    cases.append(_case("unblock_task", "kanban_unblock", {"task_id": "t-1"}))
    cases.append(_case("unblock_no_id", "kanban_unblock", {}, store_backed=False))

    cases.append(_case("comment_ok", "kanban_comment",
                       {"task_id": "t-1", "body": "A durable note"}))
    cases.append(_case("comment_no_body", "kanban_comment",
                       {"task_id": "t-1"}, store_backed=False))
    cases.append(_case("comment_no_task", "kanban_comment",
                       {"body": "A durable note"}, store_backed=False))

    cases.append(_case("link_ungated", "kanban_link",
                       {"parent_id": "t-1", "child_id": "c-1"}))
    cases.append(_case("link_gated", "kanban_link",
                       {"parent_id": "gate-1", "child_id": "c-1"}))
    cases.append(_case("link_missing", "kanban_link",
                       {"parent_id": "t-1"}, store_backed=False))

    cases.append(_case("attach_ok", "kanban_attach",
                       {"task_id": "t-1", "filename": "report.txt",
                        "content_base64": "aGVsbG8=", "content_type": "text/plain"}))
    cases.append(_case("attach_bad_base64", "kanban_attach",
                       {"task_id": "t-1", "filename": "report.txt",
                        "content_base64": "not base64!!"}, store_backed=False))

    cases.append(_case("attach_url_named", "kanban_attach_url",
                       {"task_id": "t-1", "url": "https://example.com/report.txt",
                        "filename": "report.txt"}))
    cases.append(_case("attach_url_derived", "kanban_attach_url",
                       {"task_id": "t-1", "url": "https://example.com/files/data.csv"}))

    cases.append(_case("attachments_list", "kanban_attachments", {"task_id": "t-1"}))
    cases.append(_case("attachments_no_task", "kanban_attachments", {}, store_backed=False))

    cases.append(_case("heartbeat_note", "kanban_heartbeat",
                       {"task_id": "t-1", "note": "still working"}))
    cases.append(_case("heartbeat_no_note", "kanban_heartbeat", {"task_id": "t-2"}))

    cases.append(_case("request_changes", "kanban_request_changes",
                       {"task_id": "t-1", "reason": "Please revise section 2"}))
    cases.append(_case("request_changes_other", "kanban_request_changes",
                       {"task_id": "t-2", "reason": "Add more tests"}))

    cases.append(_case("request_review", "kanban_request_review",
                       {"task_id": "t-1", "summary": "Implemented and verified"}))
    cases.append(_case("request_review_metadata", "kanban_request_review",
                       {"task_id": "t-1", "summary": "Implemented and verified",
                        "metadata": {"changed_files": ["a.py"]}}))

    cases.append(_case("create_task", "kanban_create",
                       {"title": "New follow-up", "assignee": "writer"}))
    cases.append(_case("create_no_assignee", "kanban_create",
                       {"title": "New follow-up"}, store_backed=False))
    return cases


def main() -> None:
    defs = model_tools.get_tool_definitions(
        enabled_toolsets=["kanban"], skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {item["name"]: item for item in functions if item["name"] in TOOLS}
    assert set(schemas) == set(TOOLS), sorted(schemas)

    cases = _cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"schemas": schemas, "cases": cases}, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
