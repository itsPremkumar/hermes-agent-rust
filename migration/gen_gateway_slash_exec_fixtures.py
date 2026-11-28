"""Record the slash-command discovery/execution decision contract from pinned Python.

Source of truth (read with :mod:`ast`, never imported — these modules pull in the gateway,
plugins, skills and prompt_toolkit at import time):
  * `gateway/session_discovery.py` — `session:read` + exact-profile gating of `commands.catalog`
    and `complete.slash`; `profile_mismatch`; off-loop, no legacy session.
  * `gateway/session_commands.py` — `_parse`, `_resolve_alias`, `_runner_command`, `command_verdict`,
    `execute_command`, the reviewed read/control sets and `REFUSAL_HINTS`.
  * `gateway/run_busy.py` — `_PLAIN_COMMANDS` / `_IDLE_COMMANDS` mid-run policy.
  * `gateway/run_inbound_hooks.py` — the 30 s sanitized-env quick-command exec and plugin dispatch.
  * `gateway/slash_access.py`, `tui_gateway/command_discovery.py`, `tui_gateway/AGENTS.md` and
    `gateway/AGENTS.md` — access floor, catalog projection and the reviewed-handler contract.
  * `apps/desktop/src/lib/desktop-slash-registry.json` + `desktop-slash-commands.ts` — disposition
    data; extension commands must flow into both discovery and execution.
  * `tools/environments/local.py` + `local_env_policy.py` — the sanitized runner env.

The native decision core is `rust/hermes_backend/src/gateway_slash_exec.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_slash_exec_parity.rs`; the freshness guard is
`migration/test_gateway_slash_exec_parity.py`.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_slash_exec_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_SESSION_COMMANDS = _REPO / "gateway" / "session_commands.py"
_SESSION_DISCOVERY = _REPO / "gateway" / "session_discovery.py"
_RUN_BUSY = _REPO / "gateway" / "run_busy.py"
_RUN_INBOUND = _REPO / "gateway" / "run_inbound_hooks.py"
_SLASH_ACCESS = _REPO / "gateway" / "slash_access.py"
_COMMAND_DISCOVERY = _REPO / "tui_gateway" / "command_discovery.py"
_LOCAL = _REPO / "tools" / "environments" / "local.py"
_LOCAL_POLICY = _REPO / "tools" / "environments" / "local_env_policy.py"
_DESKTOP_JSON = _REPO / "apps" / "desktop" / "src" / "lib" / "desktop-slash-registry.json"
_DESKTOP_TS = _REPO / "apps" / "desktop" / "src" / "lib" / "desktop-slash-commands.ts"
_TUI_DOC = _REPO / "tui_gateway" / "AGENTS.md"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_RUST_CORE = _REPO / "rust" / "hermes_backend" / "src" / "gateway_slash_exec.rs"
OUT = _REPO / "migration" / "fixtures" / "gateway_slash_exec.json"


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _literal(node: ast.AST) -> Any:
    """`ast.literal_eval` plus the `frozenset({...})` wrappers the policy modules use."""
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
        if node.func.id in {"frozenset", "set"} and len(node.args) == 1:
            return _literal(node.args[0])
    if isinstance(node, ast.Set):
        return {ast.literal_eval(element) for element in node.elts}
    return ast.literal_eval(node)


def _assign_literal(tree: ast.Module, name: str) -> Any:
    def pairs(target: ast.AST, value: ast.AST) -> list[tuple[str, ast.AST]]:
        if isinstance(target, ast.Name):
            return [(target.id, value)]
        if isinstance(target, (ast.Tuple, ast.List)) and isinstance(value, (ast.Tuple, ast.List)):
            return [
                pair
                for sub, sub_value in zip(target.elts, value.elts)
                for pair in pairs(sub, sub_value)
            ]
        return []

    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                for found, value_node in pairs(target, node.value):
                    if found == name:
                        return _literal(value_node)
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _literal(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _function(tree: ast.Module, name: str) -> ast.AST:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _func_strings(tree: ast.Module, name: str) -> set[str]:
    return {
        node.value
        for node in ast.walk(_function(tree, name))
        if isinstance(node, ast.Constant) and isinstance(node.value, str)
    }


def _contains_string(tree: ast.Module, value: str) -> bool:
    return any(
        isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree)
    )


# Pin the exact tuples/sets the Rust core hardcodes. A drift in any of them fails at import.
REVIEWED_READ = ("help", "commands", "status", "context", "version", "whoami")
REVIEWED_CONTROL = ("title",)
ALWAYS_ALLOWED_FOR_USERS = ("help", "whoami")
PLAIN_MID_TURN = (
    "status", "context", "restart", "approve", "deny", "pause", "discard", "agents", "bg",
    "btw", "kanban", "subgoal", "heartbeat", "busy", "yolo", "verbose", "footer", "help",
    "commands", "profile", "login", "update", "version", "autoprune",
)
IDLE_ONLY = (
    "topic", "whoami", "platform", "stop", "reasoning", "memory", "skills", "fast", "approvals",
    "model", "codex-runtime", "personality", "suggestions", "save", "retry", "sethome", "compress",
    "usage", "topup", "insights", "reload-mcp", "reload-skills", "bundles", "debug", "title",
    "resume", "sessions", "branch", "rollback", "diff", "goal", "loop", "refine", "review", "voice",
    "curator",
)
TUI_HIDDEN = ("sethome", "set-home", "commands", "approve", "deny")
TUI_EXTRA = (
    ("/density", "Toggle compact display mode", "TUI"),
    ("/logs", "Show recent gateway log lines", "TUI"),
    ("/mouse", "Set mouse tracking preset [on|off|toggle|wheel|buttons|all]", "TUI"),
    ("/sessions", "Switch between live TUI sessions", "TUI"),
)
EXEC_TIMEOUT_S = 30
COMPLETION_LIMIT = 30
FORCE_ENV_PREFIX = "_HERMES_FORCE_"
REFUSAL_HINTS = {
    "export": "Run `hermes profile export [name] -o <file>` in a terminal.",
    "import": "Run `hermes profile import <archive> [--name <name>]` in a terminal.",
    "snapshot": "Run `hermes backup --quick` in a terminal (restore: `hermes --cli`, then /snapshot restore).",
    "handoff": "Hand off from the classic CLI: `hermes --cli --resume <session>`, then /handoff <platform>.",
    "hatch": "Generate a pet from the classic CLI (`hermes --cli`, then /hatch), or use /pet to pick one.",
    "worktree": "Start in a fresh worktree with `hermes -w`, or use the classic CLI (`hermes --cli`).",
    "palette": "Type / to search commands (the composer completes and filters them).",
}


def _verify_python_contract() -> dict[str, Any]:
    """Pin every constant/marker the Rust core relies on; drift fails at import time."""
    commands = _module(_SESSION_COMMANDS)
    discovery = _module(_SESSION_DISCOVERY)
    busy = _module(_RUN_BUSY)
    inbound = _module(_RUN_INBOUND)
    access = _module(_SLASH_ACCESS)
    catalog = _module(_COMMAND_DISCOVERY)
    local = _module(_LOCAL)
    policy = _module(_LOCAL_POLICY)

    for name in (
        "_parse", "_resolve_alias", "_runner_command", "command_verdict", "_skill_directive",
        "execute_command", "_on_own_thread", "_pre_command_before",
    ):
        assert name in _functions(commands), f"missing session command helper {name}"
    read = _assign_literal(commands, "_READ_COMMANDS")
    control = _assign_literal(commands, "_CONTROL_COMMANDS")
    assert set(REVIEWED_READ) <= read, read
    assert set(REVIEWED_CONTROL) == control, control
    assert _assign_literal(commands, "REFUSAL_HINTS") == REFUSAL_HINTS
    hints = _func_strings(commands, "execute_command")
    for constant in ("profile_mismatch", "unsupported_command", "session:read", "session:control",
                     "session:submit", "unsupported_command"):
        assert constant in hints, f"execute_command lost {constant}"
    execute_body = ast.unparse(_function(commands, "execute_command"))
    for needle in ("authorize_local_source", "_require_admission_open", "_dispatch_busy_slash_command",
                   "execution_state", "_resolve_alias", "return {'type': 'exec'"):
        assert needle in execute_body, f"execute_command lost {needle}"

    assert tuple(_assign_literal(busy, "_PLAIN_COMMANDS")) == PLAIN_MID_TURN
    assert tuple(_assign_literal(busy, "_IDLE_COMMANDS")) == IDLE_ONLY
    assert _assign_literal(inbound, "_EXEC_QUICK_COMMAND_TIMEOUT") == EXEC_TIMEOUT_S
    for name in ("_hm_run_exec_quick_command", "_hm_dispatch_quick_and_plugin_commands",
                 "_hm_dispatch_plugin_command", "_stop_exec_tree"):
        assert name in _functions(inbound), f"missing runner hook {name}"
    hook_body = ast.unparse(_function(inbound, "_hm_run_exec_quick_command"))
    for needle in ("build_subprocess_env", "redact_sensitive_text", "start_new_session",
                   "_EXEC_QUICK_COMMAND_TIMEOUT", "_stop_exec_tree"):
        assert needle in hook_body, f"quick exec lost {needle}"
    assert "kill_process_tree" in ast.unparse(_function(inbound, "_stop_exec_tree"))

    assert _assign_literal(access, "_ALWAYS_ALLOWED_FOR_USERS") == set(ALWAYS_ALLOWED_FOR_USERS)
    assert _assign_literal(access, "_SCOPE_KEYS") == {
        "dm": ("allow_admin_from", "user_allowed_commands"),
        "group": ("group_allow_admin_from", "group_user_allowed_commands"),
    }

    for name in ("discover_commands", "list_plugins"):
        assert name in _functions(discovery), f"missing discovery helper {name}"
    discover_body = ast.unparse(_function(discovery, "discover_commands"))
    for needle in ("'session:read'", "actor.profile_id != authority.profile_id", "permission_denied",
                   "profile_mismatch", "invalid_params", "asyncio.to_thread"):
        assert needle in discover_body, f"discover_commands lost {needle}"

    for name in ("_catalog_registry", "_catalog_quick_commands", "_catalog_plugin_commands",
                 "_catalog_skills", "command_catalog", "slash_completions",
                 "_rank_slash_completions"):
        assert name in _functions(catalog), f"missing catalog helper {name}"
    assert set(_assign_literal(catalog, "_TUI_HIDDEN")) == set(TUI_HIDDEN)
    assert tuple(map(tuple, _assign_literal(catalog, "_TUI_EXTRA"))) == TUI_EXTRA
    assert _assign_literal(catalog, "_SLASH_COMPLETION_LIMIT") == COMPLETION_LIMIT

    for name in ("build_subprocess_env", "_filter_secret_env", "_scrubbed_env"):
        assert name in _functions(local), f"missing env builder {name}"
    assert _assign_literal(policy, "_HERMES_PROVIDER_ENV_FORCE_PREFIX") == FORCE_ENV_PREFIX
    blocklist = _assign_literal(policy, "_STATIC_PROVIDER_ENV_BLOCKLIST")
    assert {"OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GATEWAY_ALLOWED_USERS", "GH_TOKEN"} <= blocklist
    assert "is_env_passthrough" in ast.unparse(_function(local, "_filter_secret_env"))
    internal_strings = _func_strings(policy, "_is_hermes_internal_secret")
    for marker in ("AUXILIARY_", "HERMES_MODEL_API_KEY", "HERMES_CUSTOM_", "HERMES_PROVIDER_",
                   "GATEWAY_RELAY_"):
        assert marker in internal_strings, f"internal-secret predicate lost {marker}"
    bridged = _module(_REPO / "gateway" / "bridged_env.py")
    assert _assign_literal(bridged, "BRIDGED_ENV_MARKER_PREFIX") == "HERMES_BRIDGED_"
    assert "BRIDGED_ENV_MARKER_PREFIX" in ast.unparse(_function(policy, "_is_hermes_internal_secret"))

    registry = json.loads(_DESKTOP_JSON.read_text(encoding="utf-8"))
    assert registry["/help"] is None and registry["/whoami"] is None
    assert registry["/title"] is None and registry["/model"] == "hidden"
    assert registry["/worktree"] == "terminal" and registry["/voice"] == "composer-voice"
    assert registry["/login"] == "settings" and registry["/curator"] == "advanced"
    assert set(registry.values()) <= {None, "terminal", "advanced", "settings", "messaging",
                                      "composer-voice", "hidden"}
    ts = _DESKTOP_TS.read_text(encoding="utf-8")
    for needle in ("isDesktopSlashExtensionCommand", "kind: 'exec'", "kind: 'unavailable'",
                   "hidden: entry.desktop === 'hidden'", "desktopSubcommandAllowlist"):
        assert needle in ts, f"desktop slash table lost {needle}"

    tui_doc = _TUI_DOC.read_text(encoding="utf-8")
    for needle in ("Reviewed gateway handlers", "require `session:read`", "`title` requires `session:control`",
                   "Skill resolution requires `session:submit`", "require `session:control`",
                   "unsupported_command", "No legacy", "fallback is installed"):
        assert needle in tui_doc, f"tui_gateway/AGENTS.md lost {needle}"
    gateway_doc = _GATEWAY_DOC.read_text(encoding="utf-8")
    assert "_command_handler_table" in gateway_doc and "_PLAIN_COMMANDS" in gateway_doc

    rust = _RUST_CORE.read_text(encoding="utf-8")
    for needle in ("pub const EXEC_QUICK_COMMAND_TIMEOUT_S: u64 = 30;",
                   "pub const SLASH_COMPLETION_LIMIT: usize = 30;",
                   'pub const DISCOVERY_CAPABILITY: &str = "session:read";',
                   'pub const CONTROL_CAPABILITY: &str = "session:control";',
                   'pub const SUBMIT_CAPABILITY: &str = "session:submit";',
                   'FORCE_ENV_PREFIX'):
        assert needle in rust, f"Rust core lost {needle}"
    tool_exec_rust = (_REPO / "rust" / "hermes_backend" / "src" / "gateway_tool_exec.rs").read_text(
        encoding="utf-8"
    )
    assert f'pub const FORCE_ENV_PREFIX: &str = "{FORCE_ENV_PREFIX}";' in tool_exec_rust

    return {
        "read": read,
        "control": control,
        "hints": REFUSAL_HINTS,
        "registry": registry,
        "internal_strings": internal_strings,
    }


CONTRACT = _verify_python_contract()

SCHEMA = "hermes-gateway-slash-exec-v1"
PARTIAL = (
    "Pure decisions only: catalog rows, capability/profile gates, alias/route choices and the "
    "sanitized-env plan are injected facts; no filesystem, env, clock, network, plugin or process reads."
)
SOURCE = (
    "gateway/session_discovery.py::discover_commands + gateway/session_commands.py::execute_command/"
    "_resolve_alias/command_verdict + gateway/run_busy.py + gateway/run_inbound_hooks.py + "
    "tui_gateway/command_discovery.py + desktop-slash-registry.json + local.py::build_subprocess_env"
)

CATALOG_KEYS = ("entries", "quick", "plugins", "skills", "bundles", "desktop")
ENTRY_KEYS = (
    "name", "source", "description", "category", "aliases", "catalog_visible", "hidden",
    "argument_mode", "subcommands",
)
QUICK_KEYS = ("name", "kind", "target", "command", "description")
PLUGIN_KEYS = ("name", "description", "registered")
SKILL_KEYS = ("key", "name", "description", "usage", "origin")
DESKTOP_KEYS = ("name", "disposition", "reason", "action")
DISCOVERY_KEYS = (
    "capabilities", "actor_profile", "authority_profile", "requested_profile", "profile_homes",
    "session_id", "session_exists", "completion", "text", "params_valid", "warning",
    "plugin_discovery_error",
)
EXECUTION_KEYS = (
    "command_text", "name", "arg", "dispatch", "params_valid", "capabilities", "actor_profile",
    "authority_profile", "requested_profile", "profile_homes", "source_registered_local",
    "caller_fields", "execution_state", "mid_turn_allowed", "drain_rejecting",
    "slash_access_denied", "cwd_available", "skill_keys", "skill_name", "skill_message",
    "skill_display", "skill_notice", "reviewed_outputs",
)
ENV_KEYS = ("base", "extra", "strip_keys", "unwrap_force")
ENV_ENTRY_KEYS = ("key", "value")
FACT_KEYS = ("catalog", "discovery", "execution", "env")
ROW_KEYS = (
    "name", "source", "description", "category", "hidden", "extension", "discoverable",
    "desktop", "desktop_reason", "action", "argument_mode", "subcommands", "usage", "origin",
)
CATALOG_VERDICT_KEYS = (
    "rows", "canon", "registry_canon", "suggestions", "skill_count", "plugin_commands",
)
COMPLETION_KEYS = ("text", "display", "meta", "kind")
DISCOVERY_VERDICT_KEYS = (
    "allowed", "refusal", "detail", "rows", "suggestions", "canon", "completion_items",
    "replace_from", "warning", "plugin_discovery_error", "skill_count",
)
SKILL_DIRECTIVE_KEYS = ("name", "message", "display", "notice")
RUNNER_KEYS = (
    "kind", "name", "shell", "arg", "timeout_s", "cwd_required", "redact_output",
    "own_process_group", "slash_access_checked",
)
EXECUTION_VERDICT_KEYS = (
    "route", "refusal", "detail", "capability", "name", "arg", "alias_used", "busy_rejected",
    "result_type", "output", "skill", "runner", "fail_closed",
)
ENV_VERDICT_KEYS = (
    "kept", "dropped", "timeout_s", "redact_output", "own_process_group", "cwd_required",
    "force_prefix",
)
VERDICT_KEYS = ("catalog", "discovery", "execution", "exec_env", "fail_closed", "reasons")


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_slash_exec.rs
# --------------------------------------------------------------------------- #


def _lower(value: str) -> str:
    return value.lower()


def _trim_home(home: str) -> str:
    return home.rstrip("/\\")


def _profile_matches(requested: str | None, homes: dict[str, str], authority: str) -> bool:
    if not requested:
        return True
    target = homes.get(requested)
    return target is not None and _trim_home(target) == _trim_home(authority)


def _has(capabilities: list[str], capability: str) -> bool:
    return capability in capabilities


def _hint(name: str) -> str:
    return REFUSAL_HINTS.get(name, "")


def _split_command(text: str) -> tuple[str, str] | None:
    stripped = text.strip().lstrip("/")
    if not stripped:
        return None
    parts = stripped.split(None, 1)
    name = parts[0]
    arg = parts[1].strip() if len(parts) > 1 else ""
    return (name, arg) if name else None


def _internal_secret(key: str) -> bool:
    """Mirror of `gateway_tool_exec::is_internal_secret` (the native scrub predicate)."""
    upper = key.upper()
    if upper.startswith("HERMES_BRIDGED_"):
        return True
    if upper.startswith("AUXILIARY_") and (upper.endswith("_API_KEY") or upper.endswith("_BASE_URL")):
        return True
    if upper in {"HERMES_MODEL_API_KEY", "HERMES_DELEGATION_API_KEY"}:
        return True
    if (upper.startswith("HERMES_CUSTOM_") or upper.startswith("HERMES_PROVIDER_")) and upper.endswith(
        "_API_KEY"
    ):
        return True
    return upper.startswith("GATEWAY_RELAY_") and (
        upper.endswith("_SECRET") or upper.endswith("_KEY") or upper.endswith("_TOKEN")
    )


def project_catalog(facts: dict) -> dict:
    rows: list[dict] = []
    seen: set[str] = set()
    canon: dict[str, str] = {}
    registry_canon: dict[str, str] = {}
    plugin_commands: dict[str, str] = {}

    def push(
        name: str,
        source: str,
        description: str,
        category: str,
        aliases: list[str],
        visible: bool,
        hidden: bool,
        argument_mode: str,
        subcommands: list[str],
        usage: int,
        origin: str,
    ) -> None:
        extension = source != "builtin"
        desktop = next(
            (item for item in facts["desktop"] if item["name"].lower() == name.lower()), None
        )
        if desktop is None:
            disposition, reason, action = "exec", "", ""
        else:
            disposition, reason, action = (
                desktop["disposition"], desktop["reason"], desktop["action"]
            )
        row_hidden = hidden or disposition == "hidden"
        discoverable = extension or disposition != "unavailable"
        key = _lower(name)
        if key not in seen:
            seen.add(key)
            rows.append({
                "name": name,
                "source": source,
                "description": description,
                "category": category,
                "hidden": row_hidden,
                "extension": extension,
                "discoverable": discoverable,
                "desktop": disposition,
                "desktop_reason": reason,
                "action": action,
                "argument_mode": argument_mode,
                "subcommands": list(subcommands),
                "usage": usage,
                "origin": origin,
            })
        if visible:
            canon[key] = name
            if source == "builtin":
                registry_canon[key] = name
            for alias in aliases:
                alias = alias if alias.startswith("/") else f"/{alias}"
                canon[_lower(alias)] = name
                if source == "builtin":
                    registry_canon[_lower(alias)] = name

    for entry in facts["entries"]:
        if entry["source"] != "builtin" or not entry["catalog_visible"]:
            continue
        push(
            entry["name"], "builtin", entry["description"], entry["category"], entry["aliases"],
            True, entry["hidden"], entry["argument_mode"], entry["subcommands"], 0, "",
        )
    for name, description, category in TUI_EXTRA:
        if _lower(name) in canon:
            continue
        push(name, "builtin", description, category, [], True, False, "", [], 0, "")

    for entry in sorted(facts["quick"], key=lambda item: item["name"]):
        if entry["description"]:
            description = entry["description"]
        elif entry["kind"] == "exec":
            description = f"exec: {entry['command']}"
        elif entry["kind"] == "alias":
            description = f"alias → {entry['target']}"
        else:
            description = "quick command"
        push(
            f"/{entry['name']}", "quick", description, "User commands", [], True, False, "", [], 0,
            "",
        )

    for entry in sorted(facts["plugins"], key=lambda item: item["name"]):
        if not entry["registered"]:
            continue
        plugin_commands[entry["name"]] = entry["description"]
        name = f"/{entry['name']}"
        if _lower(name) in canon:
            continue
        push(
            name, "plugin", entry["description"], "Plugin commands", [], True, False, "", [], 0, "",
        )

    for source, group in (
        ("skill", sorted(facts["skills"], key=lambda item: item["key"])),
        ("bundle", sorted(facts["bundles"], key=lambda item: item["key"])),
    ):
        for entry in group:
            push(
                entry["key"], source, entry["description"], "", [], True, False, "", [],
                entry["usage"], entry["origin"],
            )

    return {
        "rows": rows,
        "canon": canon,
        "registry_canon": registry_canon,
        "suggestions": [row["name"] for row in rows if row["discoverable"] and not row["hidden"]],
        "skill_count": sum(row["source"] == "skill" for row in rows),
        "plugin_commands": plugin_commands,
    }


def discover(facts: dict, catalog: dict) -> dict:
    verdict: dict[str, Any] = {
        "allowed": False,
        "refusal": "none",
        "detail": "",
        "rows": [],
        "suggestions": [],
        "canon": {},
        "completion_items": [],
        "replace_from": 0,
        "warning": facts["warning"],
        "plugin_discovery_error": facts["plugin_discovery_error"],
        "skill_count": 0,
    }

    def refuse(code: str, detail: str) -> dict:
        verdict["refusal"] = code
        verdict["detail"] = detail
        return verdict

    if "session:read" not in facts["capabilities"] or facts["actor_profile"] != facts["authority_profile"]:
        return refuse("permission_denied", "discovery_gate")
    if not facts["params_valid"]:
        return refuse("invalid_params", "params")
    if facts["session_id"] and not facts["session_exists"]:
        return refuse("permission_denied", "session")
    if not _profile_matches(facts["requested_profile"], facts["profile_homes"], facts["authority_profile"]):
        return refuse("profile_mismatch", "profile")

    verdict["allowed"] = True
    verdict["rows"] = [row["name"] for row in catalog["rows"] if row["discoverable"]]
    verdict["suggestions"] = list(catalog["suggestions"])
    verdict["canon"] = dict(catalog["canon"])
    verdict["skill_count"] = catalog["skill_count"]

    if facts["completion"]:
        browsing = facts["text"] == "/"
        query = _lower(facts["text"])
        commands: list[dict] = []
        skills: list[dict] = []
        for row in catalog["rows"]:
            if not row["discoverable"] or not _lower(row["name"]).startswith(query):
                continue
            if (
                browsing and row["source"] == "skill" and row["origin"] == "bundled"
                and row["usage"] == 0
            ):
                continue
            item = {
                "text": row["name"], "display": row["name"], "meta": row["description"],
                "kind": "skill" if row["source"] in {"skill", "bundle"} else "command",
            }
            target = skills if item["kind"] == "skill" else commands
            if len(target) < COMPLETION_LIMIT:
                target.append(item)
        verdict["completion_items"] = commands + skills
        verdict["replace_from"] = facts["text"].rfind(" ") + 1 if " " in facts["text"] else 1
    return verdict


def _rejected(route: str, detail: str) -> dict:
    return {
        "route": route,
        "refusal": route,
        "detail": detail,
        "capability": "",
        "name": "",
        "arg": "",
        "alias_used": False,
        "busy_rejected": False,
        "result_type": "",
        "output": "",
        "skill": None,
        "runner": None,
        "fail_closed": True,
    }


def _registered_name(facts: dict, catalog: dict, name: str) -> bool:
    slash = f"/{_lower(name)}"
    return (
        slash in catalog["registry_canon"]
        or name in catalog["plugin_commands"]
        or _lower(name) in REVIEWED_READ
        or _lower(name) in REVIEWED_CONTROL
        or any(_lower(key) == slash for key in facts["skill_keys"])
    )


def execute(facts: dict, catalog_facts: dict, catalog: dict) -> dict:
    if not facts["params_valid"]:
        return _rejected("invalid_params", "params")
    if facts["dispatch"]:
        trimmed = facts["name"].strip()
        if not trimmed or len(trimmed.split()) != 1:
            return _rejected("invalid_params", "name")
        parsed = _split_command(trimmed)
        if parsed is None:
            return _rejected("invalid_params", "name")
        typed_name, arg = parsed
    else:
        parsed = _split_command(facts["command_text"])
        if parsed is None:
            return _rejected("invalid_params", "command")
        typed_name, arg = parsed

    if facts["caller_fields"]:
        return _rejected("permission_denied", "caller_fields")
    if not facts["source_registered_local"]:
        return _rejected("permission_denied", "source")
    if facts["actor_profile"] != facts["authority_profile"]:
        return _rejected("permission_denied", "actor_profile")
    if not _profile_matches(facts["requested_profile"], facts["profile_homes"], facts["authority_profile"]):
        return _rejected("profile_mismatch", "profile")
    if "session:read" not in facts["capabilities"]:
        return _rejected("permission_denied", "capability:session:read")

    quick = {_lower(entry["name"]): entry for entry in catalog_facts["quick"]}
    current = typed_name
    seen: set[str] = set()
    alias_used = False
    quick_exec: dict | None = None
    while True:
        key = _lower(current)
        if _registered_name(facts, catalog, current):
            break
        entry = quick.get(key)
        if entry is None:
            break
        if key in seen:
            return _rejected("invalid_params", "alias_cycle")
        seen.add(key)
        alias_used = True
        if entry["kind"] == "alias":
            parsed_target = _split_command(entry["target"])
            if parsed_target is None:
                return _rejected("invalid_params", "alias_target")
            current, target_arg = parsed_target
            arg = " ".join(part for part in (target_arg, arg) if part)
        elif entry["kind"] == "exec":
            quick_exec = entry
            break
        else:
            return _rejected("unsupported_command", "quick_type")

    canonical = catalog["registry_canon"].get(f"/{_lower(current)}", f"/{current}")
    bare = canonical.lstrip("/")
    bare_lower = _lower(bare)
    alias_used = alias_used or bare_lower != _lower(typed_name)

    route = "unsupported_command"
    capability = ""
    detail = ""
    output = ""
    skill_directive = None
    runner = None
    if bare_lower in REVIEWED_READ:
        route = "local_exec"
        capability = "session:read"
        output = facts["reviewed_outputs"].get(bare_lower, "")
    elif bare_lower in REVIEWED_CONTROL:
        route = "local_exec"
        capability = "session:control"
        output = facts["reviewed_outputs"].get(bare_lower, "")
    elif any(_lower(key) == f"/{bare_lower}" for key in facts["skill_keys"]):
        route = "skill"
        capability = "session:submit"
        skill_directive = {
            "name": facts["skill_name"],
            "message": facts["skill_message"],
            "display": facts["skill_display"],
            "notice": facts["skill_notice"],
        }
    elif quick_exec is not None:
        route = "runner_exec"
        capability = "session:control"
        runner = {
            "kind": "exec", "name": _lower(quick_exec["name"]), "shell": quick_exec["command"],
            "arg": arg, "timeout_s": EXEC_TIMEOUT_S, "cwd_required": True, "redact_output": True,
            "own_process_group": True, "slash_access_checked": True,
        }
    else:
        registered = next(
            (
                name for name in catalog["plugin_commands"]
                if name == bare or name == bare.replace("_", "-")
            ),
            None,
        )
        if registered is not None:
            route = "runner_exec"
            capability = "session:control"
            runner = {
                "kind": "plugin", "name": bare, "shell": registered, "arg": arg,
                "timeout_s": EXEC_TIMEOUT_S, "cwd_required": False, "redact_output": True,
                "own_process_group": True, "slash_access_checked": True,
            }
        else:
            detail = _hint(bare_lower) or "catalog_only"

    busy_rejected = False
    if route in {"local_exec", "skill", "runner_exec"}:
        mid_turn = facts["execution_state"] != "idle"
        if route == "local_exec" and bare_lower in REVIEWED_READ:
            mid_turn_reject = bare_lower not in PLAIN_MID_TURN
        else:
            mid_turn_reject = not facts["mid_turn_allowed"]
        reject = facts["drain_rejecting"] or (mid_turn and mid_turn_reject)
        if reject:
            busy_rejected = True
            route = "busy"
            detail = "drain" if facts["drain_rejecting"] else "mid_turn"
            capability = ""
            skill_directive = None
            runner = None

    if route in {"local_exec", "skill", "runner_exec"} and not _has(
        facts["capabilities"], capability
    ):
        route = "permission_denied"
        detail = f"capability:{capability}"
        capability = ""
        skill_directive = None
        runner = None
    if route == "runner_exec":
        if facts["slash_access_denied"]:
            route = "permission_denied"
            detail = "slash_access"
            runner = None
        elif runner is not None and runner["kind"] == "exec":
            if not facts["cwd_available"]:
                route = "cwd_unavailable"
                detail = "cwd"
                runner = None
            elif not runner["shell"]:
                route = "unsupported_command"
                detail = "no_command"
                runner = None

    accepted = route in {"local_exec", "skill", "runner_exec"}
    result_type = {
        "local_exec": "exec", "skill": "skill", "runner_exec": "runner_exec"
    }.get(route, "")
    if route not in {"local_exec", "skill", "runner_exec"}:
        output = ""
        skill_directive = None
        runner = None
    refusal = "none" if route in {"local_exec", "skill", "runner_exec"} else route
    return {
        "route": route,
        "refusal": refusal,
        "detail": detail,
        "capability": capability,
        "name": canonical,
        "arg": arg,
        "alias_used": alias_used,
        "busy_rejected": busy_rejected,
        "result_type": result_type,
        "output": output,
        "skill": skill_directive,
        "runner": runner,
        "fail_closed": not accepted,
    }


def _project_one(entry: dict, strip: set[str], unwrap_force: bool) -> dict | None:
    key = entry["key"]
    upper = key.upper()
    if upper.startswith(FORCE_ENV_PREFIX):
        if not unwrap_force:
            return None
        key = key[len(FORCE_ENV_PREFIX) :]
        upper = key.upper()
        if _internal_secret(key):
            return None
    elif upper in strip or _internal_secret(key):
        return None
    return {"key": upper, "value": entry["value"]}


def plan_exec_env(facts: dict) -> dict:
    strip = {key.upper() for key in facts["strip_keys"]}
    kept: dict[str, str] = {}
    dropped: set[str] = set()
    for group, unwrap_force in ((facts["base"], False), (facts["extra"], facts["unwrap_force"])):
        for entry in group:
            projected = _project_one(entry, strip, unwrap_force)
            if projected is None:
                folded = (
                    entry["key"][len(FORCE_ENV_PREFIX) :]
                    if unwrap_force and entry["key"].upper().startswith(FORCE_ENV_PREFIX)
                    else entry["key"]
                )
                dropped.add(folded.upper())
            else:
                kept[projected["key"]] = projected["value"]
    return {
        "kept": [{"key": key, "value": kept[key]} for key in sorted(kept)],
        "dropped": sorted(dropped),
        "timeout_s": EXEC_TIMEOUT_S,
        "redact_output": True,
        "own_process_group": True,
        "cwd_required": True,
        "force_prefix": FORCE_ENV_PREFIX,
    }


def mirror(facts: dict) -> dict:
    catalog = project_catalog(facts["catalog"])
    discovery = discover(facts["discovery"], catalog)
    execution = execute(facts["execution"], facts["catalog"], catalog)
    exec_env = plan_exec_env(facts["env"])
    reasons: list[str] = []
    if discovery["refusal"] != "none":
        reasons.append(f"discovery:{discovery['refusal']}:{discovery['detail']}")
    if execution["refusal"] != "none":
        reasons.append(f"execution:{execution['refusal']}:{execution['detail']}")
    if exec_env["dropped"]:
        reasons.append(f"env:dropped:{len(exec_env['dropped'])}")
    return {
        "catalog": catalog,
        "discovery": discovery,
        "execution": execution,
        "exec_env": exec_env,
        "fail_closed": discovery["refusal"] != "none" or execution["refusal"] != "none",
        "reasons": reasons,
    }


# --------------------------------------------------------------------------- #
# Case builders
# --------------------------------------------------------------------------- #

HOME = "/home/u/.hermes"
HOMES = {"default": HOME, "alpha": f"{HOME}/profiles/alpha"}
OUTPUTS = {
    "help": "Available commands:",
    "commands": "Available commands:",
    "status": "Session idle",
    "context": "Conversation: 2 messages",
    "version": "hermes 1.0",
    "whoami": "user-1",
    "title": "Renamed session",
}


def entry(
    name: str,
    source: str = "builtin",
    description: str = "",
    category: str = "",
    aliases: tuple[str, ...] = (),
    visible: bool = True,
    hidden: bool = False,
    argument_mode: str = "",
    subcommands: tuple[str, ...] = (),
) -> dict:
    return {
        "name": name, "source": source, "description": description, "category": category,
        "aliases": list(aliases), "catalog_visible": visible, "hidden": hidden,
        "argument_mode": argument_mode, "subcommands": list(subcommands),
    }


def quick(
    name: str,
    kind: str = "alias",
    target: str = "",
    command: str = "",
    description: str = "",
) -> dict:
    return {
        "name": name, "kind": kind, "target": target, "command": command,
        "description": description,
    }


def plugin(name: str, description: str = "", registered: bool = True) -> dict:
    return {"name": name, "description": description or f"/{name} plugin", "registered": registered}


def skill(
    key: str,
    name: str | None = None,
    description: str = "",
    usage: int = 0,
    origin: str = "local",
) -> dict:
    return {
        "key": key, "name": name or key.lstrip("/"), "description": description or f"Skill {key}",
        "usage": usage, "origin": origin,
    }


def desktop(
    name: str,
    disposition: str = "exec",
    reason: str = "",
    action: str = "",
) -> dict:
    return {"name": name, "disposition": disposition, "reason": reason, "action": action}


def base_catalog() -> dict:
    """Registry rows + the desktop dispositions dumped for this subset (JSON null -> exec)."""
    return {
        "entries": [
            entry("/help", description="Show available commands", category="Info", aliases=("/commands", "/h")),
            entry("/status", description="Show session status", category="Session", aliases=("/st",)),
            entry("/context", description="Show context usage", category="Session", aliases=("/ctx",)),
            entry("/version", description="Show version", category="Info"),
            entry("/whoami", description="Show current user", category="Info"),
            entry("/title", description="Rename session", category="Session"),
            entry("/model", description="Switch model", category="Session", hidden=True),
            entry("/export", description="Export profile", category="Session"),
            entry("/worktree", description="Open worktree", category="Session"),
        ],
        "quick": [],
        "plugins": [],
        "skills": [],
        "bundles": [],
        "desktop": [
            desktop("/help", "action", action="help"),
            desktop("/commands", "exec"),
            desktop("/status", "rpc", action="session.status"),
            desktop("/context", "exec"),
            desktop("/version", "exec"),
            desktop("/whoami", "exec"),
            desktop("/title", "action", action="title"),
            desktop("/model", "hidden"),
            desktop("/export", "exec"),
            desktop("/worktree", "unavailable", "terminal"),
        ],
    }


def discovery(
    capabilities: tuple[str, ...] = ("session:read",),
    actor: str = HOME,
    authority: str = HOME,
    requested: str | None = None,
    homes: dict[str, str] | None = None,
    session_id: str | None = None,
    session_exists: bool = False,
    completion: bool = False,
    text: str = "/",
    params_valid: bool = True,
    warning: str = "",
    plugin_error: str = "",
) -> dict:
    return {
        "capabilities": list(capabilities), "actor_profile": actor,
        "authority_profile": authority, "requested_profile": requested,
        "profile_homes": dict(homes if homes is not None else HOMES),
        "session_id": session_id, "session_exists": session_exists, "completion": completion,
        "text": text, "params_valid": params_valid, "warning": warning,
        "plugin_discovery_error": plugin_error,
    }


def execution(
    command: str = "/status",
    name: str = "",
    arg: str = "",
    dispatch: bool = False,
    params_valid: bool = True,
    capabilities: tuple[str, ...] = ("session:read",),
    actor: str = HOME,
    authority: str = HOME,
    requested: str | None = None,
    homes: dict[str, str] | None = None,
    source_registered_local: bool = True,
    caller_fields: tuple[str, ...] = (),
    state: str = "idle",
    mid_turn_allowed: bool = False,
    drain: bool = False,
    slash_access_denied: bool = False,
    cwd_available: bool = True,
    skill_keys: tuple[str, ...] = (),
    skill_name: str = "",
    skill_message: str = "",
    skill_display: str = "",
    skill_notice: str = "",
    outputs: dict[str, str] | None = None,
) -> dict:
    return {
        "command_text": command, "name": name, "arg": arg, "dispatch": dispatch,
        "params_valid": params_valid, "capabilities": list(capabilities),
        "actor_profile": actor, "authority_profile": authority, "requested_profile": requested,
        "profile_homes": dict(homes if homes is not None else HOMES),
        "source_registered_local": source_registered_local, "caller_fields": list(caller_fields),
        "execution_state": state, "mid_turn_allowed": mid_turn_allowed, "drain_rejecting": drain,
        "slash_access_denied": slash_access_denied, "cwd_available": cwd_available,
        "skill_keys": list(skill_keys), "skill_name": skill_name, "skill_message": skill_message,
        "skill_display": skill_display, "skill_notice": skill_notice,
        "reviewed_outputs": dict(outputs if outputs is not None else OUTPUTS),
    }


def envf(
    base: tuple[tuple[str, str], ...] = (),
    extra: tuple[tuple[str, str], ...] = (),
    strip: tuple[str, ...] = (),
    unwrap: bool = True,
) -> dict:
    return {
        "base": [{"key": key, "value": value} for key, value in base],
        "extra": [{"key": key, "value": value} for key, value in extra],
        "strip_keys": list(strip), "unwrap_force": unwrap,
    }


def make_facts(
    catalog: dict | None = None,
    disc: dict | None = None,
    exe: dict | None = None,
    env: dict | None = None,
) -> dict:
    return {
        "catalog": copy.deepcopy(catalog if catalog is not None else base_catalog()),
        "discovery": copy.deepcopy(disc if disc is not None else discovery()),
        "execution": copy.deepcopy(exe if exe is not None else execution()),
        "env": copy.deepcopy(env if env is not None else envf()),
    }


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, facts: dict) -> None:
        expected = mirror(facts)
        assert tuple(facts) == FACT_KEYS
        assert tuple(expected) == VERDICT_KEYS
        assert tuple(expected["catalog"]) == CATALOG_VERDICT_KEYS
        for row in expected["catalog"]["rows"]:
            assert tuple(row) == ROW_KEYS
        assert tuple(expected["discovery"]) == DISCOVERY_VERDICT_KEYS
        assert tuple(expected["execution"]) == EXECUTION_VERDICT_KEYS
        assert tuple(expected["exec_env"]) == ENV_VERDICT_KEYS
        recorded.append({"name": name, "input": facts, "expected": expected})

    # ── catalog projection + discovery gates ───────────────────────────────── #
    add("catalog_builtins_aliases_and_tui_extras", make_facts(disc=discovery(text="/")))
    add(
        "catalog_hidden_registry_rows_are_not_suggested",
        make_facts(disc=discovery(text="/")),
    )
    quick_cat = base_catalog()
    quick_cat["quick"] = [
        quick("build", "alias", "/status", description="status shortcut"),
        quick("deploy", "exec", command="echo ship", description="deploy now"),
        quick("zzz", "other"),
    ]
    quick_cat["plugins"] = [plugin("ship-it", "Ship it"), plugin("shadow", "Hidden", False)]
    quick_cat["skills"] = [
        skill("/pdf", "pdf", "Read PDFs", usage=4, origin="hub"),
        skill("/old-bundle", "old", "Bundled", usage=0, origin="bundled"),
    ]
    quick_cat["bundles"] = [skill("/bundle-a", "bundle a", "Bundle A")]
    # Extension rows have no offline registry disposition (the JSON dump only covers built-ins);
    # the desktop table treats them as offered exec even when curation hides the popover row.
    add(
        "catalog_quick_plugin_skill_bundle_extensions_flow",
        make_facts(catalog=quick_cat, disc=discovery(text="/")),
    )

    collide = base_catalog()
    collide["plugins"] = [plugin("status", "A colliding plugin"), plugin("zeta", "Visible plugin")]
    add("catalog_plugin_collision_skipped", make_facts(catalog=collide, disc=discovery(text="/")))

    extra_collide = base_catalog()
    extra_collide["entries"].append(entry("/logs", "builtin", "Registry logs", "Tools"))
    add("catalog_tui_extra_collision_registry_wins", make_facts(catalog=extra_collide, disc=discovery(text="/")))

    add(
        "discovery_profile_actor_mismatch",
        make_facts(disc=discovery(actor=f"{HOME}/profiles/alpha")),
    )
    add("discovery_capability_missing", make_facts(disc=discovery(capabilities=())))
    add("discovery_invalid_params", make_facts(disc=discovery(params_valid=False)))
    add(
        "discovery_missing_session_refused",
        make_facts(disc=discovery(session_id="sess-1", session_exists=False)),
    )
    add(
        "discovery_foreign_profile_refused",
        make_facts(disc=discovery(requested="alpha")),
    )
    add(
        "discovery_own_named_profile_accepted",
        make_facts(disc=discovery(requested="default")),
    )
    add(
        "discovery_completion_prefix_items_and_offset",
        make_facts(disc=discovery(completion=True, text="/st")),
    )
    add(
        "discovery_browsing_prunes_unused_bundled_skill",
        make_facts(catalog=quick_cat, disc=discovery(completion=True, text="/")),
    )
    add(
        "discovery_warnings_are_passed_through",
        make_facts(
            disc=discovery(warning="skill discovery unavailable: disk", plugin_error="bad plugin"),
        ),
    )

    # ── reviewed local execution ───────────────────────────────────────────── #
    add("exec_help_alias_local_read", make_facts(exe=execution(command="/h arg")))
    add(
        "exec_status_alias_with_arg",
        make_facts(exe=execution(command="/st now")),
    )
    add(
        "exec_dispatch_form_name_and_arg",
        make_facts(exe=execution(name="context", arg="all", dispatch=True)),
    )
    add(
        "exec_status_mid_turn_plain_allowed",
        make_facts(exe=execution(state="running")),
    )
    add(
        "exec_whoami_mid_turn_idle_only_busy",
        make_facts(exe=execution(command="/whoami", state="running")),
    )
    add(
        "exec_title_query_needs_control",
        make_facts(exe=execution(command="/title ?", capabilities=("session:read",))),
    )
    add(
        "exec_title_query_with_control",
        make_facts(
            exe=execution(
                command="/title ?", capabilities=("session:read", "session:control")
            )
        ),
    )
    add(
        "exec_prompt_command_not_reviewed",
        make_facts(exe=execution(command="/plan")),
    )
    add(
        "exec_lifecycle_command_unsupported",
        make_facts(exe=execution(command="/quit")),
    )
    add(
        "exec_client_local_command_refusal_hint",
        make_facts(exe=execution(command="/worktree")),
    )
    add(
        "exec_export_hint",
        make_facts(exe=execution(command="/export")),
    )

    # ── skill / quick / plugin routing ─────────────────────────────────────── #
    skill_facts = make_facts(
        exe=execution(
            command="/pdf summarize",
            capabilities=("session:read", "session:submit"),
            skill_keys=("/pdf",),
            skill_name="pdf",
            skill_message="[IMPORTANT: The user has invoked the \"pdf\" skill]",
            skill_display="pdf skill",
        )
    )
    skill_facts["catalog"]["skills"] = [skill("/pdf", "pdf", "Read PDFs")]
    add("exec_skill_directive", skill_facts)

    no_submit = copy.deepcopy(skill_facts)
    no_submit["execution"]["capabilities"] = ["session:read"]
    add("exec_skill_without_submit_capability", no_submit)

    stacked = copy.deepcopy(skill_facts)
    stacked["execution"].update(
        command_text="/pdf /summarize explain",
        skill_name="pdf, summarizer",
        skill_notice="skipped missing: /ghost",
    )
    stacked["execution"]["skill_keys"] = ["/pdf", "/summarize"]
    add("exec_stacked_skill_directive", stacked)

    alias_to_skill = make_facts(
        exe=execution(
            command="/docs explain",
            capabilities=("session:read", "session:submit"),
            skill_keys=("/pdf",),
            skill_name="pdf",
            skill_message="[skill: pdf]",
            skill_display="pdf skill",
        )
    )
    alias_to_skill["catalog"]["quick"] = [quick("docs", "alias", "/pdf")]
    add("exec_quick_alias_to_skill_merges_args", alias_to_skill)

    cycle = make_facts(exe=execution(command="/a"))
    cycle["catalog"]["quick"] = [
        quick("a", "alias", "/b"),
        quick("b", "alias", "/a"),
    ]
    add("exec_quick_alias_cycle_refused", cycle)

    quick_exec = make_facts(
        exe=execution(
            command="/deploy --tag=1",
            capabilities=("session:read", "session:control"),
        )
    )
    quick_exec["catalog"]["quick"] = [
        quick("deploy", "exec", command="echo ship", description="deploy"),
    ]
    add("exec_quick_exec_runs_in_runner_env", quick_exec)

    quick_no_cwd = copy.deepcopy(quick_exec)
    quick_no_cwd["execution"]["cwd_available"] = False
    add("exec_quick_exec_without_cwd_refused", quick_no_cwd)

    plugin_exec = make_facts(
        exe=execution(
            command="/ship-it now",
            capabilities=("session:read", "session:control"),
        )
    )
    plugin_exec["catalog"]["plugins"] = [plugin("ship-it", "Ship it")]
    add("exec_plugin_command_runs_in_runner", plugin_exec)

    underscore = copy.deepcopy(plugin_exec)
    underscore["execution"]["command_text"] = "/ship_it now"
    underscore["catalog"]["plugins"] = [plugin("ship_it", "Ship it")]
    add("exec_plugin_exact_underscore_name_wins", underscore)

    denied = copy.deepcopy(plugin_exec)
    denied["execution"]["slash_access_denied"] = True
    add("exec_plugin_slash_access_denied", denied)

    busy_runner = copy.deepcopy(plugin_exec)
    busy_runner["execution"]["execution_state"] = "running"
    add("exec_plugin_mid_turn_refused", busy_runner)

    drain = make_facts(exe=execution(command="/status", drain=True))
    add("exec_drain_rejects_plain_read", drain)

    unsupported_type = make_facts(exe=execution(command="/mystery"))
    unsupported_type["catalog"]["quick"] = [quick("mystery", "other")]
    add("exec_unsupported_quick_type", unsupported_type)

    # ── hard gates ─────────────────────────────────────────────────────────── #
    add(
        "exec_caller_supplied_source_refused",
        make_facts(exe=execution(caller_fields=("source", "platform"))),
    )
    add(
        "exec_unregistered_source_refused",
        make_facts(exe=execution(source_registered_local=False)),
    )
    add(
        "exec_profile_mismatch_refused",
        make_facts(exe=execution(requested="alpha")),
    )
    add(
        "exec_missing_read_capability_refused",
        make_facts(exe=execution(capabilities=())),
    )
    add(
        "exec_dispatch_name_with_arg_invalid",
        make_facts(exe=execution(name="status now", dispatch=True)),
    )
    add("exec_empty_command_invalid", make_facts(exe=execution(command="")))
    add(
        "exec_invalid_params_refused",
        make_facts(exe=execution(params_valid=False)),
    )

    # ── sanitized exec env ─────────────────────────────────────────────────── #
    add(
        "exec_env_scrubs_secrets_and_unwraps_trusted_force",
        make_facts(
            env=envf(
                base=(
                    ("PATH", "/usr/bin"),
                    ("OPENAI_API_KEY", "sk-secret"),
                    ("gh_token", "secret"),
                    ("_HERMES_FORCE_TEAM_VAR", "base-must-not-unwrap"),
                    ("HERMES_BRIDGED_CLIENT_TOKEN", "bridge"),
                ),
                extra=(
                    ("_HERMES_FORCE_TEAM_VAR", "safe"),
                    ("_HERMES_FORCE_HERMES_MODEL_API_KEY", "still-secret"),
                    ("SESSION_ID", "sess-1"),
                ),
                strip=("OPENAI_API_KEY", "GH_TOKEN", "SESSION_ID"),
            )
        ),
    )
    add(
        "exec_env_base_force_never_unwraps",
        make_facts(
            env=envf(
                base=(("_HERMES_FORCE_TEAM_VAR", "no"), ("AUXILIARY_X_API_KEY", "secret")),
                unwrap=False,
            )
        ),
    )
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        assert tuple(case["input"]["catalog"]) == CATALOG_KEYS
        assert tuple(case["input"]["discovery"]) == DISCOVERY_KEYS
        assert tuple(case["input"]["execution"]) == EXECUTION_KEYS, case["name"]
        assert tuple(case["input"]["env"]) == ENV_KEYS
        for item in case["input"]["catalog"]["entries"]:
            assert tuple(item) == ENTRY_KEYS
        for item in case["input"]["catalog"]["quick"]:
            assert tuple(item) == QUICK_KEYS
        for item in case["input"]["catalog"]["plugins"]:
            assert tuple(item) == PLUGIN_KEYS
        for item in case["input"]["catalog"]["skills"] + case["input"]["catalog"]["bundles"]:
            assert tuple(item) == SKILL_KEYS
        for item in case["input"]["catalog"]["desktop"]:
            assert tuple(item) == DESKTOP_KEYS
        for group in ("base", "extra"):
            for item in case["input"]["env"][group]:
                assert tuple(item) == ENV_ENTRY_KEYS
    return recorded


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "reviewed_read": list(REVIEWED_READ),
        "reviewed_control": list(REVIEWED_CONTROL),
        "always_allowed_for_users": list(ALWAYS_ALLOWED_FOR_USERS),
        "plain_mid_turn": list(PLAIN_MID_TURN),
        "idle_only": list(IDLE_ONLY),
        "tui_hidden": list(TUI_HIDDEN),
        "tui_extra": [list(item) for item in TUI_EXTRA],
        "exec_timeout_s": EXEC_TIMEOUT_S,
        "completion_limit": COMPLETION_LIMIT,
        "force_env_prefix": FORCE_ENV_PREFIX,
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": list(VERDICT_KEYS),
        "cases": cases(),
    }


def main() -> None:
    fixture = build()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"wrote {OUT} ({len(fixture['cases'])} cases)")


if __name__ == "__main__":
    main()
