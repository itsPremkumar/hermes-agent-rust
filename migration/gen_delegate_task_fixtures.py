"""Record deterministic ``delegate_task`` outputs from the pinned Python.

Never spawns a real child agent and never touches the network: the child-run
seams are replaced by deterministic stubs, and the process runs against a
throwaway ``HERMES_HOME`` (``mkdtemp``), so no user state is read or written.

What is recorded (the layers the native handler ports):

* schema — the definition ``model_tools.get_tool_definitions()`` actually
  exposes for ``delegate_task`` (the dynamic override path runs, so
  descriptions carry the user's real limits), plus the one-shot variant.
* refusals — argument validation, unknown/control actions, task-shape and
  spawn-budget errors, as exact result strings from ``registry.dispatch``.
* derivations — pure helpers: role normalization, model-hidden task-field
  stripping, background-value rule, descriptions, credential/route override
  kwargs, the output-contract append, the one-shot spawn budget.
* spawn results — the combined result JSON for stub children, recorded with
  ``_build_child_agent`` / ``_run_single_child`` replaced by stubs returning
  deterministic dicts. Python still runs the real validation, child-build
  post-stamping, result finalization (redaction, hook/cost contracts) and
  aggregation; only the child itself is fake. Live transcripts and async
  dispatch are disabled (native backend has neither), so the recorded spawn
  shape is the synchronous ``no_async`` fallback the native handler mirrors.

Cases the native backend cannot reach (pause flag, spawn depth, one-shot
budget, per-task backend routing) are recorded under ``python_only_refusals``
as reference bytes, not replayed.

Run with the pinned test python:
  <test python> migration/gen_delegate_task_fixtures.py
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

# Isolate before any hermes import: an empty throwaway home means default
# delegation config, no user credentials, no live session DB.
_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_dt_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402  (triggers tool discovery)
import tools.delegate_tool as dt_mod  # noqa: E402
from tools.delegate_tool_routes import TaskRoute  # noqa: E402
from tools.registry import registry as _registry  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "delegate_task.json"

_SUBAGENT_SUFFIX = "f4ce00d1"


# ── child-run stubs (the only seam: never a real AIAgent) ────────────────────


class _StubPlan:
    """Per-case stub configuration consumed by the fake child seams."""

    def __init__(self, entry_overrides: dict[int, dict] | None = None):
        self.entry_overrides = entry_overrides or {}


_CURRENT_PLAN: _StubPlan = _StubPlan()
_CAPTURED_ENTRIES: list[dict] = []
_CAPTURED_TASKS: list | None = None


def _fake_build_child_agent(**kwargs):
    """Stand-in for the real builder: a bare object with the attributes the
    post-construction stamping and the result aggregator read."""
    task_index = kwargs["task_index"]
    return SimpleNamespace(
        _subagent_id=f"sa-{task_index}-{_SUBAGENT_SUFFIX}",
        model="stub-child-model",
        delegate_context=kwargs.get("context"),
        session_estimated_cost_usd=0.0,
        session_cost_status=None,
    )


def _fake_run_single_child(task_index, goal, child=None, parent_agent=None, **_kwargs):
    """Stand-in for the real child run: the entry contract of
    ``_build_result_entry`` with deterministic values, plus echoes of the
    per-task data ``_build_children`` stamped onto the child (context contract,
    images, output schema) so the recording pins that forwarding."""
    entry: dict = {
        "task_index": task_index,
        "status": "completed",
        "summary": f"fake child {task_index} finished: {goal}",
        "api_calls": 2,
        "duration_seconds": 1.25,
        "model": getattr(child, "model", None),
        "exit_reason": "completed",
        "truncated": False,
        "tokens": {"input": 120, "output": 45},
        "tool_trace": [],
        "_child_role": "leaf",
        "_child_cost_usd": 0.0,
        "cost_usd": 0.0,
        "cost_status": "unknown",
    }
    context = getattr(child, "delegate_context", None)
    if context is not None:
        entry["delegate_context"] = context
    images = getattr(child, "_delegate_images", None)
    if images:
        entry["delegate_images"] = images
    schema = getattr(child, "_delegate_output_schema", None)
    if schema is not None:
        entry["delegate_output_schema"] = schema
    entry.update(dict(_CURRENT_PLAN.entry_overrides.get(task_index) or {}))
    _CAPTURED_ENTRIES.append(json.loads(json.dumps(entry)))
    return entry


@contextmanager
def _stub_child_run(plan: _StubPlan):
    """Swap the child seams for the deterministic stubs and collect the raw
    entries the fake run returned (Python mutates entries afterwards)."""
    global _CURRENT_PLAN, _CAPTURED_TASKS
    _CURRENT_PLAN = plan
    _CAPTURED_ENTRIES.clear()
    _CAPTURED_TASKS = None
    captured_tasks: list = []

    real_build_children = dt_mod._build_children

    def capturing_build_children(task_list, *args, **kwargs):
        captured_tasks.append(json.loads(json.dumps(task_list)))
        return real_build_children(task_list, *args, **kwargs)

    # A constant monotonic clock makes the aggregator's
    # ``round(monotonic() - overall_start, 2)`` exactly 0.0.
    with (
        patch.object(dt_mod, "_build_child_agent", _fake_build_child_agent),
        patch.object(dt_mod, "_run_single_child", _fake_run_single_child),
        patch.object(dt_mod, "_build_children", capturing_build_children),
        # No live transcripts: the native backend has none, and real ones would
        # bake temp-home paths and random delegation ids into the recording.
        patch("tools.delegation_live_log.create_live_transcripts", lambda *a, **k: (None, [], [])),
        patch("time.monotonic", lambda: 1000.0),
        # The native backend has no async completion queue: pin the recorded
        # spawn shape to the synchronous fallback it mirrors.
        patch("gateway.session_context.async_delivery_supported", lambda: False),
        patch("gateway.session_finite.finite_turn_required", lambda: False),
    ):
        yield
    _CURRENT_PLAN = _StubPlan()
    if captured_tasks:
        _CAPTURED_TASKS = captured_tasks[0]


# ── recording helpers ────────────────────────────────────────────────────────


def _stub_parent(**attrs) -> SimpleNamespace:
    return SimpleNamespace(_safe_print=lambda line: None, **attrs)


def _dispatch(args: dict, parent) -> str:
    """The seam the native handler mirrors: ``registry.dispatch`` with the
    model-supplied args and the handler's ``parent_agent`` context kwarg."""
    return _registry.dispatch("delegate_task", dict(args), parent_agent=parent)


