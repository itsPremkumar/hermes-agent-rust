"""Record deterministic `cronjob_manage` / `skill_view` / `skill_manage` /
`skills_list` outputs from the pinned Python for the native backend parity tests.

Nothing touches the real user home or a scheduler: a throwaway HERMES_HOME is
installed before any Hermes import, every cron store/service seam is replaced
by an in-memory fake, skill writes land under the throwaway home only, and the
approval gate / security scanner / post-write telemetry are stubbed out. The
only Python code that runs is the real tool handlers and their pure helpers.

Schemas come from ``model_tools.get_tool_definitions(skip_tool_search_assembly=True)``
(the cronjob check_fn is made available by HERMES_INTERACTIVE=1; the script path
hint is pinned to the default display home through the module seam so the
recorded bytes are machine-independent).

Run with the pinned test python:
  <test python> migration/gen_cron_skills_fixtures.py
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from contextlib import ExitStack, nullcontext
from pathlib import Path
from unittest.mock import patch

_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_cs_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME
# cronjob_manage's check_fn gates on an interactive/gateway session; the native
# backend serves the same schema unconditionally.
os.environ["HERMES_INTERACTIVE"] = "1"
# Scrub ambient credentials so no other tool's schema rewrite depends on the
# machine this fixture is recorded on.
for _key in (
    "OPENROUTER_API_KEY", "NOUS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY", "GROQ_API_KEY",
    "DEEPSEEK_API_KEY", "MISTRAL_API_KEY", "AUXILIARY_VISION_MODEL",
):
    os.environ.pop(_key, None)

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402  (triggers tool discovery)
import tools.cronjob_tools as cron_mod  # noqa: E402
import tools.skill_manager_tool as sm_mod  # noqa: E402
import tools.skills_tool as skills_mod  # noqa: E402
from agent.skill_utils import TIER_LOCAL  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "cron_skills.json"
TOOLS = ("cronjob_manage", "skill_view", "skill_manage", "skills_list")
SKILLS_ROOT = Path(_HERMES_HOME) / "skills"
SKILL_MD = (
    "---\n"
    "name: demo-skill\n"
    "description: Demo skill used for native parity fixtures.\n"
    "---\n"
    "# Demo Skill\n"
    "Use this skill for demo tasks.\n"
)


def _norm(value):
    """Replace the throwaway home with a stable token in strings (recursively)."""
    if isinstance(value, str):
        # `expected` is a JSON *string*, so Windows separators appear doubled
        # there; the sink_result dict holds the decoded path.
        return value.replace(_HERMES_HOME.replace("\\", "\\\\"), "<HOME>").replace(_HERMES_HOME, "<HOME>")
    if isinstance(value, list):
        return [_norm(item) for item in value]
    if isinstance(value, dict):
        return {key: _norm(item) for key, item in value.items()}
    return value


def _case(name: str, tool: str, args: dict, result: str | None,
          sink_result: dict | None, **extra) -> dict:
    case = {
        "name": name,
        "tool": tool,
        "args": args,
        # The exact Python tool-result string (normalized for the temp home).
        "expected": _norm(result) if result is not None else None,
        # The raw dict the native sink replays; null means "no sink call"
        # (a handler-local guard, replayed with Registry::builtin).
        "sink_result": _norm(sink_result),
    }
    case.update(extra)
    return case


def _record(result: str) -> dict:
    """Python result string -> the dict a sink must return for byte parity."""
    return json.loads(result)


def _job(job_id: str, name: str) -> dict:
    return {
        "id": job_id,
        "name": name,
        "prompt": "Summarize the week",
        "schedule_display": "0 9 * * *",
        "next_run_at": "2026-11-23T09:00:00Z",
        "deliver": "local",
        "enabled": True,
        "skill": None,
        "skills": [],
    }


def _cron_cases() -> list[dict]:
    cases: list[dict] = []

    with patch.object(cron_mod, "list_jobs", lambda include_disabled=False: []):
        result = cron_mod.cronjob(action="list")
    cases.append(_case("cron_list_empty", "cronjob_manage", {"action": "list"},
                       result, _record(result)))

    jobs = [_job("job-1", "weekly-summary"), _job("job-2", "nightly-check")]
    with (
        patch.object(cron_mod, "list_jobs", lambda include_disabled=False: jobs),
        patch.object(cron_mod, "_gateway_liveness_notice", lambda plural=False: {"gateway_running": True}),
    ):
        result = cron_mod.cronjob(action="list")
    cases.append(_case("cron_list_jobs", "cronjob_manage", {"action": "list"},
                       result, _record(result)))

    created = _job("job-create-1", "weekly-summary")
    create_args = {"action": "create", "schedule": "0 9 * * *",
                   "prompt": "Summarize the week", "name": "weekly-summary", "deliver": "local"}
    with (
        patch("cron.scheduler.create_job_with_scheduler_registration", lambda **kw: created),
        patch.object(cron_mod, "_origin_from_env", lambda schedule: "manual"),
        patch.object(cron_mod, "_local_delivery_notice", lambda job, deliver: None),
        patch.object(cron_mod, "_mode_guidance_notes", lambda job, deliver: []),
        patch.object(cron_mod, "_gateway_liveness_notice", lambda plural=False: {"gateway_running": True}),
    ):
        result = cron_mod.cronjob(**create_args)
    cases.append(_case("cron_create_success", "cronjob_manage", create_args,
                       result, _record(result)))

    removed = _job("job-1", "weekly-summary")
    with (
        patch.object(cron_mod, "resolve_job_ref", lambda job_id: removed),
        patch.object(cron_mod, "remove_job", lambda job_id: True),
        patch.object(cron_mod, "_notify_provider_jobs_changed_safe", lambda: None),
    ):
        result = cron_mod.cronjob(action="remove", job_id="job-1")
    cases.append(_case("cron_remove_success", "cronjob_manage",
                       {"action": "remove", "job_id": "job-1"}, result, _record(result)))

    # Handler-local guard: no service seam is reached, so the native registry
    # produces this without calling the sink.
    result = cron_mod.cronjob(action="run")
    cases.append(_case("cron_missing_job_id", "cronjob_manage", {"action": "run"},
                       result, None))
    return cases


def _skill_patches(stack: ExitStack) -> None:
    stack.enter_context(patch("agent.skill_utils.get_skill_search_roots",
                              lambda active=None, *a, **kw: [(TIER_LOCAL, Path(active or SKILLS_ROOT))]))
    stack.enter_context(patch("hermes_cli.plugins.discover_plugins", lambda: None))
    stack.enter_context(patch("hermes_cli.plugins.get_plugin_manager",
                              lambda: type("_PM", (), {"list_plugin_skill_metadata": lambda self: []})()))
    # skill_view's live env/credential/capture side effects are a documented
    # native parity gap; pin the readiness payload and the read markers.
    stack.enter_context(patch.object(skills_mod, "_skill_readiness", lambda fm, name: (
        {"required_environment_variables": [], "required_commands": [],
         "missing_required_environment_variables": [], "missing_credential_files": [],
         "missing_required_commands": [], "setup_needed": False, "setup_skipped": False,
         "readiness_status": "available"}, {})))
    stack.enter_context(patch.object(skills_mod, "_log_security_warnings", lambda *a, **kw: None))
    stack.enter_context(patch.object(skills_mod, "_mark_background_review_read", lambda *a, **kw: None))
    stack.enter_context(patch.object(skills_mod, "_preprocess_skill",
                                     lambda content, *a, **kw: content))
    # skill_manage: stage gate, mutation lock, scanner and telemetry all stubbed.
    stack.enter_context(patch.object(sm_mod, "_apply_skill_write_gate", lambda *a, **kw: None))
    stack.enter_context(patch.object(sm_mod, "_skill_mutation_lock", lambda name: nullcontext()))
    stack.enter_context(patch.object(sm_mod, "_skill_mutation_locks", lambda names: nullcontext()))
    stack.enter_context(patch.object(sm_mod, "_security_scan_skill", lambda *a, **kw: None))
    stack.enter_context(patch.object(sm_mod, "_record_success", lambda *a, **kw: None))
    stack.enter_context(patch.object(sm_mod, "_attach_lint_findings", lambda *a, **kw: None))
    stack.enter_context(patch("hermes_constants.mkdir_under_hermes_home",
                              lambda path: Path(path).mkdir(parents=True, exist_ok=True)))


def _skills_cases() -> list[dict]:
    cases: list[dict] = []
    SKILLS_ROOT.mkdir(parents=True, exist_ok=True)

    # Empty catalog first (before any skill file is written).
    with ExitStack() as stack:
        _skill_patches(stack)
        result = skills_mod.skills_list()
    cases.append(_case("skills_list_empty", "skills_list", {}, result, _record(result)))

    skill_dir = SKILLS_ROOT / "demo-skill"
    skill_dir.mkdir(parents=True, exist_ok=True)
    (skill_dir / "SKILL.md").write_text(SKILL_MD, encoding="utf-8", newline="\n")
    other = SKILLS_ROOT / "tools" / "beta-skill"
    other.mkdir(parents=True, exist_ok=True)
    (other / "SKILL.md").write_text(
        "---\nname: beta-skill\ndescription: Second fixture skill.\ncategory: tools\n---\n# Beta\n",
        encoding="utf-8", newline="\n")

    with ExitStack() as stack:
        _skill_patches(stack)
        result = skills_mod.skills_list()
    cases.append(_case("skills_list_all", "skills_list", {}, result, _record(result)))

    with ExitStack() as stack:
        _skill_patches(stack)
        result = skills_mod.skills_list(category="tools")
    cases.append(_case("skills_list_category", "skills_list", {"category": "tools"},
                       result, _record(result)))

    # A fresh skill for view/manage, kept separate from the listing fixtures so
    # the batch result below starts from a known "not found" state.
    view_dir = SKILLS_ROOT / "view-skill"
    view_dir.mkdir(parents=True, exist_ok=True)
    (view_dir / "SKILL.md").write_text(
        SKILL_MD.replace("demo-skill", "view-skill"), encoding="utf-8", newline="\n")

    with ExitStack() as stack:
        _skill_patches(stack)
        result = skills_mod.skill_view("view-skill")
    cases.append(_case("skill_view_valid", "skill_view", {"name": "view-skill"},
                       result, _record(result)))

    with ExitStack() as stack:
        _skill_patches(stack)
        result = skills_mod.skill_view("demo-skill")
    cases.append(_case("skill_view_second_valid", "skill_view", {"name": "demo-skill"},
                       result, _record(result)))

    with ExitStack() as stack:
        _skill_patches(stack)
        result = skills_mod.skill_view("does-not-exist")
    cases.append(_case("skill_view_missing", "skill_view", {"name": "does-not-exist"},
                       result, _record(result)))

    create_ops = [{"action": "create", "name": "managed-skill", "content": SKILL_MD}]
    with ExitStack() as stack:
        _skill_patches(stack)
        result = sm_mod.skill_manage(action="", name="", operations=create_ops)
    cases.append(_case("skill_manage_create", "skill_manage", {"operations": create_ops},
                       result, _record(result)))

    patch_ops = [{"action": "patch", "name": "managed-skill",
                  "old_string": "demo tasks", "new_string": "demo fixtures"}]
    with ExitStack() as stack:
        _skill_patches(stack)
        result = sm_mod.skill_manage(action="", name="", operations=patch_ops)
    cases.append(_case("skill_manage_patch", "skill_manage", {"operations": patch_ops},
                       result, _record(result)))

    delete_ops = [{"action": "delete", "name": "managed-skill"}]
    with ExitStack() as stack:
        _skill_patches(stack)
        result = sm_mod.skill_manage(action="", name="", operations=delete_ops)
    cases.append(_case("skill_manage_delete", "skill_manage", {"operations": delete_ops},
                       result, _record(result)))
    return cases


def main() -> None:
    # The cronjob schema's `script` hint is rebuilt at definition time from the
    # active display home. Pin it to the default so the recorded bytes carry no
    # temp path (the native backend serves one static, display-only schema).
    with patch.object(cron_mod, "display_hermes_home", lambda: "~/.hermes"):
        defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {item["name"]: item for item in functions if item["name"] in TOOLS}
    assert set(schemas) == set(TOOLS), sorted(schemas)

    cases = _cron_cases() + _skills_cases()
    assert len(cases) == 14, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"schemas": schemas, "cases": cases}, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
