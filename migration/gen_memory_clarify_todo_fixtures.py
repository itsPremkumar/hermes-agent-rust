"""Record deterministic `memory` / `clarify` / `todo_list` outputs from the pinned Python.

Every side effect is replaced by a fake or an injected temp path, so no real
user home is read and no prompt is ever shown to a human:

* memory — a fresh ``MemoryStore`` writes to a temp ``memories/`` dir (the
  ``get_memory_dir`` seam), with the file lock, write-approval gate, host
  feature probe and metrics recorder stubbed out. Only the real §-delimited
  file read/write/list/match code runs.
* clarify — a canned callback stands in for the platform UI; the questions it
  receives are recorded so the native question-form construction is checked.
  The unavailable path is recorded with ``callback=None``.
* todo_list — a fresh in-memory ``TodoStore`` per case, replayed through the
  real tool handler (no process-global state).

Schemas come from ``model_tools.get_tool_definitions(skip_tool_search_assembly=True)``;
all three are deferred behind the tool_search bridge in the default assembly.

Run with the pinned test python:
  <test python> migration/gen_memory_clarify_todo_fixtures.py
"""

from __future__ import annotations

import json
import sys
import tempfile
from contextlib import nullcontext
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools
import tools.clarify_tool as clarify_mod
import tools.memory_tool as memory_tool_mod
import tools.todo_tool as todo_mod
from tools.memory_tool_store import MemoryStore

OUT = _REPO / "migration" / "fixtures" / "memory_clarify_todo.json"


def _memory(args: dict, initial_files: dict[str, str]) -> tuple[str, dict[str, str]]:
    """Run the real memory tool against a temp home; return (result, final files)."""
    with tempfile.TemporaryDirectory(prefix="hermes_mct_mem_") as td:
        memories = Path(td) / "memories"
        memories.mkdir(parents=True, exist_ok=True)
        for name, content in initial_files.items():
            (memories / name).write_text(content, encoding="utf-8", newline="\n")
        store = MemoryStore()

        def mkdir(path):
            Path(path).mkdir(parents=True, exist_ok=True)

        with (
            patch.object(memory_tool_mod, "get_memory_dir", lambda: memories),
            patch("hermes_constants.mkdir_under_hermes_home", mkdir),
            patch("tools.hosted_tool_policy.host_feature_enabled", lambda _name: True),
            patch(
                "hermes_cli.observability.shared_metrics_loop.record_builtin_memory_call",
                lambda *_a, **_kw: None,
            ),
            patch.object(memory_tool_mod, "_apply_write_gate", lambda *_a, **_kw: None),
            patch("tools.skill_provenance.is_unattended_review", lambda: False),
            patch.object(MemoryStore, "_file_lock", staticmethod(lambda _path: nullcontext())),
        ):
            result = memory_tool_mod.memory_tool(
                action=args.get("action", ""),
                target=args.get("target"),
                content=args.get("content"),
                old_text=args.get("old_text"),
                new_text=args.get("new_text"),
                operations=args.get("operations"),
                store=store,
            )
        final = {
            path.name: path.read_text(encoding="utf-8")
            for path in sorted(memories.iterdir())
            if path.is_file()
        }
        return result, final


def _clarify(questions, reply):
    """Run the real clarify tool with a canned callback; return (result, shown)."""
    seen: list = []

    def callback(shown):
        seen.append(shown)
        return reply

    result = clarify_mod.clarify_tool(questions, callback=callback)
    return result, seen[0] if seen else None


def _clarify_unavailable(questions):
    return clarify_mod.clarify_tool(questions, callback=None)


def _todo(steps: list[dict]) -> list[dict]:
    """Replay a sequence of calls through one fresh TodoStore."""
    store = todo_mod.TodoStore()
    replayed = []
    for step in steps:
        args = step["args"]
        result = todo_mod.todo_tool(
            todos=args.get("todos"), merge=args.get("merge", False), store=store
        )
        replayed.append({"args": args, "expected": result})
    return replayed


