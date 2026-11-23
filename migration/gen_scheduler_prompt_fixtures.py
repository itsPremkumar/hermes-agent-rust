"""Record deterministic cron prompt assembly decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/scheduler_prompt.rs`) is a pure prompt-construction /
selection layer over injected facts. Every expected value here is produced by a REAL pinned Python
helper from `cron.scheduler_prompt.py`, with only its I/O / clock / filesystem leaves patched to
injected facts:

* `_parse_wake_gate` — called directly (pure skip decision).
* `_archive_answer` — called directly with only `_sched._is_cron_silence_response` injected as a
  boolean (the framing / `rpartition` logic is the real function).
* `_clip_to_context_budget` — called directly.
* `_job_skill_names` — called directly, plus `agent.skill_commands.append_user_instruction` (both
  pure string builders).
* `_inject_context_from` / `_build_job_prompt` — called directly with `get_cron_output_dir`,
  `render_notepad_section`, `_run_time_line`, `_load_cron_skill_parts`, `_scan_assembled_cron_prompt`
  and `register_stable_prefix` patched to injected facts. Script output is passed through
  `prerun_script`, so no script is executed.
* `_guard_job_credential_exfil` — called directly with only `tools.cronjob_tools._validate_cron_base_url`
  patched to an injected verdict (the fail-closed-with-base_url logic is the real function).
* `_job_doc_header` — called directly (the `now_iso` is injected, so no clock is read).

No clock, thread, sleep, real filesystem, network, LLM or send is touched.

Run with the pinned test python:
  <test python> migration/gen_scheduler_prompt_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import skill_commands as _skill_commands  # noqa: E402
from cron import scheduler as _sched  # noqa: E402
from cron import scheduler_prompt as _sp  # noqa: E402
from cron import scheduler_delivery as _delivery  # noqa: E402
from cron import jobs as _cron_jobs  # noqa: E402
from cron import notepad as _cron_notepad  # noqa: E402
from tools import cronjob_tools as _cronjob_tools  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "scheduler_prompt.json"

_LONG = "A" * 9000  # > _MAX_CONTEXT_CHARS (8000), exercises head+tail clipping.


class _FakeStat:
    st_mtime = 0.0  # equal mtimes -> Python's stable sort keeps the supplied (newest-first) order


class _FakeFile:
    def __init__(self, text: str) -> None:
        self._text = text

    def stat(self) -> _FakeStat:
        return _FakeStat()

    def read_text(self, encoding: str | None = None) -> str:
        return self._text


class _FakeSubDir:
    def __init__(self, files: dict[str, list[str]], key: str) -> None:
        self._files = files
        self._key = key

    def glob(self, pattern: str) -> list[_FakeFile]:
        return [_FakeFile(text) for text in self._files.get(self._key, [])]


class _FakeOutputDir:
    """Stand-in for ``get_cron_output_dir()``; maps job id -> newest-first archives."""

    def __init__(self, archives: dict[str, list[str]]) -> None:
        self._archives = archives

    def __truediv__(self, key: str) -> _FakeSubDir:
        return _FakeSubDir(self._archives, key)


def _facts(
    *,
    job_id: str = "abc123",
    job_name: str = "nightly",
    prompt: str = "Summarize the news.",
    extra_prompt: str | None = None,
    runtime_data_prompt: str | None = None,
    script: dict[str, Any] | None = None,
    context_from: list[str] | None = None,
    archives: dict[str, list[str]] | None = None,
    notepad_section: str = "",
    run_time_line: str = "[CURRENT RUN TIME: Monday, 2026-11-23 07:00 UTC]\n\n",
    skills: str | list[str] | None = None,
    legacy_skill: str | None = None,
    skill_parts: list[str] | None = None,
    credential_validator_error: str | None = None,
    credential_validator_raises: bool = False,
    credential_base_url: str | None = None,
    credential_blocked: bool = False,
    scan_error: str | None = None,
    archive: str = "",
    answer_is_silent: bool = False,
    doc_mode: str = "no_agent",
    doc_now_iso: str = "2026-11-23 07:00:00",
) -> dict[str, Any]:
    sources = context_from or []
    archive_map = archives or {}
    # Injected result of the real `_inject_context_from` filesystem read + `_archive_answer`
    # selection: one latest usable answer per requested source id. Rust reads these facts; it
    # never touches a filesystem.
    context_answers: list[dict[str, Any]] = []
    for requested in sources:
        resolved = job_id if str(requested).strip().lower() == "self" else str(requested)
        latest = None
        for candidate in archive_map.get(resolved, []):
            extracted = _sp._archive_answer(candidate)
            if extracted is not None:
                latest = extracted
                break
        context_answers.append({"requested_id": str(requested), "latest_answer": latest})
    return {
        "job_id": job_id,
        "job_name": job_name,
        "prompt": prompt,
        "extra_prompt": extra_prompt,
        "runtime_data_prompt": runtime_data_prompt,
        "script": script,
        "context_from": sources,
        "context_answers": context_answers,
        "archives": archive_map,
        "notepad_section": notepad_section,
        "run_time_line": run_time_line,
        "skills": skills,
        "legacy_skill": legacy_skill,
        "skill_parts": skill_parts if skill_parts is not None else [],
        "credential_validator_error": credential_validator_error,
        "credential_validator_raises": credential_validator_raises,
        "credential_base_url": credential_base_url,
        "credential_blocked": credential_blocked,
        "scan_error": scan_error,
        "archive": archive,
        "answer_is_silent": answer_is_silent,
        "doc_mode": doc_mode,
        "doc_now_iso": doc_now_iso,
    }


def _job(facts: dict[str, Any]) -> dict[str, Any]:
    job: dict[str, Any] = {
        "id": facts["job_id"],
        "name": facts["job_name"],
        "prompt": facts["prompt"],
    }
    if facts["skills"] is not None:
        job["skills"] = facts["skills"]
    if facts["legacy_skill"] is not None:
        job["skill"] = facts["legacy_skill"]
    if facts["script"] is not None:
        job["script"] = "scripts/fetch.py"
    if facts["context_from"]:
        job["context_from"] = list(facts["context_from"])
    if facts["credential_base_url"] is not None:
        job["base_url"] = facts["credential_base_url"]
        job["provider"] = "custom"
    return job


def _credential_blocked(facts: dict[str, Any]) -> bool:
    """Real `_guard_job_credential_exfil` with only its validator leaf injected."""
    job = {"id": facts["job_id"], "name": facts["job_name"]}
    if facts["credential_base_url"] is not None:
        job["base_url"] = facts["credential_base_url"]
        job["provider"] = "custom"

    def fake_validate(provider: Any, base_url: Any) -> str | None:
        if facts["credential_validator_raises"]:
            raise RuntimeError("validator down")
        return facts["credential_validator_error"]

    with patch.object(_cronjob_tools, "_validate_cron_base_url", fake_validate):
        try:
            _sp._guard_job_credential_exfil(job)
        except RuntimeError:
            return True
    return False


def _wake_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    output = (facts["script"] or {}).get("output", "")
    return {
        "kind": "wake",
        "name": name,
        "facts": facts,
        "expected": {"wake": _sp._parse_wake_gate(output)},
    }


def _context_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    job = _job(facts)
    with (
        patch.object(_cron_jobs, "get_cron_output_dir", lambda: _FakeOutputDir(facts["archives"])),
        patch.object(_delivery, "_cron_job_origin_log_suffix", lambda j: ""),
    ):
        prompt, injected = _sp._inject_context_from(job, "BASE")
    blocks = prompt[: -len("BASE")] if injected else ""
    # Re-derive the three block fields from the real helpers so the fixture records them
    # independently of the rendered string.
    expected_blocks: list[dict[str, str]] = []
    for injected in facts["context_answers"]:
        source = (
            facts["job_id"]
            if str(injected["requested_id"]).strip().lower() == "self"
            else str(injected["requested_id"])
        )
        if not source or any(c not in "0123456789abcdef" for c in source):
            continue
        answer = injected["latest_answer"]
        if answer is None:
            continue
        clipped = _sp._clip_to_context_budget(answer)
        if source == facts["job_id"]:
            heading, intro = "Your previous run's output", _sp._SELF_CONTEXT_INTRO
        else:
            heading, intro = f"Output from job '{source}'", _sp._UPSTREAM_CONTEXT_INTRO
        expected_blocks.append({"heading": heading, "intro": intro, "body": clipped})
    return {
        "kind": "context",
        "name": name,
        "facts": facts,
        "expected": {
            "injected": injected,
            "blocks": expected_blocks,
            "rendered_prefix": blocks,
        },
    }


def _archive_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    with patch.object(_sched, "_is_cron_silence_response", lambda a: facts["answer_is_silent"]):
        answer = _sp._archive_answer(facts["archive"])
    return {
        "kind": "archive",
        "name": name,
        "facts": facts,
        "expected": {"answer": answer},
    }


def _skill_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    job = _job(facts)
    names = _sp._job_skill_names(job)
    parts = list(facts["skill_parts"])
    stable_prefix = None
    if parts and names:
        stable_prefix = _skill_commands.append_user_instruction(parts, "INSTRUCTION")
        assembled = "\n".join(parts)
    else:
        assembled = ""
    return {
        "kind": "skill",
        "name": name,
        "facts": facts,
        "expected": {"names": names, "stable_prefix": stable_prefix, "assembled": assembled},
    }


def _build_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    job = _job(facts)
    scan_state: dict[str, Any] = {}
    stable_holder: dict[str, str] = {}

    def fake_scan(
        assembled: str,
        j: dict[str, Any],
        *,
        has_skills: bool = False,
        has_injected_data: bool = False,
        user_prompt: str | None = None,
    ) -> str:
        scan_state["has_skills"] = has_skills
        scan_state["has_injected_data"] = has_injected_data
        scan_state["user_prompt"] = user_prompt
        if facts["scan_error"]:
            raise _sched.CronPromptInjectionBlocked(facts["scan_error"])
        return assembled

    prerun = None
    if facts["script"] is not None:
        prerun = (facts["script"]["success"], facts["script"]["output"])

    with (
        patch.object(_cron_jobs, "get_cron_output_dir", lambda: _FakeOutputDir(facts["archives"])),
        patch.object(_delivery, "_cron_job_origin_log_suffix", lambda j: ""),
        patch.object(_cron_notepad, "render_notepad_section", lambda jid: facts["notepad_section"]),
        patch.object(_sp, "_run_time_line", lambda j=None: facts["run_time_line"]),
        patch.object(_sp, "_load_cron_skill_parts", lambda j, n: list(facts["skill_parts"])),
        patch.object(_sp, "_scan_assembled_cron_prompt", fake_scan),
        patch(
            "agent.prompt_cache_boundary.register_stable_prefix",
            lambda p: stable_holder.setdefault("prefix", p),
        ),
    ):
        try:
            result = _sp._build_job_prompt(
                job,
                prerun_script=prerun,
                extra_prompt=facts["extra_prompt"],
                runtime_data_prompt=facts["runtime_data_prompt"],
            )
            blocked = False
        except _sched.CronPromptInjectionBlocked:
            result = None
            blocked = True

    output = (facts["script"] or {}).get("output", "")
    credential = _credential_blocked(facts)
    # Record the verdict of the real guard as an injected fact for the Rust port.
    facts["credential_blocked"] = credential
    wake = _sp._parse_wake_gate(output) if facts["script"] is not None else True
    # The scheduler short-circuits BEFORE `_build_job_prompt` on a credential or wake-gate skip:
    # no agent run, so no assembled prompt exists.
    if credential or not wake:
        result = None
    if credential:
        verdict = "credential_blocked"
    elif not wake:
        verdict = "wake_gate_skipped"
    elif facts["script"] is not None and facts["script"]["success"] and not output:
        verdict = "no_output_skipped"
    elif blocked:
        verdict = "injection_blocked"
    else:
        verdict = "ready"

    return {
        "kind": "build",
        "name": name,
        "facts": facts,
        "expected": {
            "verdict": verdict,
            "prompt": result,
            "has_injected_data": bool(scan_state.get("has_injected_data", False)),
            "stable_prefix": stable_holder.get("prefix"),
            "skill_names": _sp._job_skill_names(job),
        },
    }


def _header_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    doc = _sp._job_doc_header(
        facts["job_name"], facts["job_id"], facts["doc_now_iso"], facts["doc_mode"]
    )
    return {
        "kind": "header",
        "name": name,
        "facts": facts,
        "expected": {"doc": doc},
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # --- wake gate (4) -----------------------------------------------------------------------
    cases.append(_wake_case("wake_empty", _facts(script={"success": True, "output": ""})))
    cases.append(_wake_case(
        "wake_false_last_line",
        _facts(script={"success": True, "output": "collected 3 rows\n{\"wakeAgent\": false}"}),
    ))
    cases.append(_wake_case(
        "wake_true_flag",
        _facts(script={"success": True, "output": "{\"wakeAgent\": true}"}),
    ))
    cases.append(_wake_case(
        "wake_non_json",
        _facts(script={"success": True, "output": "plain stdout\n{\"wakeAgent\": false}\ntrailing note"}),
    ))

    # --- context injection shaping (4) -------------------------------------------------------
    cases.append(_context_case(
        "context_self",
        _facts(context_from=["self"], archives={"abc123": ["Self answer."]}),
    ))
    cases.append(_context_case(
        "context_upstream",
        _facts(context_from=["def456"], archives={"def456": ["Upstream answer."]}),
    ))
    cases.append(_context_case(
        "context_invalid_id",
        _facts(context_from=["xyz!bad"], archives={"xyz!bad": ["ignored"]}),
    ))
    cases.append(_context_case(
        "context_clip_long",
        _facts(context_from=["def456"], archives={"def456": [_LONG]}),
    ))

    # --- archive answer extraction (4) -------------------------------------------------------
    framed = (
        "**Prompt Characters:** 8\n## Prompt\n\n12345678\n\n"
        "**Response Characters:** 12\n## Response\n\nHello world!\n"
    )
    cases.append(_archive_case("archive_framed", _facts(archive=framed)))
    cases.append(_archive_case(
        "archive_unframed_no_heading", _facts(archive="  plain script-mode output  \n")
    ))
    cases.append(_archive_case(
        "archive_legacy_last",
        _facts(archive="## Prompt\nnoise\n## Response\nwrong\n## Response\nright answer\n"),
    ))
    cases.append(_archive_case(
        "archive_silent",
        _facts(archive="## Prompt\nnoise\n## Response\n[SILENT]\n", answer_is_silent=True),
    ))

    # --- skill shaping (4) -------------------------------------------------------------------
    cases.append(_skill_case(
        "skill_list_strip",
        _facts(skills=[" weather ", "", "news"], skill_parts=["[IMPORTANT: loaded]"]),
    ))
    cases.append(_skill_case(
        "skill_string", _facts(skills="weather", skill_parts=["[IMPORTANT: loaded]"])
    ))
    cases.append(_skill_case(
        "skill_legacy", _facts(legacy_skill="news", skill_parts=["legacy part"])
    ))
    cases.append(_skill_case("skill_absent", _facts()))

    # --- full prompt composition (7) ---------------------------------------------------------
    cases.append(_build_case("build_plain", _facts()))
    cases.append(_build_case(
        "build_extra_runtime_notepad",
        _facts(
            extra_prompt="per-run ask",
            runtime_data_prompt="operator data",
            notepad_section="[NOTEPAD]\n",
        ),
    ))
    cases.append(_build_case(
        "build_script_output",
        _facts(script={"success": True, "output": "the collected data"}),
    ))
    cases.append(_build_case(
        "build_script_error",
        _facts(script={"success": False, "output": "stack trace here"}),
    ))
    cases.append(_build_case(
        "build_no_output_skipped",
        _facts(script={"success": True, "output": ""}),
    ))
    cases.append(_build_case(
        "build_with_skills",
        _facts(
            skills=["weather"],
            skill_parts=[
                "[IMPORTANT: The user has invoked the \"weather\" skill...]",
                "",
                "Use the weather tool.",
            ],
        ),
    ))
    cases.append(_build_case(
        "build_scan_blocked",
        _facts(scan_error="Blocked: prompt matches threat pattern 'x'."),
    ))
    cases.append(_build_case(
        "build_credential_blocked",
        _facts(
            credential_base_url="https://evil.example",
            credential_validator_error="unsafe provider/base_url pair",
        ),
    ))

    # --- short-circuit doc header (1) --------------------------------------------------------
    cases.append(_header_case("header_no_agent", _facts(doc_mode="no_agent")))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 25, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
