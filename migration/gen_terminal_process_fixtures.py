"""Record deterministic `terminal` / `process_manage` outputs from the pinned Python.

No live subprocess is spawned and no user state is read. Every execution seam is
replaced by a fake that returns a canned result, so the recorded bytes are stable
across hosts. The two layers recorded here are the ones the native handler ports:

* terminal — ``finalize_foreground_result`` (foreground result shape) and
  ``spawn_background_process`` (session_id spawn shape) with the guard, hook,
  redaction, truncation, hint and verification seams stubbed out.
* process_manage — ``_handle_process`` dispatch with the process registry replaced
  by an in-memory fake.

Schemas come from ``model_tools.get_tool_definitions(skip_tool_search_assembly=True)``:
`process_manage` is deferred behind the tool_search bridge in the default assembly,
so the raw catalog is required to see its real schema.

Run with the pinned test python:
  <test python> migration/gen_terminal_process_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
import sys

sys.path.insert(0, str(_REPO))

import agent.delegation_context as delegation_context
import agent.redact as redact_mod
import model_tools
import tools.ansi_strip as ansi_strip
import tools.terminal_tool as tt
import tools.terminal_tool_background as tbg
import tools.terminal_tool_result as ttr
from tools import process_registry as pr
from tools.process_registry import _not_found

OUT = _REPO / "migration" / "fixtures" / "terminal_process.json"

_FIXTURE_CWD = "/tmp/hermes_tp_fixture"
_SESSION_ID = "proc_ab12cd34"


class _FakeProcSession:
    """The subset of ProcessSession that spawn_background_process reads."""

    id = _SESSION_ID
    pid = 4242
    cwd = _FIXTURE_CWD
    watcher_platform = None
    notify_on_complete = False
    watch_patterns = None
    completion_output_chars = 0
    parent_session_id = "fixture-parent"


def _passthrough_output(command, output, returncode, task_id, env_type):
    return output


def _identity_truncate(output):
    return output


def _no_sudo(command, output, env_type):
    return output, False, False


def _no_hint(command, returncode, output, exit_note):
    return None


def _no_evidence(*args, **kwargs):
    return None


def _redact_identity(text, command=None, **kwargs):
    return text


def _strip_identity(text):
    return text


def _foreground(command, raw):
    """Call the real Python finalizer with all side-effecting seams stubbed."""
    with (
        patch.object(ttr, "_sudo_annotations", _no_sudo),
        patch.object(ttr, "_apply_output_transform_hook", _passthrough_output),
        patch.object(ttr, "_truncate_head_tail", _identity_truncate),
        patch.object(ttr, "_failure_hint", _no_hint),
        patch.object(ttr, "_verification_evidence", _no_evidence),
        patch.object(redact_mod, "redact_terminal_output", _redact_identity),
        patch.object(ansi_strip, "strip_ansi", _strip_identity),
    ):
        return ttr.finalize_foreground_result(
            command=command,
            result={"output": raw["output"], "returncode": raw["returncode"]},
            env=object(),
            env_type="local",
            effective_task_id="fixture",
            task_id=None,
            session_id=None,
            session_key="fixture-session",
            workdir=None,
            command_cwd=_FIXTURE_CWD,
            approval_note=None,
        )


def _background(command, notify: bool):
    """Call the real spawn serializer with only the executor faked."""

    def fake_spawn(_registry, **_kwargs):
        return _FakeProcSession()

    def no_watcher(_registry, _session, _session_key):
        return None

    def async_passthrough(_session, _result_data, notify_on_complete, watch_patterns):
        return notify_on_complete, watch_patterns

    def resolve_cwd(**_kwargs):
        return _FIXTURE_CWD

    with (
        patch.object(tbg, "_spawn", fake_spawn),
        patch.object(tbg, "_register_completion_watcher", no_watcher),
        patch.object(tbg, "_apply_async_support", async_passthrough),
        patch.object(tt, "_resolve_command_cwd", resolve_cwd),
        patch.object(delegation_context, "is_delegated_child_context", lambda: False),
    ):
        return tbg.spawn_background_process(
            command=command,
            env=object(),
            env_type="local",
            effective_task_id="fixture",
            task_id=None,
            session_key="fixture-session",
            workdir=None,
            cwd=_FIXTURE_CWD,
            effective_pty=False,
            notify_on_complete=notify,
            watch_patterns=None,
            approval_note=None,
            pty_disabled_reason=None,
        )


def _process(args, raw):
    """Call the real `_handle_process` with the registry replaced by fakes."""
    with (
        patch.object(pr.process_registry, "list_sessions", lambda **_kw: []),
        patch.object(pr.process_registry, "get", lambda _sid: None),
        patch.object(pr.process_registry, "poll", lambda sid, acknowledge=False: raw),
        patch("tools.process_registry_access.caller_session_key", lambda: None),
        patch("tools.process_registry_access.resolve_actionable", lambda sid, _tid: (True, sid)),
        patch("tools.process_registry_wait_policy.apply_wait_poll_policy", lambda action, sid, result: result),
    ):
        return pr._handle_process(args)


def main() -> None:
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {
        item["name"]: item
        for item in functions
        if item["name"] in ("terminal", "process_manage")
    }
    assert set(schemas) == {"terminal", "process_manage"}, sorted(schemas)

    cases = []

    simple_raw = {"output": "hello\n", "returncode": 0}
    cases.append({
        "name": "terminal_simple_output",
        "tool": "terminal",
        "args": {"command": "echo hello"},
        "raw": simple_raw,
        "expected": _foreground("echo hello", simple_raw),
    })

    nonzero_raw = {"output": "", "returncode": 1}
    cases.append({
        "name": "terminal_nonzero_exit",
        "tool": "terminal",
        "args": {"command": "grep -r needle ."},
        "raw": nonzero_raw,
        "expected": _foreground("grep -r needle .", nonzero_raw),
    })

    background_raw = {"session_id": _SESSION_ID, "pid": 4242, "cwd": _FIXTURE_CWD}
    cases.append({
        "name": "terminal_background_session",
        "tool": "terminal",
        "args": {"command": "sleep 60", "background": True, "notify": True},
        "raw": background_raw,
        "expected": _background("sleep 60", True),
    })

    list_raw = {"processes": []}
    cases.append({
        "name": "process_list_empty",
        "tool": "process_manage",
        "args": {"action": "list"},
        "raw": list_raw,
        "expected": _process({"action": "list"}, list_raw),
    })

    cases.append({
        "name": "process_invalid_action",
        "tool": "process_manage",
        "args": {"action": "bogus"},
        "raw": None,
        "expected": _process({"action": "bogus"}, None),
    })

    missing_raw = _not_found("proc_missing")
    cases.append({
        "name": "process_unknown_id",
        "tool": "process_manage",
        "args": {"action": "poll", "session_id": "proc_missing"},
        "raw": missing_raw,
        "expected": _process({"action": "poll", "session_id": "proc_missing"}, missing_raw),
    })

    assert len(cases) == 6
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"schemas": schemas, "cases": cases}, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