def main() -> None:
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {
        item["name"]: item
        for item in functions
        if item["name"] in ("memory", "clarify", "todo_list")
    }
    assert set(schemas) == {"memory", "clarify", "todo_list"}, sorted(schemas)

    cases: list[dict] = []

    # ── memory: add / patch (search) / remove / atomic batch / over-budget list ──
    add_args = {
        "target": "memory",
        "operations": [{"action": "add", "content": "User prefers dark mode"}],
    }
    result, final = _memory(add_args, {})
    cases.append({
        "name": "memory_add_success", "tool": "memory",
        "initial_files": {}, "args": add_args, "expected": result, "final_files": final,
    })

    patch_args = {
        "target": "memory",
        "operations": [{"action": "patch", "old_text": "dark", "content": "light"}],
    }
    result, final = _memory(patch_args, {"MEMORY.md": "User prefers dark mode"})
    cases.append({
        "name": "memory_patch_search", "tool": "memory",
        "initial_files": {"MEMORY.md": "User prefers dark mode"},
        "args": patch_args, "expected": result, "final_files": final,
    })

    remove_args = {
        "target": "memory",
        "operations": [{"action": "remove", "old_text": "alpha"}],
    }
    result, final = _memory(remove_args, {"MEMORY.md": "alpha\n§\nbeta"})
    cases.append({
        "name": "memory_remove_entry", "tool": "memory",
        "initial_files": {"MEMORY.md": "alpha\n§\nbeta"},
        "args": remove_args, "expected": result, "final_files": final,
    })

    batch_args = {
        "target": "memory",
        "operations": [
            {"action": "remove", "old_text": "stale fact"},
            {"action": "add", "content": "fresh fact"},
        ],
    }
    result, final = _memory(batch_args, {"MEMORY.md": "stale fact"})
    cases.append({
        "name": "memory_batch_add_remove", "tool": "memory",
        "initial_files": {"MEMORY.md": "stale fact"},
        "args": batch_args, "expected": result, "final_files": final,
    })

    big = "Z" * 2190
    overflow_args = {
        "target": "memory",
        "operations": [{"action": "add", "content": "new small fact"}],
    }
    result, final = _memory(overflow_args, {"MEMORY.md": big})
    cases.append({
        "name": "memory_add_over_budget_lists_entries", "tool": "memory",
        "initial_files": {"MEMORY.md": big},
        "args": overflow_args, "expected": result, "final_files": final,
    })

    # ── clarify: single / multi mixed / multi-select / unavailable / invalid ──
    q_single = [{"question": "Which color?", "choices": ["Blue", "Red"]}]
    reply_single = {"answers": {"q0": "Blue (Recommended)"}, "outcome": "submitted"}
    result, shown = _clarify(q_single, reply_single)
    cases.append({
        "name": "clarify_single_answered", "tool": "clarify",
        "questions": q_single, "reply": reply_single,
        "expected": result, "expected_shown": shown,
    })

    q_multi = [
        {"question": "Ship it?", "choices": ["Yes", "No"]},
        {"question": "Why?"},
    ]
    reply_multi = {
        "answers": {"q0": None, "q1": "Because the deadline moved"},
        "outcome": "cancelled", "notice": "User closed the form",
    }
    result, shown = _clarify(q_multi, reply_multi)
    cases.append({
        "name": "clarify_multi_mixed", "tool": "clarify",
        "questions": q_multi, "reply": reply_multi,
        "expected": result, "expected_shown": shown,
    })

    q_multi_select = [{
        "question": "Pick features", "choices": ["Alpha", "Beta", "Gamma"],
        "multi_select": True,
    }]
    reply_multi_select = {
        "answers": {"q0": '["Alpha (Recommended)", "Gamma"]'}, "outcome": "submitted",
    }
    result, shown = _clarify(q_multi_select, reply_multi_select)
    cases.append({
        "name": "clarify_multi_select", "tool": "clarify",
        "questions": q_multi_select, "reply": reply_multi_select,
        "expected": result, "expected_shown": shown,
    })

    cases.append({
        "name": "clarify_unavailable", "tool": "clarify",
        "questions": q_single, "reply": None,
        "expected": _clarify_unavailable(q_single), "expected_shown": None,
    })

    cases.append({
        "name": "clarify_invalid_empty", "tool": "clarify",
        "questions": [], "reply": None,
        "expected": _clarify_unavailable([]), "expected_shown": None,
    })

    # ── todo_list: add / list / complete (merge) / clear / invalid ──
    cases.append({
        "name": "todo_add_then_read", "tool": "todo_list",
        "steps": _todo([
            {"args": {"todos": [
                {"id": "1", "content": "Write the plan", "status": "in_progress"},
                {"id": "2", "content": "Review the plan", "status": "pending"},
            ]}},
            {"args": {}},
        ]),
    })
    cases.append({
        "name": "todo_complete_via_merge", "tool": "todo_list",
        "steps": _todo([
            {"args": {"todos": [
                {"id": "a", "content": "Implement", "status": "in_progress"},
                {"id": "b", "content": "Verify", "status": "pending"},
            ]}},
            {"args": {"todos": [
                {"id": "a", "status": "completed"},
                {"id": "b", "status": "in_progress"},
            ], "merge": True}},
        ]),
    })
    cases.append({
        "name": "todo_clear", "tool": "todo_list",
        "steps": _todo([
            {"args": {"todos": [
                {"id": "x", "content": "One", "status": "pending"},
            ]}},
            {"args": {"todos": []}},
        ]),
    })
    cases.append({
        "name": "todo_invalid_empty_content", "tool": "todo_list",
        "steps": _todo([
            {"args": {"todos": [
                {"id": "bad", "content": "   ", "status": "pending"},
            ]}},
        ]),
    })

    assert len(cases) == 14, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"schemas": schemas, "cases": cases}, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
