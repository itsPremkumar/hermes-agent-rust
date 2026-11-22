"""Record deterministic approval-policy decisions from the pinned Python sources.

This is the fixture source for the pure F8 approval/permission policy ported to
``rust/hermes_backend/src/approval_policy.rs``. It freezes only decision shapes:

* mode names / normalization — imports the real ``VALID_APPROVAL_MODES`` from
  ``hermes_cli.approval_mode`` and the real ``_normalize_approval_mode`` from
  ``tools.approval_context`` (the YAML-1.1 bool alias included); the wider
  ``_binary_approval_mode`` alias set is inlined with a citation because that
  helper reads config instead of taking a value;
* verdicts / exit codes — imports the real ``EXIT_*`` and ``_VERDICT_EXIT``
  from ``hermes_cli.approvals_test``;
* classification — no single Python function is pure, so the seven-gate order
  of ``approvals_test.evaluate_command`` is inlined over injected facts. Every
  detector outcome is supplied by the case; nothing here scans a command;
* batch grouping — the ``groupby(calls, key=is_terminal)`` of
  ``agent.terminal_approval_batch.terminal_approval_runs`` plus its all-terminal
  / unique-id eligibility gate, inlined (the real function needs a live agent);
* suggestions — imports the real ``derive_glob``, ``is_unsafe_class`` and
  ``build_proposals`` from ``hermes_cli.approvals_suggest``; commands are kept
  free of home paths and credentials so normalization / redaction are no-ops
  and the recorded proposals are machine-independent.

Writes ``migration/fixtures/approval_policy.json``. The Python freshness guard
is ``migration/test_approval_policy_parity.py``; the Rust replay is
``rust/hermes_backend/tests/approval_policy_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_approval_policy_fixtures.py
"""

from __future__ import annotations

import json
import sys
from itertools import groupby
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli.approval_mode import VALID_APPROVAL_MODES  # noqa: E402
from hermes_cli.approvals_suggest import (  # noqa: E402
    derive_glob,
    is_unsafe_class,
    build_proposals,
)
from hermes_cli.approvals_test import (  # noqa: E402
    EXIT_ALLOW,
    EXIT_ASK,
    EXIT_DENY,
    EXIT_USAGE,
    _VERDICT_EXIT,
)
from tools.approval_context import _normalize_approval_mode  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "approval_policy.json"

# The literals below must mirror the Rust constants; the assertions in
# _verify_python_constants() make any drift a regeneration failure, not a
# silent fixture change.
BINARY_APPROVE_ALIASES = {"approve", "off", "allow", "yes"}
VERDICT_ORDER = (
    "allow",
    "ask-approval",
    "hardline-deny",
    "user-deny",
    "scan-incomplete-deny",
)
EXPECTED_VERDICT_EXIT = {
    "allow": 0,
    "ask-approval": 2,
    "hardline-deny": 3,
    "user-deny": 3,
    "scan-incomplete-deny": 3,
}

POLICY_DEFAULTS: dict[str, Any] = {
    "container_guards_skipped": False,
    "container_deny": None,
    "hardline": None,
    "sudo_stdin": None,
    "user_deny": None,
    "scan_incomplete": False,
    "bypass": False,
    "allowlisted": False,
    "dangerous": None,
}

ACTION_OF_VERDICT = {
    "allow": "allow",
    "ask-approval": "ask",
    "hardline-deny": "deny",
    "user-deny": "deny",
    "scan-incomplete-deny": "deny",
}


# ---- verbatim pure models (mirrors of the Rust helpers) ----------------------

def _verify_python_constants() -> None:
    """Fail loudly if the pinned Python vocabulary differs from the port."""
    assert VALID_APPROVAL_MODES == ("manual", "smart", "off")
    assert (EXIT_ALLOW, EXIT_USAGE, EXIT_ASK, EXIT_DENY) == (0, 1, 2, 3)
    assert _VERDICT_EXIT == EXPECTED_VERDICT_EXIT
    assert tuple(_VERDICT_EXIT) == VERDICT_ORDER
    assert BINARY_APPROVE_ALIASES == {"approve", "off", "allow", "yes"}