def _live_definition() -> dict:
    """The delegate_task definition with tool-search assembly skipped.

    The default assembly embeds the live deferred-tool catalog into the
    description; its size depends on which plugins other test modules imported,
    so it is not reproducible across a full pytest session. The stable override
    path still runs with ``skip_tool_search_assembly=True``.
    """
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    items = [item.get("function", item) for item in defs]
    matches = [item for item in items if item.get("name") == "delegate_task"]
    assert len(matches) == 1, "delegate_task must surface exactly once"
    function = matches[0]
    # The "children cannot call ..." sentence is assembled from the tools
    # registered at definition time. Sibling generators register cronjob in the
    # same pytest process, so normalise that one dynamic clause to the baseline
    # wording recorded in this fixture instead of letting import order drift it.
    description = function.get("description", "")
    description = description.replace(
        "delegate_task, clarify, memory, or cronjob.",
        "delegate_task, clarify, or memory.",
    )
    function = dict(function)
    function["description"] = description
    wire = {"type": "function", "function": function}
    return {
        "wire": wire,
        "oneshot_variant": dt_mod.oneshot_delegate_function(function),
        "static_description": dt_mod.DELEGATE_TASK_SCHEMA["description"],
        "toolset": "delegation",
    }


def _derivations() -> dict:
    from tools.delegation_output_schema import append_output_contract
    from tools.delegate_tool import (
        _build_top_level_description,
        _build_tasks_param_description,
        _credential_overrides,
        _model_background_value,
        _normalize_role,
        _route_overrides,
        _strip_model_hidden_task_fields,
    )

    normalize_role = [
        {"in": None, "out": _normalize_role(None)},
        {"in": "", "out": _normalize_role("")},
        {"in": "leaf", "out": _normalize_role("leaf")},
        {"in": " Leaf ", "out": _normalize_role(" Leaf ")},
        {"in": "ORCHESTRATOR", "out": _normalize_role("ORCHESTRATOR")},
        {"in": "admiral", "out": _normalize_role("admiral")},
    ]

    hidden_tasks = [{"goal": "g0", "acp_command": "cmd", "acp_args": ["-x"]}, {"goal": "g1"}]
    plain_tasks = [{"goal": "g0"}, {"goal": "g1"}]
    strip_hidden = [
        {"in": hidden_tasks, "out": _strip_model_hidden_task_fields(hidden_tasks)},
        {"in": plain_tasks, "out": _strip_model_hidden_task_fields(plain_tasks)},
        {"in": "not-a-list", "out": _strip_model_hidden_task_fields("not-a-list")},
    ]

    background = [
        {"depth": 0, "out": _model_background_value({}, _stub_parent(_delegate_depth=0))},
        {"depth": 1, "out": _model_background_value({}, _stub_parent(_delegate_depth=1))},
        {"depth": None, "out": _model_background_value({}, _stub_parent())},
    ]

    inherit_creds = {
        "model": None, "provider": None, "base_url": None, "api_key": None,
        "api_mode": None, "request_overrides": None,
    }
    direct_creds = {
        "model": "stub-model", "provider": "custom", "base_url": "https://api.example.com/v1",
        "api_key": None, "api_mode": "anthropic_messages",
        "request_overrides": {"temperature": 0.2}, "command": None, "args": [],
        "service_tier": None,
    }
    routing_cfg = {"fallback_providers": []}
    credential_overrides = [
        {"creds": inherit_creds, "routing_cfg": routing_cfg,
         "out": _credential_overrides(inherit_creds, routing_cfg)},
        {"creds": direct_creds, "routing_cfg": None,
         "out": _credential_overrides(direct_creds, None)},
    ]

    route = TaskRoute(direct_creds, routing_cfg, "high", None)
    route_overrides = [{"out": _route_overrides(route)}]

    schema = {"type": "object", "properties": {"verdict": {"type": "string"}}, "required": ["verdict"]}
    output_contract = [
        {"context": None, "schema": schema, "out": append_output_contract(None, schema)},
        {"context": "Prior findings.", "schema": schema, "out": append_output_contract("Prior findings.", schema)},
    ]

    from agent import oneshot_footprint

    budget_cases = []
    with patch.object(oneshot_footprint, "is_single_query_session", lambda: False):
        parent = _stub_parent()
        budget_cases.append({
            "single_query": False, "requested": 3, "spent": 0,
            "out": dt_mod._oneshot_spawn_budget(parent, 3),
            "spawned_after": getattr(parent, "_oneshot_children_spawned", 0),
        })
    with patch.object(oneshot_footprint, "is_single_query_session", lambda: True):
        parent = _stub_parent(_oneshot_children_spawned=0)
        budget_cases.append({
            "single_query": True, "requested": 1, "spent": 0,
            "out": dt_mod._oneshot_spawn_budget(parent, 1),
            "spawned_after": getattr(parent, "_oneshot_children_spawned", 0),
        })
        parent = _stub_parent(_oneshot_children_spawned=1)
        budget_cases.append({
            "single_query": True, "requested": 2, "spent": 1,
            "out": dt_mod._oneshot_spawn_budget(parent, 2),
            "spawned_after": getattr(parent, "_oneshot_children_spawned", 1),
        })

    return {
        "normalize_role": normalize_role,
        "strip_model_hidden_task_fields": strip_hidden,
        "model_background_value": background,
        "tasks_param_description": _build_tasks_param_description(),
        "top_level_description": _build_top_level_description(),
        "credential_overrides": credential_overrides,
        "route_overrides": route_overrides,
        "output_contract": output_contract,
        "oneshot_spawn_budget": budget_cases,
    }


