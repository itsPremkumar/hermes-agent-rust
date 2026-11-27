"""Record deterministic SAFE-TOOL-EXECUTION policy decisions from the pinned Python sources.

Source of truth (read with :mod:`ast`, never imported):
  * `tools/terminal_tool.py` — `_plan_execution` command/timeout/cwd validation,
    `_run_approval_guards`, `FOREGROUND_MAX_TIMEOUT`, `_get_env_config`.
  * `tools/terminal_tool_guards.py` — `_validate_workdir` char allowlist.
  * `tools/environments/local.py` + `local_env_policy.py` — secret scrubbing,
    `_HERMES_FORCE_` unwrapping, `_is_hermes_internal_secret` dynamic names.
  * `tools/tool_output_limits.py` + `tool_output_truncate.py` — output cap and 40/60 notice.
  * `tools/registry.py` — `check_fn` gating and profile-scoped availability.
  * `gateway/session_controls.py`, `session_server_requests.py`, `session_sudo_prompt.py` —
    approval/sudo/clarify capability and fail-closed answer rules.

The native decision core is `rust/hermes_backend/src/gateway_tool_exec.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_tool_exec_parity.rs`; the freshness guard is
`migration/test_gateway_tool_exec_parity.py`.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_tool_exec_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_TERMINAL = _REPO / "tools" / "terminal_tool.py"
_GUARDS = _REPO / "tools" / "terminal_tool_guards.py"
_LOCAL = _REPO / "tools" / "environments" / "local.py"
_LOCAL_POLICY = _REPO / "tools" / "environments" / "local_env_policy.py"
_LIMITS = _REPO / "tools" / "tool_output_limits.py"
_TRUNCATE = _REPO / "tools" / "tool_output_truncate.py"
_REGISTRY = _REPO / "tools" / "registry.py"
_CONTROLS = _REPO / "gateway" / "session_controls.py"
_REQUESTS = _REPO / "gateway" / "session_server_requests.py"
_SUDO = _REPO / "gateway" / "session_sudo_prompt.py"
_BRIDGED = _REPO / "gateway" / "bridged_env.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_tool_exec.json"

# Field order is the wire/replay order and must match the Rust struct declarations.
FACT_KEYS = (
    "tool", "args", "command", "command_type", "command_bearing", "cwd", "allowed_root",
    "allow_commands", "deny_commands", "background", "timeout", "default_timeout",
    "max_foreground_timeout", "output_byte_cap", "output_bytes", "env",
    "env_keys_to_strip", "env_unwrap_force", "capabilities", "needs", "answers",
    "toolset_enabled", "check_fn_ok", "profile_scope", "teardown_action",
    "process_owned_by_session", "force",
)
RESULT_FIELDS = (
    "action", "deny_reason", "reason_detail", "tool", "cwd", "effective_timeout_s",
    "promoted_to_background", "output_plan", "env_projection", "approval", "teardown",
    "profile_scope",
)
ENV_KEYS = ("key", "value")
OUTPUT_KEYS = (
    "cap_bytes", "total_bytes", "truncated", "head_bytes", "tail_bytes", "omitted_bytes",
    "notice",
)
CAP_KEYS = ("approval", "sudo", "clarify")
ANSWER_KEYS = ("approval", "sudo_password", "clarify_answer")
PROMPT_KEYS = ("kind", "capability_present", "answered", "satisfied", "timeout_s")
APPROVAL_KEYS = ("needed", "prompts", "note")
TEARDOWN_KEYS = ("action", "allowed", "reason")
CAPABILITY_KINDS = ("approval", "sudo", "clarify")
TEARDOWN_ACTIONS = ("none", "kill", "force_kill", "close")
APPROVAL_ANSWERS = ("approved", "denied", "pending")


# --------------------------------------------------------------------------- #
# ast readers — read the real shapes, never import the modules
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assign_literal(tree: ast.Module, name: str) -> Any:
    return ast.literal_eval(_assign_value(tree, name))


def _call_arg_where(
    tree: ast.Module, callee: str, *, first: Any, index: int
) -> Any:
    """Read arg[index] of the `callee(...)` call whose arg[0] equals `first`."""
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
            if node.func.id == callee and len(node.args) > index:
                if ast.literal_eval(node.args[0]) == first:
                    return ast.literal_eval(node.args[index])
    raise AssertionError(f"missing {callee} call with arg[0]={first!r}")


def _frozenset_literal(tree: ast.Module, name: str) -> frozenset:
    value = _assign_value(tree, name)
    if isinstance(value, ast.Call) and value.args:
        return frozenset(ast.literal_eval(value.args[0]))
    raise AssertionError(f"not a frozenset assignment: {name}")


def _func(tree: ast.Module, name: str) -> ast.FunctionDef | ast.AsyncFunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _func_strings(tree: ast.Module, name: str) -> set[str]:
    return {
        node.value
        for node in ast.walk(_func(tree, name))
        if isinstance(node, ast.Constant) and isinstance(node.value, str)
    }


def _return_dict(tree: ast.Module, name: str) -> ast.Dict:
    for node in ast.walk(_func(tree, name)):
        if isinstance(node, ast.Return) and isinstance(node.value, ast.Dict):
            return node.value
    raise AssertionError(f"{name} has no returned dict literal")


def _joined_template(tree: ast.Module, name: str) -> str:
    ret = _func(tree, name).body[-1]
    assert isinstance(ret, ast.Return) and isinstance(ret.value, ast.JoinedStr), name
    return "".join(
        piece.value
        for piece in ret.value.values
        if isinstance(piece, ast.Constant) and isinstance(piece.value, str)
    )


def _import_time_assertions() -> dict[str, Any]:
    terminal = _module(_TERMINAL)
    guards = _module(_GUARDS)
    policy = _module(_LOCAL_POLICY)
    limits = _module(_LIMITS)
    truncate = _module(_TRUNCATE)
    registry = _module(_REGISTRY)
    controls = _module(_CONTROLS)
    requests = _module(_REQUESTS)
    sudo = _module(_SUDO)

    # terminal_tool: hard cap, default timeout, guard floor.
    cap = _call_arg_where(
        terminal, "_safe_parse_import_env",
        first="TERMINAL_MAX_FOREGROUND_TIMEOUT", index=1,
    )
    assert cap == 600, cap
    config = _return_dict(terminal, "_get_env_config")
    timeout_literal = None
    for key, value in zip(config.keys, config.values):
        if isinstance(key, ast.Constant) and key.value == "timeout":
            assert isinstance(value, ast.Call) and isinstance(value.func, ast.Name)
            assert value.func.id == "_parse_env_var"
            timeout_literal = ast.literal_eval(value.args[1])
    assert timeout_literal == "180", timeout_literal
    guard_floor = _assign_literal(terminal, "_PRE_EXEC_GUARD_MIN_TIMEOUT_S")
    assert guard_floor == 30, guard_floor

    # Terminal schema advertises exactly the args this core models.
    properties = None
    for node in ast.walk(_assign_value(terminal, "TERMINAL_SCHEMA")):
        if isinstance(node, ast.Dict) and any(
            isinstance(key, ast.Constant) and key.value == "command" for key in node.keys
        ):
            props = {key.value for key in node.keys if isinstance(key, ast.Constant)}
            if properties is None or len(props) > len(properties):
                properties = props
    assert properties is not None
    assert {"command", "background", "timeout", "workdir", "pty", "notify",
            "heartbeat", "persist_on_release"} <= properties, properties

    # Workdir allowlist (defense-in-depth before the shell quote).
    safe_chars = _frozenset_literal(guards, "_WORKDIR_SAFE_ASCII_CHARS")
    assert safe_chars == frozenset('/\\:_-.~ +@=,'), safe_chars

    # Env sanitizer: force prefix + dynamic internal-secret names.
    force_prefix = _assign_literal(policy, "_HERMES_PROVIDER_ENV_FORCE_PREFIX")
    assert force_prefix == "_HERMES_FORCE_", force_prefix
    static_block = _frozenset_literal(policy, "_STATIC_PROVIDER_ENV_BLOCKLIST")
    assert {"OPENAI_API_KEY", "GH_TOKEN", "HERMES_DASHBOARD_SESSION_TOKEN"} <= static_block
    internal = _func_strings(policy, "_is_hermes_internal_secret")
    assert {"AUXILIARY_", "_API_KEY", "_BASE_URL", "HERMES_MODEL_API_KEY",
            "HERMES_DELEGATION_API_KEY", "HERMES_CUSTOM_", "HERMES_PROVIDER_",
            "GATEWAY_RELAY_", "_SECRET", "_KEY", "_TOKEN"} <= internal
    bridged_prefix = _assign_literal(_module(_BRIDGED), "BRIDGED_ENV_MARKER_PREFIX")
    assert bridged_prefix == "HERMES_BRIDGED_", bridged_prefix
    always_strip = _assign_source_strings(policy, "_ALWAYS_STRIP_KEYS")
    assert {"GH_TOKEN", "TELEGRAM_BOT_TOKEN", "HERMES_DASHBOARD_SESSION_TOKEN",
            "GATEWAY_RELAY_ID"} <= always_strip

    # Output limits + notice wording.
    default_bytes = _assign_literal(limits, "DEFAULT_MAX_BYTES")
    assert default_bytes == 50_000, default_bytes
    ratio = _assign_literal(truncate, "HEAD_RATIO")
    assert ratio == 0.4, ratio
    template = _joined_template(truncate, "truncation_notice")
    assert " TRUNCATED - " in template and " omitted out of " in template
    assert " total] " in template, template

    # Registry availability gates.
    ttl = _assign_literal(registry, "_CHECK_FN_TTL_SECONDS")
    grace = _assign_literal(registry, "_CHECK_FN_FAILURE_GRACE_SECONDS")
    probe = _assign_literal(registry, "_CHECK_FN_PROBE_TIMEOUT_SECONDS")
    assert (ttl, grace, probe) == (30.0, 60.0, 10.0), (ttl, grace, probe)
    assert "_memo_check" in {n.name for n in ast.walk(registry)
                             if isinstance(n, ast.FunctionDef)}

    # Gateway capability verbs and prompt timeouts.
    implicit = _frozenset_literal(controls, "_PROFILE_IMPLICIT")
    assert {"approval.respond", "clarify.respond"} <= implicit
    request_timeout = _assign_literal(requests, "REQUEST_TIMEOUT_S")
    sudo_timeout = _assign_literal(sudo, "SUDO_TIMEOUT_S")
    assert (request_timeout, sudo_timeout) == (120, 120), (request_timeout, sudo_timeout)

    return {
        "cap": cap,
        "default_timeout": int(timeout_literal),
        "guard_floor": guard_floor,
        "safe_chars": "".join(sorted(safe_chars)),
        "force_prefix": force_prefix,
        "static_blocklist_size": len(static_block),
        "default_bytes": default_bytes,
        "head_ratio": ratio,
        "check_fn_ttl": ttl,
        "check_fn_grace": grace,
        "check_fn_probe": probe,
        "request_timeout": request_timeout,
        "sudo_timeout": sudo_timeout,
    }


def _assign_value(tree: ast.Module, name: str) -> ast.AST:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return node.value
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return node.value
    raise AssertionError(f"missing assignment {name}")


def _assign_source_strings(tree: ast.Module, name: str) -> set[str]:
    return {
        node.value
        for node in ast.walk(_assign_value(tree, name))
        if isinstance(node, ast.Constant) and isinstance(node.value, str)
    }


_PINNED = _import_time_assertions()
DEFAULT_TIMEOUT_S = _PINNED["default_timeout"]
FOREGROUND_MAX_TIMEOUT_S = _PINNED["cap"]
PRE_EXEC_GUARD_MIN_TIMEOUT_S = _PINNED["guard_floor"]
DEFAULT_OUTPUT_BYTE_CAP = _PINNED["default_bytes"]
HEAD_RATIO = _PINNED["head_ratio"]
SUDO_TIMEOUT_S = _PINNED["sudo_timeout"]
REQUEST_TIMEOUT_S = _PINNED["request_timeout"]
FORCE_ENV_PREFIX = _PINNED["force_prefix"]


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_tool_exec.rs
# --------------------------------------------------------------------------- #

def comma(n: int) -> str:
    return f"{n:,}"


def is_internal_secret(key: str) -> bool:
    upper = key.upper()
    if upper.startswith("HERMES_BRIDGED_"):
        return True
    if upper.startswith("AUXILIARY_") and (upper.endswith("_API_KEY") or upper.endswith("_BASE_URL")):
        return True
    if upper in {"HERMES_MODEL_API_KEY", "HERMES_DELEGATION_API_KEY"}:
        return True
    if (upper.startswith("HERMES_CUSTOM_") or upper.startswith("HERMES_PROVIDER_")) and upper.endswith("_API_KEY"):
        return True
    return upper.startswith("GATEWAY_RELAY_") and upper.endswith(("_SECRET", "_KEY", "_TOKEN"))


def lexical_components(path: str) -> list[str]:
    out: list[str] = []
    for part in path.replace("\\", "/").split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            if out and out[-1] != "..":
                out.pop()
            else:
                out.append("..")
        else:
            out.append(part)
    return out


def cwd_within_root(cwd: str, root: str) -> bool:
    if not root.strip():
        return True
    resolved, anchor = lexical_components(cwd), lexical_components(root)
    if any(part == ".." for part in anchor) or len(resolved) < len(anchor):
        return False
    return all(left == right for left, right in zip(resolved, anchor))


def unsafe_cwd_char(cwd: str) -> str | None:
    for ch in cwd:
        code = ord(ch)
        if code < 32 or code == 127 or not (ch.isalnum() or ch in "/\\:_-.~ +@=,"):
            return ch
    return None


def glob_matches(pattern: str, text: str) -> bool:
    p, t = pattern, text
    pi = ti = 0
    star = None
    retry = 0
    while ti < len(t):
        if pi < len(p) and p[pi] == t[ti]:
            pi += 1
            ti += 1
        elif pi < len(p) and p[pi] == "*":
            star = pi
            pi += 1
            retry = ti
        elif star is not None:
            retry += 1
            pi = star + 1
            ti = retry
        else:
            return False
    while pi < len(p) and p[pi] == "*":
        pi += 1
    return pi == len(p)


def output_plan(total: int, cap: int) -> dict:
    limit = cap or DEFAULT_OUTPUT_BYTE_CAP
    head = int(limit * HEAD_RATIO)
    tail = limit - head
    truncated = total > limit
    omitted = max(0, total - (head + tail)) if truncated else 0
    notice = (
        f"\n\n... [OUTPUT TRUNCATED - {comma(omitted)} bytes omitted out of {comma(total)} total] ...\n\n"
        if truncated else ""
    )
    plan = {
        "cap_bytes": limit, "total_bytes": total, "truncated": truncated,
        "head_bytes": head, "tail_bytes": tail, "omitted_bytes": omitted, "notice": notice,
    }
    assert tuple(plan) == OUTPUT_KEYS
    return plan


def project_env(f: dict) -> list[dict]:
    strip = {key.upper() for key in f["env_keys_to_strip"]}
    kept: dict[str, str] = {}
    for entry in f["env"]:
        assert tuple(entry) == ENV_KEYS
        key = entry["key"]
        upper = key.upper()
        if upper.startswith(FORCE_ENV_PREFIX):
            if not f["env_unwrap_force"]:
                continue
            key = key[len(FORCE_ENV_PREFIX):]
            upper = key.upper()
            if is_internal_secret(key):
                continue
        elif upper in strip or is_internal_secret(key):
            continue
        kept[upper] = entry["value"]
    return [{"key": key, "value": value} for key, value in sorted(kept.items())]


def approval_requirement(f: dict) -> dict:
    caps, needs, answers = f["capabilities"], f["needs"], f["answers"]
    assert tuple(caps) == CAP_KEYS and tuple(needs) == CAP_KEYS
    assert tuple(answers) == ANSWER_KEYS
    prompts: list[dict] = []
    if needs["approval"]:
        answer = answers["approval"]
        prompts.append({
            "kind": "approval", "capability_present": caps["approval"],
            "answered": answer is not None,
            "satisfied": bool(caps["approval"] and answer == "approved"),
            "timeout_s": REQUEST_TIMEOUT_S,
        })
    if needs["sudo"]:
        prompts.append({
            "kind": "sudo", "capability_present": caps["sudo"],
            "answered": bool(answers["sudo_password"]),
            "satisfied": bool(caps["sudo"] and answers["sudo_password"]),
            "timeout_s": SUDO_TIMEOUT_S,
        })
    if needs["clarify"]:
        prompts.append({
            "kind": "clarify", "capability_present": caps["clarify"],
            "answered": bool(answers["clarify_answer"]),
            "satisfied": bool(caps["clarify"] and answers["clarify_answer"]),
            "timeout_s": REQUEST_TIMEOUT_S,
        })
    for prompt in prompts:
        assert tuple(prompt) == PROMPT_KEYS
        assert prompt["kind"] in CAPABILITY_KINDS
    note = (
        "Command required approval and was approved by the user."
        if needs["approval"] and answers["approval"] == "approved" else None
    )
    result = {"needed": bool(prompts), "prompts": prompts, "note": note}
    assert tuple(result) == APPROVAL_KEYS
    return result


def teardown_verdict(f: dict) -> dict:
    action = f["teardown_action"]
    assert action in TEARDOWN_ACTIONS
    if action == "none":
        allowed = True
    elif action in ("kill", "close"):
        allowed = f["process_owned_by_session"]
    else:
        allowed = f["process_owned_by_session"] or f["force"]
    result = {
        "action": action, "allowed": allowed,
        "reason": None if allowed else "process_not_owned",
    }
    assert tuple(result) == TEARDOWN_KEYS
    return result


def mirror(f: dict) -> dict:
    assert tuple(f) == FACT_KEYS
    plan = output_plan(f["output_bytes"], f["output_byte_cap"])
    projection = project_env(f)
    approval = approval_requirement(f)
    teardown = teardown_verdict(f)

    deny: tuple[str, str | None] | None = None

    def set_deny(reason: str, detail: str | None = None) -> None:
        nonlocal deny
        if deny is None:
            deny = (reason, detail)

    if not f["toolset_enabled"] or not f["check_fn_ok"]:
        set_deny("tool_unavailable", f["tool"])

    if f["command_bearing"]:
        if f["command_type"] != "str":
            if f["command_type"] == "NoneType" or f["command"] is None:
                set_deny("missing_command")
            else:
                set_deny("invalid_command", f["command_type"])

        bad = unsafe_cwd_char(f["cwd"])
        if bad is not None:
            set_deny("unsafe_cwd", bad)
        elif not cwd_within_root(f["cwd"], f["allowed_root"]):
            set_deny("cwd_escape", f["cwd"])

        if f["command"] is not None:
            for pattern in f["deny_commands"]:
                if glob_matches(pattern, f["command"]):
                    set_deny("explicit_deny", pattern)
                    break

        if f["timeout"] is not None and f["timeout"] <= 0:
            set_deny("non_positive_timeout")

        if f["command"] is not None and f["allow_commands"]:
            if not any(glob_matches(p, f["command"]) for p in f["allow_commands"]):
                set_deny("not_allowlisted", f["command"])

    answers = f["answers"]
    for prompt in approval["prompts"]:
        if prompt["satisfied"]:
            continue
        kind = prompt["kind"]
        if kind == "approval":
            answer = answers["approval"]
            if answer is None:
                reason = "approval_no_capability" if not prompt["capability_present"] else "approval_no_answer"
            elif answer == "pending":
                reason = "approval_pending"
            elif answer == "denied":
                reason = "approval_denied"
            else:
                reason = "approval_no_capability"
        elif kind == "sudo":
            reason = "sudo_no_answer" if prompt["capability_present"] else "sudo_no_capability"
        else:
            reason = "clarify_no_answer" if prompt["capability_present"] else "clarify_no_capability"
        set_deny(reason, kind)

    if teardown["reason"] is not None:
        set_deny(teardown["reason"], teardown["action"])

    timeout = f["timeout"]
    effective = timeout if (timeout is not None and timeout > 0) else f["default_timeout"]
    promoted = (
        not f["background"] and timeout is not None and timeout > 0
        and timeout > f["max_foreground_timeout"]
    )

    result = {
        "action": "deny" if deny else "execute",
        "deny_reason": deny[0] if deny else None,
        "reason_detail": deny[1] if deny else None,
        "tool": f["tool"],
        "cwd": f["cwd"],
        "effective_timeout_s": effective,
        "promoted_to_background": promoted,
        "output_plan": plan,
        "env_projection": projection,
        "approval": approval,
        "teardown": teardown,
        "profile_scope": f["profile_scope"],
    }
    assert tuple(result) == RESULT_FIELDS
    assert result["action"] in ("execute", "deny")
    if result["action"] == "deny":
        assert result["deny_reason"] is not None
    return result


# --------------------------------------------------------------------------- #
# Cases recorded from the real shapes
# --------------------------------------------------------------------------- #

def facts(
    command: str | None = "echo hi",
    *,
    tool: str = "terminal",
    command_type: str = "str",
    command_bearing: bool = True,
    cwd: str = "/workspace",
    allowed_root: str = "/workspace",
    allow_commands: list[str] | None = None,
    deny_commands: list[str] | None = None,
    background: bool = False,
    timeout: int | None = None,
    output_bytes: int = 0,
    env: list[dict] | None = None,
    env_keys_to_strip: list[str] | None = None,
    env_unwrap_force: bool = False,
    needs: dict | None = None,
    capabilities: dict | None = None,
    answers: dict | None = None,
    toolset_enabled: bool = True,
    check_fn_ok: bool = True,
    profile_scope: str = "default",
    teardown_action: str = "none",
    process_owned_by_session: bool = False,
    force: bool = False,
) -> dict:
    raw: dict = {
        "tool": tool,
        "args": {} if command is None else {"command": command},
        "command": command,
        "command_type": command_type,
        "command_bearing": command_bearing,
        "cwd": cwd,
        "allowed_root": allowed_root,
        "allow_commands": list(allow_commands or []),
        "deny_commands": list(deny_commands or []),
        "background": background,
        "timeout": timeout,
        "default_timeout": DEFAULT_TIMEOUT_S,
        "max_foreground_timeout": FOREGROUND_MAX_TIMEOUT_S,
        "output_byte_cap": 0,
        "output_bytes": output_bytes,
        "env": [dict(entry) for entry in (env or [])],
        "env_keys_to_strip": list(env_keys_to_strip or []),
        "env_unwrap_force": env_unwrap_force,
        "capabilities": dict(capabilities or {"approval": False, "sudo": False, "clarify": False}),
        "needs": dict(needs or {"approval": False, "sudo": False, "clarify": False}),
        "answers": dict(answers or {"approval": None, "sudo_password": False, "clarify_answer": False}),
        "toolset_enabled": toolset_enabled,
        "check_fn_ok": check_fn_ok,
        "profile_scope": profile_scope,
        "teardown_action": teardown_action,
        "process_owned_by_session": process_owned_by_session,
        "force": force,
    }
    assert tuple(raw) == FACT_KEYS
    assert tuple(raw["capabilities"]) == CAP_KEYS
    assert tuple(raw["needs"]) == CAP_KEYS
    assert tuple(raw["answers"]) == ANSWER_KEYS
    return raw


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, inp: dict) -> None:
        recorded.append({"name": name, "input": inp, "expected": mirror(inp)})

    add("clean_execute", facts())
    add("scoped_profile_passthrough", facts("git status", profile_scope="profile-b"))
    add("missing_command", facts(None, command_type="NoneType"))
    add("invalid_command_type", facts(None, command_type="int"))
    add("tool_unavailable_check_fn", facts(check_fn_ok=False))
    add("toolset_disabled", facts(toolset_enabled=False))
    add("cwd_escape", facts(cwd="../../etc"))
    add("unsafe_cwd_metachar", facts(cwd="/workspace/a;rm"))
    add("deny_list_match", facts("rm -rf /tmp", deny_commands=["rm *"]))
    add("allow_list_miss", facts("echo hi", allow_commands=["git *"]))
    add("allow_list_hit", facts("git push origin main", allow_commands=["git *"]))
    add("non_positive_timeout", facts(timeout=0))
    add("negative_timeout", facts(timeout=-3))
    add("timeout_promotes_background", facts(timeout=900))
    add("background_keeps_long_timeout", facts(timeout=900, background=True))
    add("approval_no_capability", facts(needs={"approval": True, "sudo": False, "clarify": False}))
    add("approval_denied", facts(
        needs={"approval": True, "sudo": False, "clarify": False},
        capabilities={"approval": True, "sudo": False, "clarify": False},
        answers={"approval": "denied", "sudo_password": False, "clarify_answer": False},
    ))
    add("approval_pending", facts(
        needs={"approval": True, "sudo": False, "clarify": False},
        capabilities={"approval": True, "sudo": False, "clarify": False},
        answers={"approval": "pending", "sudo_password": False, "clarify_answer": False},
    ))
    add("approval_approved_executes", facts(
        needs={"approval": True, "sudo": False, "clarify": False},
        capabilities={"approval": True, "sudo": False, "clarify": False},
        answers={"approval": "approved", "sudo_password": False, "clarify_answer": False},
    ))
    add("sudo_no_capability", facts(needs={"approval": False, "sudo": True, "clarify": False}))
    add("sudo_no_answer", facts(
        needs={"approval": False, "sudo": True, "clarify": False},
        capabilities={"approval": False, "sudo": True, "clarify": False},
    ))
    add("sudo_with_password_executes", facts(
        needs={"approval": False, "sudo": True, "clarify": False},
        capabilities={"approval": False, "sudo": True, "clarify": False},
        answers={"approval": None, "sudo_password": True, "clarify_answer": False},
    ))
    add("clarify_no_capability", facts(needs={"approval": False, "sudo": False, "clarify": True}))
    add("clarify_no_answer", facts(
        needs={"approval": False, "sudo": False, "clarify": True},
        capabilities={"approval": False, "sudo": False, "clarify": True},
    ))
    add("env_sanitizer", facts(env=[
        {"key": "PATH", "value": "/usr/bin"},
        {"key": "OPENAI_API_KEY", "value": "secret"},
        {"key": "AUXILIARY_X_API_KEY", "value": "secret"},
        {"key": "GH_TOKEN", "value": "secret"},
        {"key": "HERMES_BRIDGED_X", "value": "marker"},
        {"key": "KEEP_ME", "value": "yes"},
        {"key": "PLUGIN_SECRET", "value": "secret"},
    ], env_keys_to_strip=[
        # Caller injects the folded union of _STATIC_PROVIDER_ENV_BLOCKLIST,
        # _ALWAYS_STRIP_KEYS and _plugin_terminal_env_strip_keys().
        "OPENAI_API_KEY", "GH_TOKEN", "PLUGIN_SECRET",
    ]))
    add("env_force_unwrap_trusted", facts(env=[
        {"key": "_HERMES_FORCE_GH_TOKEN", "value": "cli-token"},
        {"key": "OPENAI_API_KEY", "value": "secret"},
    ], env_keys_to_strip=["OPENAI_API_KEY"], env_unwrap_force=True))
    add("env_force_dropped_untrusted", facts(env=[
        {"key": "_HERMES_FORCE_GH_TOKEN", "value": "cli-token"},
    ], env_unwrap_force=False))
    add("output_truncation", facts("cat big.log", output_bytes=125_000))
    add("output_under_cap", facts("echo hi", output_bytes=100))
    add("process_manage_list_no_command", facts(
        None, tool="process_manage", command_type="NoneType", command_bearing=False))
    add("teardown_unowned_kill", facts(
        None, tool="process_manage", command_type="NoneType", command_bearing=False,
        teardown_action="kill"))
    add("teardown_force_kill_allowed", facts(
        None, tool="process_manage", command_type="NoneType", command_bearing=False,
        teardown_action="force_kill", force=True))
    add("teardown_close_owned", facts(
        None, tool="process_manage", command_type="NoneType", command_bearing=False,
        teardown_action="close", process_owned_by_session=True))
    add("precedence_availability_beats_approval", facts(
        check_fn_ok=False, needs={"approval": True, "sudo": False, "clarify": False}))

    names = [case["name"] for case in recorded]
    assert len(set(names)) == len(names), names
    for case in recorded:
        assert tuple(case["input"]) == FACT_KEYS, case["name"]
        assert tuple(case["expected"]) == RESULT_FIELDS, case["name"]
    # Exercise the pinned helpers in the same run so a source drift breaks generation.
    assert cwd_within_root("/workspace/a", "/workspace")
    assert not cwd_within_root("/etc", "/workspace")
    assert glob_matches("git push *", "git push origin main")
    assert unsafe_cwd_char("a|b") == "|"
    return recorded


def build() -> dict:
    return {
        "schema": {
            "fact_keys": list(FACT_KEYS),
            "result_fields": list(RESULT_FIELDS),
            "capability_kinds": list(CAPABILITY_KINDS),
            "teardown_actions": list(TEARDOWN_ACTIONS),
            "defaults": {
                "timeout_s": DEFAULT_TIMEOUT_S,
                "foreground_max_s": FOREGROUND_MAX_TIMEOUT_S,
                "guard_floor_s": PRE_EXEC_GUARD_MIN_TIMEOUT_S,
                "output_byte_cap": DEFAULT_OUTPUT_BYTE_CAP,
                "head_ratio": HEAD_RATIO,
                "sudo_timeout_s": SUDO_TIMEOUT_S,
                "request_timeout_s": REQUEST_TIMEOUT_S,
                "force_env_prefix": FORCE_ENV_PREFIX,
                "check_fn_ttl_s": _PINNED["check_fn_ttl"],
                "check_fn_grace_s": _PINNED["check_fn_grace"],
                "check_fn_probe_s": _PINNED["check_fn_probe"],
                "workdir_safe_chars": _PINNED["safe_chars"],
                "provider_blocklist_size": _PINNED["static_blocklist_size"],
            },
            "note": "Pure pre-spawn policy decisions; injected facts only, no I/O, no fake success.",
        },
        "cases": cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases())} cases)")


if __name__ == "__main__":
    main()