def _strict_mode(raw: str) -> str | None:
    """run_approval_mode_command: strip().lower(), unknown -> usage error."""
    requested = (raw or "").strip().lower()
    return requested if requested in VALID_APPROVAL_MODES else None


def _binary_mode(raw: str) -> str:
    """_binary_approval_mode's value test (skipping its config read)."""
    value = (raw or "").strip().lower()
    return "approve" if value in BINARY_APPROVE_ALIASES else "deny"


def _verdict_from_exit_code(code: int) -> str | None:
    """Invert _VERDICT_EXIT; three deny names share 3, first wins."""
    if code == EXIT_USAGE:
        return "usage"
    for verdict, exit_code in _VERDICT_EXIT.items():
        if exit_code == code:
            return verdict
    return None


def _policy(**overrides: Any) -> dict[str, Any]:
    facts = dict(POLICY_DEFAULTS)
    facts.update(overrides)
    return facts


def _decide(verdict: str, reason: str, rule: str | None = None) -> dict[str, Any]:
    text = f"{reason}|{rule}" if rule is not None else reason
    return {
        "action": ACTION_OF_VERDICT[verdict],
        "verdict": verdict,
        "reason": text,
        "rule": rule,
    }


def _classify(tool_name: str, call: dict[str, Any], facts: dict[str, Any]) -> dict[str, Any]:
    """Pure gate order of hermes_cli.approvals_test.evaluate_command."""
    if tool_name.strip() != "terminal":
        return _decide("allow", "non-terminal")
    if facts["container_guards_skipped"]:
        if facts["container_deny"] is not None:
            return _decide("user-deny", "user-deny", facts["container_deny"])
        return _decide("allow", "container-skip")
    if facts["hardline"] is not None:
        return _decide("hardline-deny", "hardline-deny", facts["hardline"])
    if facts["sudo_stdin"] is not None:
        return _decide("hardline-deny", "sudo-stdin", facts["sudo_stdin"])
    if facts["user_deny"] is not None:
        return _decide("user-deny", "user-deny", facts["user_deny"])
    if facts["bypass"]:
        if facts["scan_incomplete"]:
            return _decide("scan-incomplete-deny", "scan-incomplete-deny")
        return _decide("allow", "bypass")
    if not facts["scan_incomplete"] and facts["allowlisted"]:
        return _decide("allow", "allowlist")
    if facts["dangerous"] is not None:
        return _decide("ask-approval", "dangerous", facts["dangerous"])
    return _decide("allow", "default")


def _call(name: str, call_id: str, command: str = "", env_type: str = "local",
          parse_error: bool = False, has_host_access: bool = False) -> dict[str, Any]:
    return {
        "name": name,
        "parse_error": parse_error,
        "call_id": call_id,
        "command": command,
        "env_type": env_type,
        "has_host_access": has_host_access,
    }


def _is_terminal(call: dict[str, Any]) -> bool:
    return call["name"] == "terminal" and not call["parse_error"]


def _group(calls: list[dict[str, Any]]) -> list[list[str]]:
    """terminal_approval_runs: groupby consecutive terminal / non-terminal."""
    return [[call["call_id"] for call in run] for _, run in groupby(calls, key=_is_terminal)]


def _eligible(calls: list[dict[str, Any]]) -> bool:
    """terminal_approval_batch's all-terminal / unique-id gate."""
    if len(calls) < 2 or not all(_is_terminal(call) for call in calls):
        return False
    ids = [call["call_id"].strip() for call in calls]
    return all(ids) and len(set(ids)) == len(ids)