def _python_only_refusals() -> list[dict]:
    """Exact refusal bytes the native backend cannot reach (no pause flag, no
    parent-agent depth, no one-shot session, no delegation backend registry)."""
    cases: list[dict] = []

    cases.append({
        "name": "parent_agent_missing",
        "why": "the native registry always supplies a host context",
        "expected": dt_mod.delegate_task(tasks=None, parent_agent=None),
    })

    from tools.delegate_tool_registry import set_spawn_paused
    set_spawn_paused(True)
    try:
        cases.append({
            "name": "spawn_paused",
            "why": "the native backend has no operator pause flag",
            "expected": _dispatch({}, _stub_parent()),
        })
    finally:
        set_spawn_paused(False)

    cases.append({
        "name": "depth_limit",
        "why": "the native handler always runs at depth 0",
        "expected": _dispatch({}, _stub_parent(_delegate_depth=1)),
    })

    from agent import oneshot_footprint
    with patch.object(oneshot_footprint, "is_single_query_session", lambda: True):
        cases.append({
            "name": "oneshot_spawn_budget_exhausted",
            "why": "the native handler is never a one-shot Python session",
            "expected": _dispatch(
                {"tasks": [
                    {"goal": "Review the first module for regressions"},
                    {"goal": "Review the second module for regressions"},
                    {"goal": "Review the third module for regressions"},
                ]},
                _stub_parent(_oneshot_children_spawned=0),
            ),
        })

    cases.append({
        "name": "undeclared_task_param",
        "why": "per-task delegation-backend routing is not ported (default backend only)",
        "expected": _dispatch(
            {"tasks": [{"goal": "Write the audit report for the quarter", "priority": "high"}]},
            _stub_parent(),
        ),
    })

    cases.append({
        "name": "invalid_meta_schema",
        "why": "jsonschema meta-validation text is interpreter-dependent",
        "expected": _dispatch(
            {"tasks": [{"goal": "Return the review verdict as JSON", "output_schema": {"type": "bogus"}}]},
            _stub_parent(),
        ),
    })

    return cases


