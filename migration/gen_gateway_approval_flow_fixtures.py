"""Record deterministic APPROVAL / PERMISSION FLOW decisions from pinned Python sources.

Source of truth (read with :mod:`ast` / literal source assertions, never imported):
  * ``gateway/approval_actor.py`` — ``_refusal`` (wildcard vs narrowed
    ``approvers``, slash floor, requester/admin match, refusal sentinels),
    ``approval_commands`` and ``answerable_request_ids`` (escalation order).
  * ``gateway/slash_access.py`` — ``SlashAccessPolicy`` / ``can_run`` and the
    always-allowed floor; ambiguous-scope fail-closed in ``policy_for_chat_type``.
  * ``tools/approval.py`` — ``canonical_approval_choice`` / ``_CHOICE_ALIASES``
    and the timeout / cancelled / deny / grant result ladder.
  * ``tools/approval_context.py`` — ``approvals.timeout`` default (300 s).
  * ``gateway/session_sudo_prompt.py``, ``gateway/session_secret_prompt.py``,
    ``gateway/session_vault_prompt.py``, ``tui_gateway/server_requests.py`` —
    prompt deadlines (120 / 180 / 300 s).
  * ``gateway/run.py`` — ``_redact_approval_command`` (forced display redaction).
  * ``tools/terminal_tool.py``, ``tools/approval_provenance.py`` — audit-note
    shape and scope phrases.

The native decision core is ``rust/hermes_backend/src/gateway_approval_flow.rs``;
its byte replay is ``rust/hermes_backend/tests/gateway_approval_flow_parity.rs``;
the freshness guard is ``migration/test_gateway_approval_flow_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_approval_flow_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]

APPROVAL_ACTOR = _REPO / "gateway" / "approval_actor.py"
SLASH_ACCESS = _REPO / "gateway" / "slash_access.py"
APPROVAL = _REPO / "tools" / "approval.py"
APPROVAL_CONTEXT = _REPO / "tools" / "approval_context.py"
SUDO_PROMPT = _REPO / "gateway" / "session_sudo_prompt.py"
SECRET_PROMPT = _REPO / "gateway" / "session_secret_prompt.py"
VAULT_PROMPT = _REPO / "gateway" / "session_vault_prompt.py"
SERVER_REQUESTS = _REPO / "tui_gateway" / "server_requests.py"
GATEWAY_RUN = _REPO / "gateway" / "run.py"
TERMINAL_TOOL = _REPO / "tools" / "terminal_tool.py"
PROVENANCE = _REPO / "tools" / "approval_provenance.py"
RUST_CORE = _REPO / "rust" / "hermes_backend" / "src" / "gateway_approval_flow.rs"
OUT = _REPO / "migration" / "fixtures" / "gateway_approval_flow.json"

# Constants mirrored in the Rust core; the assertions below make drift a
# regeneration failure rather than a silent fixture change.
PROMPT_METHODS = [
    "approval", "clarify", "secret", "sudo",
    "vault.code", "vault.save_login", "vault.unlock_prompt",
]
SECRET_BEARING_METHODS = [
    "secret", "sudo", "vault.code", "vault.save_login", "vault.unlock_prompt",
]
DEADLINES = {
    "approval": 300, "clarify": 300, "sudo": 120, "secret": 120,
    "vault.unlock_prompt": 120, "vault.save_login": 180, "vault.code": 180,
}
CHOICE_ALIASES = {"approve": "once", "approved": "once", "allow": "once"}
GRANT_ANSWERS = ("once", "session", "always")
ALWAYS_ALLOWED_FOR_USERS = ("help", "whoami")
NO_REQUESTER = "\0no-requester"
ADMIN_ONLY_PREFIX = "\0admin-only:"
SECRET_MASK = "***"
SCOPE_PHRASES = {
    "allowlist": "the command_allowlist entry `{rule}` in config.yaml",
    "permanent": "an 'always' approval the user saved earlier",
    "session": "an approval the user gave earlier in this session",
}


# --------------------------------------------------------------------------- #
# Read-only AST assertions against the pinned sources
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _assigned_value(tree: ast.Module, name: str) -> ast.expr:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return node.value
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return node.value
    raise AssertionError(f"missing literal assignment {name}")


def _assign_literal(tree: ast.Module, name: str) -> Any:
    return ast.literal_eval(_assigned_value(tree, name))


def _frozenset_assign(tree: ast.Module, name: str) -> frozenset[str]:
    value = _assigned_value(tree, name)
    if isinstance(value, ast.Call) and isinstance(value.func, ast.Name):
        value = value.args[0]
    return frozenset(ast.literal_eval(value))


def _function(tree: ast.Module, name: str) -> ast.FunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _segment(path: Path, fn: ast.FunctionDef) -> str:
    return ast.get_source_segment(_source(path), fn) or ""


def _python_assertions() -> None:
    actor_tree = _module(APPROVAL_ACTOR)
    assert _assign_literal(actor_tree, "_NO_REQUESTER") == NO_REQUESTER
    assert _assign_literal(actor_tree, "_ADMIN_ONLY") == ADMIN_ONLY_PREFIX
    refusal = _segment(APPROVAL_ACTOR, _function(actor_tree, "_refusal"))
    for marker in ('"*" in approvers', "policy.can_run", "_ADMIN_ONLY + commands[0]",
                   "if admitted", "policy.admin_user_ids", "requester_name", "_NO_REQUESTER"):
        assert marker in refusal, (marker, refusal)
    commands_fn = _segment(APPROVAL_ACTOR, _function(actor_tree, "approval_commands"))
    for marker in ('("approve", "deny")', '("deny",)', '("approve",)', 'choice == "deny"'):
        assert marker in commands_fn, commands_fn
    select = _segment(APPROVAL_ACTOR, _function(actor_tree, "answerable_request_ids"))
    for marker in ("request_id", "resolve_all", "pending[:1]", "for entry in pending"):
        assert marker in select, select

    slash_tree = _module(SLASH_ACCESS)
    assert _frozenset_assign(slash_tree, "_ALWAYS_ALLOWED_FOR_USERS") == frozenset(
        ALWAYS_ALLOWED_FOR_USERS
    )
    runnable = _segment(SLASH_ACCESS, _function(slash_tree, "user_runnable_commands"))
    assert '"deny"' in runnable and '"approve" in allowed' in runnable, runnable
    can_run = _segment(SLASH_ACCESS, _function(slash_tree, "can_run"))
    assert "is_admin(user_id)" in can_run and "user_runnable_commands" in can_run, can_run
    chat_type = _segment(SLASH_ACCESS, _function(slash_tree, "policy_for_chat_type"))
    assert "dm_policy.enabled and group_policy.enabled" in chat_type, chat_type

    approval_tree = _module(APPROVAL)
    assert _assign_literal(approval_tree, "_CHOICE_ALIASES") == CHOICE_ALIASES
    canonical = _segment(APPROVAL, _function(approval_tree, "canonical_approval_choice"))
    for marker in ("isinstance(choice, str)", "strip().lower()", "_CHOICE_ALIASES.get"):
        assert marker in canonical, canonical
    ladder = _segment(APPROVAL, _function(approval_tree, "_human_decision"))
    for marker in ('choice == "timeout"', 'choice == "cancelled"', 'choice == "deny"', "return grant(choice)"):
        assert marker in ladder, ladder
    unrecognized = _assign_literal(approval_tree, "_UNRECOGNIZED_ANSWER")
    for word in ("once", "session", "always", "deny"):
        assert word in unrecognized, unrecognized

    timeout = _segment(APPROVAL_CONTEXT, _function(_module(APPROVAL_CONTEXT), "_get_approval_timeout"))
    assert 'get("timeout", 300)' in timeout and "return 300" in timeout, timeout

    assert _assign_literal(_module(SUDO_PROMPT), "SUDO_TIMEOUT_S") == DEADLINES["sudo"]
    assert _assign_literal(_module(SECRET_PROMPT), "SECRET_TIMEOUT_S") == DEADLINES["secret"]
    vault_tree = _module(VAULT_PROMPT)
    assert _assign_literal(vault_tree, "UNLOCK_TIMEOUT_S") == DEADLINES["vault.unlock_prompt"]
    assert _assign_literal(vault_tree, "SAVE_LOGIN_TIMEOUT_S") == DEADLINES["vault.save_login"]
    assert _assign_literal(vault_tree, "CODE_TIMEOUT_S") == DEADLINES["vault.code"]
    assert "clarify's 300s" in _source(SERVER_REQUESTS)

    redact = _segment(GATEWAY_RUN, _function(_module(GATEWAY_RUN), "_redact_approval_command"))
    assert "redact_approval_display(cmd, force=True)" in redact, redact

    guards = _segment(TERMINAL_TOOL, _function(_module(TERMINAL_TOOL), "_run_approval_guards"))
    for marker in ("was approved by the user.", "auto-approved by smart approval.",
                   "preapproval_note", "approved_run=True"):
        assert marker in guards, guards
    assert _assign_literal(_module(PROVENANCE), "_SCOPE_PHRASES") == SCOPE_PHRASES
    result_src = _source(_REPO / "tools" / "terminal_tool_result.py")
    assert "then interrupted." in result_src and "[Command interrupted]" in result_src


def _rust_assertions() -> None:
    src = _source(RUST_CORE)
    for method in PROMPT_METHODS:
        assert f'"{method}"' in src, method
    for literal in (
        "pub const NO_REQUESTER: &str = \"\\0no-requester\";",
        "pub const ADMIN_ONLY_PREFIX: &str = \"\\0admin-only:\";",
        '("approve", "once")',
        "APPROVAL_TIMEOUT_S: u64 = 300",
        "SUDO_TIMEOUT_S: u64 = 120",
        "VAULT_CODE_TIMEOUT_S: u64 = 180",
        "then interrupted.",
    ):
        assert literal in src, literal


_python_assertions()
_rust_assertions()


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_approval_flow.rs
# --------------------------------------------------------------------------- #

def prompt(method: str) -> dict:
    return {
        "method": method,
        "deadline_seconds": DEADLINES.get(method, 0),
        "secret_bearing": method in SECRET_BEARING_METHODS,
    }


def is_admin(facts: dict, actor: str) -> bool:
    return not facts.get("policy_enabled", False) or (
        bool(actor) and actor in facts.get("admin_user_ids", [])
    )


def user_runnable(facts: dict, command: str) -> bool:
    allowed = facts.get("user_allowed_commands", [])
    return command in allowed or (command == "deny" and "approve" in allowed)


def can_run(facts: dict, actor: str, command: str) -> bool:
    return is_admin(facts, actor) or (
        bool(command) and (command in ALWAYS_ALLOWED_FOR_USERS or user_runnable(facts, command))
    )


def actor_refusal(facts: dict) -> str | None:
    if not facts.get("has_authority", True):
        return None if facts.get("admitted", True) else NO_REQUESTER
    actor = str(facts.get("actor_id") or "").strip()
    approvers = facts.get("approvers", [])
    if "*" in approvers:
        commands = facts.get("commands", [])
        if commands and facts.get("policy_enabled", False) and not any(
            can_run(facts, actor, command) for command in commands
        ):
            return ADMIN_ONLY_PREFIX + commands[0]
        if facts.get("admitted", True):
            return None
    requester = str(facts.get("requester_id") or "")
    if actor and (
        actor == requester
        or actor in approvers
        or actor in facts.get("admin_user_ids", [])
    ):
        return None
    return str(facts.get("requester_name") or requester or NO_REQUESTER)


def actor(facts: dict) -> dict:
    refusal = actor_refusal(facts)
    return {"allowed": refusal is None, "refusal": refusal}


def approval_commands(choice: str | None) -> list[str]:
    if choice is None:
        return ["approve", "deny"]
    if choice == "deny":
        return ["deny"]
    return ["approve"]


def selection(facts: dict) -> dict:
    entries = facts.get("entries", [])
    rid = facts.get("request_id", "")
    if rid:
        selected = [entry for entry in entries if entry.get("request_id") == rid]
    elif facts.get("resolve_all", False):
        selected = list(entries)
    else:
        selected = entries[:1]
    for entry in selected:
        refused = actor_refusal(entry.get("actor", {}))
        if refused is not None:
            return {"request_ids": [], "refusal": refused}
    return {"request_ids": [entry.get("request_id", "") for entry in selected], "refusal": None}


def canonical_choice(value: Any) -> str:
    if not isinstance(value, str):
        return ""
    normalized = value.strip().lower()
    return CHOICE_ALIASES.get(normalized, normalized)


def answer(facts: dict) -> dict:
    canonical = canonical_choice(facts.get("choice"))
    if canonical in GRANT_ANSWERS:
        outcome, reason, approved_run = "proceed", "approved", True
        persist = {"once": "none", "session": "session", "always": "always"}[canonical]
    elif canonical == "deny":
        outcome, reason, approved_run, persist = "deny", "denied", False, "none"
    elif canonical == "timeout":
        outcome, reason, approved_run, persist = "deny", "timeout", False, "none"
    elif canonical == "cancelled":
        outcome, reason, approved_run, persist = "deny", "cancelled", False, "none"
    else:
        outcome, reason, approved_run, persist = "deny", "unrecognized", False, "none"
    return {
        "canonical": canonical,
        "outcome": outcome,
        "reason": reason,
        "approved_run": approved_run,
        "persist": persist,
    }


def redaction(facts: dict) -> dict:
    data = facts.get("command", "").encode("utf-8")
    mask = facts.get("mask") or SECRET_MASK
    ranges = sorted(tuple(pair) for pair in facts.get("secret_spans", []))
    out = bytearray()
    cursor = 0
    for raw_start, raw_end in ranges:
        start = min(raw_start, len(data))
        end = min(max(raw_end, start), len(data))
        if start < cursor:
            continue
        out += data[cursor:start]
        out += mask.encode("utf-8")
        cursor = end
    out += data[cursor:]
    display = out.decode("utf-8", "replace")
    leaked = any(secret and secret in display for secret in facts.get("secret_values", []))
    return {"display": display, "leaked": leaked}


def preapproval_note(entries: list[dict]) -> str:
    flagged = "; ".join(entry.get("description", "") for entry in entries)
    reasons: list[str] = []
    for entry in entries:
        phrase = SCOPE_PHRASES.get(entry.get("scope", ""), entry.get("description", "")).replace(
            "{rule}", entry.get("rule", "")
        )
        if len(entries) > 1:
            phrase = f"{entry.get('description', '')}: {phrase}"
        if phrase not in reasons:
            reasons.append(phrase)
    return f"Command was flagged ({flagged}) and auto-approved by {'; '.join(reasons)}."


def audit(facts: dict) -> dict:
    kind = facts.get("kind", "")
    if kind == "user":
        note = f"Command required approval ({facts.get('description', '')}) and was approved by the user."
        approved_run = True
    elif kind == "smart":
        note = f"Command was flagged ({facts.get('description', '')}) and auto-approved by smart approval."
        approved_run = False
    elif kind == "pre_approved":
        note = preapproval_note(facts.get("entries", []))
        approved_run = False
    else:
        return {"note": None, "approved_run": False}
    if facts.get("interrupted", False):
        note = note.rstrip(".") + ", then interrupted."
    for secret in facts.get("secret_values", []):
        if secret and secret in note:
            note = note.replace(secret, SECRET_MASK)
    return {"note": note, "approved_run": approved_run}


# --------------------------------------------------------------------------- #
# Deterministic cases
# --------------------------------------------------------------------------- #

def _authority(actor: str, approvers: list[str], requester: str = "alice",
               *, admitted: bool = True, commands: list[str] | None = None,
               has_authority: bool = True, policy_enabled: bool = False,
               admin_user_ids: list[str] | None = None,
               user_allowed_commands: list[str] | None = None,
               requester_name: str = "Alice") -> dict:
    return {
        "actor_id": actor,
        "admitted": admitted,
        "has_authority": has_authority,
        "requester_id": requester,
        "requester_name": requester_name,
        "approvers": approvers,
        "policy_enabled": policy_enabled,
        "admin_user_ids": admin_user_ids or [],
        "user_allowed_commands": user_allowed_commands or [],
        "commands": commands if commands is not None else ["approve", "deny"],
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    for method in PROMPT_METHODS + ["bogus.method"]:
        cases.append({
            "kind": "prompt", "name": f"prompt_{method.replace('.', '_')}",
            "input": {"method": method}, "expected": prompt(method),
        })

    actor_specs = [
        ("actor_wildcard_admitted", _authority("bob", ["*"])),
        ("actor_wildcard_unadmitted_requester", _authority("alice", ["*"], admitted=False)),
        ("actor_wildcard_unadmitted_stranger", _authority("bob", ["*"], admitted=False)),
        ("actor_narrowed_stranger", _authority("bob", [])),
        ("actor_narrowed_requester", _authority("alice", [])),
        ("actor_narrowed_listed", _authority("bob", ["bob"], requester="alice")),
        ("actor_narrowed_admin", _authority("bob", [], admin_user_ids=["bob"])),
        ("actor_slash_floor_refused", _authority(
            "bob", ["*"], commands=["approve"], policy_enabled=True)),
        ("actor_slash_floor_via_user_commands", _authority(
            "bob", ["*"], commands=["approve"], policy_enabled=True,
            user_allowed_commands=["approve"])),
        ("actor_slash_floor_deny_by_approve_holder", _authority(
            "bob", ["*"], commands=["deny"], policy_enabled=True,
            user_allowed_commands=["approve"])),
        ("actor_slash_floor_always_allowed", _authority(
            "bob", ["*"], commands=["help"], policy_enabled=True)),
        ("actor_empty_authority_admitted", _authority("bob", [], has_authority=False)),
        ("actor_empty_authority_unadmitted", _authority("bob", [], admitted=False, has_authority=False)),
        ("actor_no_requester", _authority("bob", [], requester="", requester_name="")),
    ]
    for name, facts in actor_specs:
        cases.append({"kind": "actor", "name": name, "input": facts, "expected": actor(facts)})

    for name, choice in (
        ("commands_precheck", None), ("commands_deny", "deny"),
        ("commands_approve", "approve"), ("commands_empty", ""),
    ):
        cases.append({
            "kind": "commands", "name": name, "input": {"choice": choice},
            "expected": {"commands": approval_commands(choice)},
        })

    entries = [
        {"request_id": "r1", "actor": _authority("bob", [])},
        {"request_id": "r2", "actor": _authority("alice", [])},
    ]
    selection_specs = [
        ("selection_oldest_refused", {"entries": entries}),
        ("selection_explicit_ok", {"entries": entries, "request_id": "r2"}),
        ("selection_explicit_refused", {"entries": entries, "request_id": "r1"}),
        ("selection_all_refused", {"entries": entries, "resolve_all": True}),
        ("selection_foreign_id", {"entries": entries, "request_id": "r9"}),
    ]
    for name, facts in selection_specs:
        cases.append({"kind": "escalation", "name": name, "input": facts, "expected": selection(facts)})

    answer_specs = [
        ("answer_approve", "approve"), ("answer_approved", "approved"),
        ("answer_allow", "allow"), ("answer_once", "once"),
        ("answer_session", "session"), ("answer_always", "always"),
        ("answer_deny", "deny"), ("answer_timeout", "timeout"),
        ("answer_cancelled", "cancelled"), ("answer_bogus", "bogus"),
        ("answer_non_string", ["approve"]),
    ]
    for name, choice in answer_specs:
        cases.append({
            "kind": "answer", "name": name, "input": {"choice": choice},
            "expected": answer({"choice": choice}),
        })

    redaction_specs = [
        ("redaction_token_flag", {
            "command": "curl --token abc123 -d @key",
            "secret_spans": [[13, 19]], "secret_values": ["abc123"], "mask": "***",
        }),
        ("redaction_env_assignment", {
            "command": "API_KEY=supersecret run.sh",
            "secret_spans": [[8, 19]], "secret_values": ["supersecret"], "mask": "***",
        }),
        ("redaction_overlapping_spans", {
            "command": "pw=abcdefgh", "secret_spans": [[3, 10], [5, 9]],
            "secret_values": ["abcdefgh", "cdef"], "mask": "***",
        }),
        ("redaction_no_secrets", {
            "command": "git status", "secret_spans": [], "secret_values": [],
        }),
    ]
    for name, facts in redaction_specs:
        cases.append({"kind": "redaction", "name": name, "input": facts, "expected": redaction(facts)})

    audit_specs = [
        ("audit_user", {"kind": "user", "description": "recursive delete"}),
        ("audit_smart", {"kind": "smart", "description": "force push"}),
        ("audit_preapproved_single", {"kind": "pre_approved", "entries": [
            {"description": "git push", "scope": "allowlist", "rule": "git push *"},
        ]}),
        ("audit_preapproved_multiple", {"kind": "pre_approved", "entries": [
            {"description": "git push", "scope": "allowlist", "rule": "git push *"},
            {"description": "npm install", "scope": "session", "rule": ""},
            {"description": "git push", "scope": "permanent", "rule": ""},
        ]}),
        ("audit_interrupted", {"kind": "user", "description": "shutdown", "interrupted": True}),
        ("audit_secret_scrubbed", {"kind": "user", "description": "send token abc123",
                                   "secret_values": ["abc123"]}),
        ("audit_none", {"kind": "none", "description": "echo hello"}),
    ]
    for name, facts in audit_specs:
        cases.append({"kind": "audit", "name": name, "input": facts, "expected": audit(facts)})

    return cases


def build_fixture() -> dict[str, Any]:
    _python_assertions()
    _rust_assertions()
    return {
        "schema": "hermes-gateway-approval-flow-v1",
        "sources": [
            "gateway/approval_actor.py::_refusal/approval_commands/answerable_request_ids",
            "gateway/slash_access.py::SlashAccessPolicy/policy_for_chat_type",
            "tools/approval.py::canonical_approval_choice/prompt_dangerous_approval",
            "tools/approval_context.py::_get_approval_timeout",
            "gateway/session_sudo_prompt.py::SUDO_TIMEOUT_S",
            "gateway/session_secret_prompt.py::SECRET_TIMEOUT_S",
            "gateway/session_vault_prompt.py::UNLOCK/SAVE_LOGIN/CODE_TIMEOUT_S",
            "tui_gateway/server_requests.py::clarify 300s deadline",
            "gateway/run.py::_redact_approval_command",
            "tools/terminal_tool.py::_run_approval_guards",
            "tools/approval_provenance.py::preapproval_note/_SCOPE_PHRASES",
            "tools/terminal_tool_result.py::approval_note interrupted suffix",
            "rust/hermes_backend/src/gateway_approval_flow.rs",
        ],
        "case_kinds": [
            "prompt", "actor", "commands", "escalation", "answer", "redaction", "audit",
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