def _proposal_json(proposal: Any) -> dict[str, Any]:
    return {
        "pattern": proposal.pattern,
        "kind": proposal.kind,
        "count": proposal.count,
        "classes": sorted(proposal.classes),
        "examples": proposal.examples,
    }


# ---- deterministic cases -----------------------------------------------------

def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    cases.append({
        "kind": "mode", "name": "mode_manual", "raw": "manual",
        "strict": "manual", "lenient": _normalize_approval_mode("manual"),
    })
    cases.append({
        "kind": "mode", "name": "mode_smart_normalized", "raw": " SMART ",
        "strict": "smart", "lenient": _normalize_approval_mode(" SMART "),
    })
    cases.append({
        "kind": "mode", "name": "mode_off", "raw": "off",
        "strict": "off", "lenient": _normalize_approval_mode("off"),
    })
    cases.append({
        "kind": "mode", "name": "mode_unknown_strict", "raw": "auto",
        "strict": None, "lenient": _normalize_approval_mode("auto"),
    })
    cases.append({
        "kind": "mode", "name": "mode_empty_strict", "raw": "   ",
        "strict": None, "lenient": _normalize_approval_mode("   "),
    })
    cases.append({
        "kind": "mode_bool", "name": "mode_bool_aliases",
        "probes": [
            {"value": False, "expected": _normalize_approval_mode(False)},
            {"value": True, "expected": _normalize_approval_mode(True)},
        ],
    })
    cases.append({
        "kind": "binary_mode", "name": "binary_mode_aliases",
        "probes": [
            {"raw": raw, "expected": _binary_mode(raw)}
            for raw in (" approve ", "OFF", "allow", "YES", "manual", "smart", "", "bogus")
        ],
    })
    cases.append({
        "kind": "verdict_map", "name": "verdict_exit_map",
        "verdicts": [
            {"verdict": verdict, "exit_code": code}
            for verdict, code in _VERDICT_EXIT.items()
        ] + [{"verdict": "usage", "exit_code": EXIT_USAGE}],
    })
    cases.append({
        "kind": "verdict_from_code", "name": "verdict_from_exit_code",
        "probes": [
            {"code": code, "expected": _verdict_from_exit_code(code)}
            for code in (0, 1, 2, 3, 7)
        ],
    })

    classify_specs = [
        (
            "classify_default_allow", "terminal", "echo hello", {},
        ),
        (
            "classify_non_terminal", "read_file", "echo hello",
            {"dangerous": "dangerous pattern", "bypass": False},
        ),
        (
            "classify_container_skip", "terminal", "echo hello",
            {"container_guards_skipped": True},
        ),
        (
            "classify_container_user_deny", "terminal", "echo hello",
            {"container_guards_skipped": True, "container_deny": "deny-*"},
        ),
        (
            "classify_hardline", "terminal", "rm -rf /",
            {"bypass": True, "hardline": "recursive delete", "dangerous": "dangerous pattern"},
        ),
        (
            "classify_sudo_stdin", "terminal", "sudo -i",
            {"sudo_stdin": "sudo stdin guard"},
        ),
        (
            "classify_user_deny_before_bypass", "terminal", "echo hello",
            {"bypass": True, "user_deny": "echo*"},
        ),
        (
            "classify_bypass_scan_incomplete", "terminal", "echo hello",
            {"bypass": True, "scan_incomplete": True, "allowlisted": True},
        ),
        (
            "classify_bypass_allow", "terminal", "echo hello",
            {"bypass": True, "dangerous": "dangerous pattern"},
        ),
        (
            "classify_allowlist", "terminal", "echo hello",
            {"allowlisted": True},
        ),
        (
            "classify_dangerous_ask", "terminal", "git push --force",
            {"dangerous": "force push"},
        ),
    ]
    for name, tool_name, command, overrides in classify_specs:
        facts = _policy(**overrides)
        cases.append({
            "kind": "classify", "name": name,
            "tool_name": tool_name,
            "call": {"command": command, "env_type": "local"},
            "policy": facts,
            "expected": _classify(tool_name, {"command": command}, facts),
        })

    batch_calls = [
        _call("terminal", "a", "echo a"),
        _call("terminal", "b", "echo b"),
        _call("read_file", "c"),
        _call("terminal", "d", "echo d"),
        _call("terminal", "e", "echo e", parse_error=True),
        _call("terminal", "f", "echo f"),
    ]
    cases.append({
        "kind": "batch", "name": "batch_grouping",
        "calls": batch_calls,
        "expected_groups": _group(batch_calls),
    })
    cases.append({
        "kind": "batch_eligible", "name": "batch_eligibility",
        "probes": [
            {
                "calls": [batch_calls[0], batch_calls[1]], "expected": True,
            },
            {
                "calls": [batch_calls[0], batch_calls[2]], "expected": False,
            },
            {
                "calls": [batch_calls[0], batch_calls[0]], "expected": False,
            },
            {
                "calls": [batch_calls[0]], "expected": False,
            },
        ],
    })

    suggest_records = [
        ("git push origin main", "push to remote"),
        ("git push origin develop", "push to remote"),
        ("git status", "show status"),
        ("npm install foo", "install package"),
        ("rm -rf tmp", "recursive delete"),
        ("git push && echo ok", "compound push"),
    ]
    cases.append({
        "kind": "suggest", "name": "suggest_glob_ranking",
        "records": [{"command": cmd, "description": desc} for cmd, desc in suggest_records],
        "existing": [], "min_count": 2, "limit": 20,
        "expected": [
            _proposal_json(p) for p in build_proposals(suggest_records, min_count=2, limit=20)
        ],
        "derive_probes": [
            {"command": cmd, "expected": derive_glob(cmd)}
            for cmd in ("git push origin main", "python -m pytest", "git push && echo ok", "rm -rf tmp")
        ],
        "unsafe_class_probes": [
            {"description": desc, "expected": is_unsafe_class(desc)}
            for desc in ("push to remote", "recursive delete", "kill all processes", "system config")
        ],
    })
    cases.append({
        "kind": "suggest", "name": "suggest_class_and_exclusions",
        "records": [
            {"command": "git push && echo ok", "description": "compound push"},
            {"command": "git push && echo done", "description": "compound push"},
            {"command": "dd if=/dev/zero of=disk", "description": "writable disk"},
            {"command": "git status", "description": "show status"},
        ],
        "existing": ["show status"], "min_count": 1, "limit": 5,
        "expected": [
            _proposal_json(p)
            for p in build_proposals(
                [(r["command"], r["description"]) for r in [
                    {"command": "git push && echo ok", "description": "compound push"},
                    {"command": "git push && echo done", "description": "compound push"},
                    {"command": "dd if=/dev/zero of=disk", "description": "writable disk"},
                    {"command": "git status", "description": "show status"},
                ]],
                existing={"show status"}, min_count=1, limit=5,
            )
        ],
    })

    return cases


def build_fixture() -> dict[str, Any]:
    _verify_python_constants()
    return {
        "schema": "hermes-approval-policy-v1",
        "sources": [
            "hermes_cli/approval_mode.py",
            "tools/approval_context.py::_normalize_approval_mode/_binary_approval_mode",
            "hermes_cli/approvals_test.py::evaluate_command/_VERDICT_EXIT",
            "agent/terminal_approval_batch.py::terminal_approval_runs",
            "hermes_cli/approvals_suggest.py::build_proposals/derive_glob/is_unsafe_class",
        ],
        "cases": build_cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    kinds: dict[str, int] = {}
    for case in fixture["cases"]:
        kinds[case["kind"]] = kinds.get(case["kind"], 0) + 1
    print(f"wrote {OUT}: {len(fixture['cases'])} cases ({kinds})")


if __name__ == "__main__":
    main()