def _refusal_cases() -> list[dict]:
    """Refusals the native handler mirrors, recorded through ``registry.dispatch``."""
    parent = _stub_parent()
    cases: list[tuple[str, dict]] = [
        ("no_tasks_at_all", {}),
        ("empty_tasks_no_goal", {"tasks": []}),
        ("tasks_blank_string", {"tasks": "   "}),
        ("tasks_unparseable_string", {"tasks": "not json at all"}),
        ("tasks_json_object_string", {"tasks": "{\"goal\":\"Write the summary\"}"}),
        ("task_not_object", {"tasks": ["write the analysis"]}),
        ("missing_goal", {"tasks": [{"context": "c"}]}),
        ("blank_goal", {"tasks": [{"goal": "   "}]}),
        (
            "too_many_tasks",
            {"tasks": [{"goal": f"Review module {n} for regressions"} for n in range(11)]},
        ),
        (
            "placeholder_goal",
            {"tasks": [{"goal": "TODO"}, {"goal": "Write the full analysis of the module"}]},
        ),
        ("template_marker_goal", {"tasks": [{"goal": "Review <feature_name> end to end"}]}),
        (
            "too_short_batch_goal",
            {"tasks": [{"goal": "short"}, {"goal": "Write the complete migration plan for the module"}]},
        ),
        (
            "images_entry_not_string",
            {"tasks": [{"goal": "Describe the attached screenshot in detail", "images": [42]}]},
        ),
        (
            "images_over_limit",
            {"tasks": [{"goal": "Describe the design mocks in detail",
                        "images": [f"img{n}.png" for n in range(9)]}]},
        ),
        ("unknown_action", {"action": " Bogus "}),
        ("action_list_empty", {"action": "list"}),
        ("action_steer_missing_id", {"action": "steer"}),
        ("action_stop_missing_id", {"action": "stop"}),
        ("action_steer_unknown_id", {"action": "steer", "subagent_id": "sa-4242-abcd"}),
        ("action_stop_unknown_id", {"action": "stop", "subagent_id": "sa-4242-abcd"}),
        ("action_continue_missing_args", {"action": "continue"}),
        (
            "action_continue_unknown_id",
            {"action": "continue", "subagent_id": "sa-4242-abcd", "message": "try again"},
        ),
    ]
    return [
        {"name": name, "args": args, "expected": _dispatch(args, parent)}
        for name, args in cases
    ]


def _spawn_cases() -> list[dict]:
    """Combined-result bytes for stub children: the real validation, child-build
    stamping, finalization and aggregation run; only the child itself is fake."""

    def plan(overrides: dict[int, dict] | None = None) -> _StubPlan:
        return _StubPlan(overrides or {})

    case_defs: list[tuple[str, dict, _StubPlan]] = [
        ("spawn_single_goal", {"goal": "Summarize the repository README in one paragraph"}, plan()),
        (
            "spawn_tasks_batch_two",
            {"tasks": [
                {"goal": "Review the storage module for locking bugs", "context": "Focus on persistence/sqlite."},
                {"goal": "Review the gateway adapters for encoding bugs"},
            ]},
            plan(),
        ),
        (
            "spawn_hidden_fields_stripped",
            {"tasks": [{"goal": "Continue the vendored CLI investigation",
                        "acp_command": "definitely-stripped", "acp_args": ["--flag"]}]},
            plan(),
        ),
        (
            "spawn_output_schema_forwarded",
            {"tasks": [{"goal": "Return the review verdict as JSON",
                        "output_schema": {"type": "object",
                                          "properties": {"verdict": {"type": "string"}},
                                          "required": ["verdict"]}}]},
            plan(),
        ),
        (
            "spawn_images_normalized",
            {"tasks": [{"goal": "Describe the attached chart in detail",
                        "images": [" frame.png ", "mock.png"]}]},
            plan(),
        ),
        (
            "spawn_orphans_accounted",
            {"tasks": [{"goal": "Watch the build output until it finishes"}]},
            plan({0: {"orphaned_processes": [
                {"session_id": "proc_deadbeef", "command": "cargo build", "runtime_seconds": 12},
            ]}}),
        ),
        (
            "spawn_failed_child",
            {"tasks": [{"goal": "Migrate the legacy config parser to the new schema"}]},
            plan({0: {
                "status": "failed",
                "exit_reason": "error",
                "summary": "Child run raised: boom",
                "error": "Child run raised: boom",
            }}),
        ),
    ]

    cases: list[dict] = []
    for name, args, stub_plan in case_defs:
        with _stub_child_run(stub_plan):
            expected = _dispatch(args, _stub_parent())
        assert _CAPTURED_TASKS is not None, f"{name}: the spawn path never built children"
        entries = sorted(_CAPTURED_ENTRIES, key=lambda entry: entry["task_index"])
        cases.append({
            "name": name,
            "kind": "spawn",
            "args": args,
            "runner_tasks": _CAPTURED_TASKS,
            "runner_payload": {
                "entries": entries,
                # The aggregator stamps these from the built children, by task index.
                "subagent_ids": {
                    str(entry["task_index"]): f"sa-{entry['task_index']}-{_SUBAGENT_SUFFIX}"
                    for entry in entries
                },
                "total_duration_seconds": 0.0,
            },
            "expected": expected,
        })
    return cases


def main() -> None:
    payload = {
        "schema": _live_definition(),
        "derivations": _derivations(),
        "python_only_refusals": _python_only_refusals(),
        "cases": _refusal_cases() + _spawn_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    spawns = sum(1 for c in payload["cases"] if c.get("kind") == "spawn")
    print(f"wrote {OUT} ({len(payload['cases'])} cases, {spawns} spawn, "
          f"{len(payload['python_only_refusals'])} python-only)")


if __name__ == "__main__":
    main()
