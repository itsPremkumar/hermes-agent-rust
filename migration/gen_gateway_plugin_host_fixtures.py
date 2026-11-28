"""Record the plugin host / loader / published-API decision contract from pinned Python.

Source of truth (read with :mod:`ast`, never imported — every module here has heavy
imports or process/filesystem side effects at import time):

  * ``hermes_cli/plugin_host.py`` — parent host lifecycle, the frozen ``ctx`` replay and
    the reserved-method refusal, the restart budget and the per-profile secret handoff.
  * ``hermes_cli/plugin_isolation.py`` — isolation-mode resolution, the in-process import
    refusal and the four ``ctx`` boundary tables.
  * ``hermes_cli/plugins_manifest.py`` — valid/auto-detected plugin kinds.
  * ``plugins/plugin_loader.py`` — the plugin directory-name guard and import-safety.
  * ``hermes_cli/plugins_load_guard.py`` — the frozen registrar surface.
  * ``hermes_cli/plugins_transaction.py`` — staged publish phases and their rollback.
  * ``hermes_cli/plugin_validate_private_imports.py``, ``scripts/boundary_lint.py`` and
    ``hermes_cli/data/plugin_api.json`` — the published-API test and the boundary baseline.
  * ``plugins/AGENTS.md`` — "plugins never touch core", the host invariants.

The native decision core is ``rust/hermes_backend/src/gateway_plugin_host.rs``; its byte
replay is ``rust/hermes_backend/tests/gateway_plugin_host_parity.rs``; the freshness guard
is ``migration/test_gateway_plugin_host_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_plugin_host_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_HOST = _REPO / "hermes_cli" / "plugin_host.py"
_ISOLATION = _REPO / "hermes_cli" / "plugin_isolation.py"
_MANIFEST = _REPO / "hermes_cli" / "plugins_manifest.py"
_LOADER = _REPO / "plugins" / "plugin_loader.py"
_LOAD_GUARD = _REPO / "hermes_cli" / "plugins_load_guard.py"
_TRANSACTION = _REPO / "hermes_cli" / "plugins_transaction.py"
_PRIVATE = _REPO / "hermes_cli" / "plugin_validate_private_imports.py"
_BOUNDARY = _REPO / "scripts" / "boundary_lint.py"
_API = _REPO / "hermes_cli" / "data" / "plugin_api.json"
_PLUGINS_DOC = _REPO / "plugins" / "AGENTS.md"
OUT = _REPO / "migration" / "fixtures" / "gateway_plugin_host.json"


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _literal(node: ast.AST) -> Any:
    """ast.literal_eval plus the ``frozenset({...})`` / ``set({...})`` wrappers Python uses."""
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
        if node.func.id in {"frozenset", "set"} and len(node.args) == 1:
            return _literal(node.args[0])
    if isinstance(node, ast.Set):
        return {ast.literal_eval(element) for element in node.elts}
    return ast.literal_eval(node)


def _assign_literal(tree: ast.Module, name: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return _literal(node.value)
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _literal(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _assign_call_arg(tree: ast.Module, name: str) -> str:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ):
            call = node.value
            if isinstance(call, ast.Call) and call.args:
                return ast.literal_eval(call.args[0])
    raise AssertionError(f"missing call assignment {name}")


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _contains_string(tree: ast.Module, value: str) -> bool:
    return any(
        isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree)
    )


def _source_has(path: Path, needle: str) -> bool:
    """Identifiers and doc substrings an exact ast.Constant check cannot see."""
    return needle in path.read_text(encoding="utf-8")


def _verify_python_contract() -> dict[str, Any]:
    """Pin every constant/table the Rust core relies on; drift fails at import time."""
    host = _module(_HOST)
    isolation = _module(_ISOLATION)
    manifest = _module(_MANIFEST)
    loader = _module(_LOADER)
    guard = _module(_LOAD_GUARD)
    transaction = _module(_TRANSACTION)
    private = _module(_PRIVATE)
    boundary = _module(_BOUNDARY)

    for name in ("PluginHost", "_serve_ctx", "_serve_facade", "_encode_for_host"):
        assert name in _all_functions(host) or any(
            isinstance(node, ast.ClassDef) and node.name == name for node in host.body
        ), f"missing plugin host helper {name}"
    assert _assign_literal(host, "_HOST_MODULE") == "hermes_cli.plugin_host_child"
    assert _assign_literal(host, "_START_TIMEOUT_SECS") == 30.0
    assert _assign_literal(host, "_SHUTDOWN_GRACE_SECS") == 3.0
    assert _assign_literal(host, "_RESTART_BUDGET") == 3
    assert _assign_literal(host, "_RESTART_WINDOW_SECS") == 600.0
    for marker in ("__callable__", "__object__", "ctx", "facade", "on_unload", "spawn_task"):
        assert _contains_string(host, marker), f"host wire marker {marker} drifted"

    assert _assign_literal(isolation, "ISOLATION_IN_PROCESS") == "in_process"
    assert _assign_literal(isolation, "ISOLATION_HOST") == "host"
    assert _assign_literal(isolation, "HOST_PROCESS_ENV") == "HERMES_PLUGIN_HOST_PROCESS"
    unsupported = _assign_literal(isolation, "HOST_UNSUPPORTED_CTX_METHODS")
    skipped = _assign_literal(isolation, "HOST_SKIPPED_CTX_METHODS")
    facades = _assign_literal(isolation, "HOST_REMOTE_FACADES")
    bases = _assign_literal(isolation, "HOST_OBJECT_BASES")
    degraded = _assign_literal(isolation, "HOST_DEGRADED_HOOKS")
    assert set(unsupported) == {
        "register_login_backend",
        "register_browser_page_backend",
        "register_platform",
        "register_platform_handler",
        "register_telegram_handler",
        "register_slack_action_handler",
        "register_dashboard_auth_provider",
        "register_approval_transport",
        "post_message",
        "apost_message",
        "fork_session",
    }, unsupported
    assert set(skipped) == {"register_cli_command"}, skipped
    assert set(facades) == {
        "state",
        "llm",
        "platform_actions",
        "subagent_lifecycle",
        "delegation_backends",
    }, facades
    assert set(bases) == {
        "register_image_gen_provider",
        "register_video_gen_provider",
        "register_web_search_provider",
        "register_browser_provider",
        "register_terminal_environment_provider",
        "register_secret_source",
        "register_tts_provider",
        "register_transcription_provider",
        "register_delegation_provider",
        "register_context_engine",
        "register_context_reference",
        "register_memory_provider",
    }, bases
    assert set(degraded) == {"pre_gateway_dispatch"}, degraded
    for name in ("isolation_mode", "in_process_import_refusal", "host_launcher"):
        assert name in _functions(isolation), f"missing isolation helper {name}"

    assert _assign_literal(manifest, "_VALID_PLUGIN_KINDS") == {
        "standalone",
        "backend",
        "exclusive",
        "platform",
        "model-provider",
    }
    assert _assign_literal(manifest, "SUPPORTED_MANIFEST_VERSION") == 2
    detect = next(
        node for node in manifest.body
        if isinstance(node, ast.FunctionDef) and node.name == "_detect_kind_from_source"
    )
    detected_kinds = {
        node.value
        for node in ast.walk(detect)
        if isinstance(node, ast.Constant) and node.value in {"exclusive", "model-provider"}
    }
    assert detected_kinds == {"exclusive", "model-provider"}, detected_kinds
    assert "_manifest_kind" in _functions(manifest)

    assert _assign_call_arg(loader, "_PLUGIN_NAME_RE") == r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"
    assert "load_plugin_module" in _functions(loader)
    assert _source_has(_LOADER, "in_process_import_refusal")

    assert "ignore_registrars_after_abandoned_load" in _functions(guard)
    assert _contains_string(guard, "register_") and _contains_string(guard, "subscribe")
    assert _contains_string(guard, "on_unload")

    assert "update_plugin" in _functions(transaction)
    assert "publish_plugin" in _functions(transaction)
    for phase_marker in (
        "staged", "surface_gate", "scan", "dependencies", "digest", "publish", "revision",
    ):
        assert _source_has(_TRANSACTION, phase_marker), f"transaction phase {phase_marker} drifted"

    assert _source_has(_PRIVATE, "plugin_api.json")
    for name in ("_public_api", "_private_target", "private_import_findings"):
        assert name in _functions(private), f"missing private-import helper {name}"
    assert _assign_literal(boundary, "DIRECTIONS") == ("module_to_core", "core_to_module")
    for name in ("module_to_core", "core_to_module", "tally", "regressions", "collect"):
        assert name in _functions(boundary), f"missing boundary helper {name}"
    assert "published plugin API" in _assign_literal(boundary, "FIX_HINT")

    api = json.loads(_API.read_text(encoding="utf-8-sig"))
    published = sorted({entry for group in api["groups"] for entry in group["entries"]})
    for known in (
        "hermes_cli.config",
        "hermes_cli.plugins:PluginContext",
        "agent.secret_scope",
        "gateway.platforms.base",
    ):
        assert known in published, f"published API lost {known}"

    doc = _PLUGINS_DOC.read_text(encoding="utf-8")
    assert "MUST NOT modify" in doc and "plugin_api.json" in doc
    assert "A host never spawns a host" in doc
    assert "one table" in doc and "never touch core" in doc.lower()

    return {
        "unsupported": tuple(sorted(unsupported)),
        "skipped": tuple(sorted(skipped)),
        "facades": tuple(sorted(facades)),
        "bases": tuple(sorted(bases)),
        "degraded": tuple(sorted(degraded)),
        "published": published,
        "restart_budget": 3,
        "restart_window": 600,
    }


CONTRACT = _verify_python_contract()
UNSUPPORTED = CONTRACT["unsupported"]
SKIPPED = CONTRACT["skipped"]
FACADES = CONTRACT["facades"]
BASES = CONTRACT["bases"]
DEGRADED = CONTRACT["degraded"]
PUBLISHED = CONTRACT["published"]
PUBLISHED_COUNT = len(PUBLISHED)
# A small, real subset keeps the fixture readable; the boundary cases use the full published set.
MINI_PUBLISHED = tuple(
    entry for entry in PUBLISHED
    if entry in {
        "agent.secret_scope", "gateway.platforms.base", "hermes_cli.config",
        "hermes_cli.plugins:PluginContext", "plugins.plugin_utils", "providers.base",
    }
)
assert len(MINI_PUBLISHED) == 6

VALID_KINDS = ("backend", "exclusive", "model-provider", "platform", "standalone")
DETECTABLE_KINDS = ("exclusive", "model-provider")
HOST_PROCESS_ENV = "HERMES_PLUGIN_HOST_PROCESS"
TXN_PHASES = (
    "stage", "carry_user_files", "read_manifest", "surface_gate", "name_check",
    "manifest_version", "scan", "copy_examples", "dependencies", "digest_check",
    "publish", "verify",
)
HOST_CTX_RESERVED = ("on_unload", "spawn_task")

FACT_KEYS = (
    "plugin", "isolation", "entrypoint", "ctx", "secret", "boundary", "transaction",
)
PLUGIN_KEYS = (
    "name", "kind", "kind_declared", "detected_kind", "source", "enabled", "disabled",
    "removed", "allow_removed",
)
ISOLATION_KEYS = ("mode", "host_process", "routed_to_host")
ENTRYPOINT_KEYS = ("name", "module_name", "entry")
CTX_KEYS = (
    "snapshot_methods", "called_method", "written_fields", "registration_kind",
    "registration_method", "registration_name", "capability", "granted_capabilities",
)
SECRET_KEYS = (
    "multiplex_active", "bound_profile", "caller_profile", "inherited_profiles",
    "requested_key", "available_keys",
)
BOUNDARY_KEYS = (
    "published_entries", "imports", "core_files_touched", "baseline_count", "observed_count",
)
IMPORT_KEYS = ("module", "name")
TRANSACTION_KEYS = (
    "operation", "phases_done", "failure_phase", "target_exists", "dependency_change",
    "interactive", "require_consent", "assume_consent", "pinned", "explicit_ref",
    "checkout_owned",
)
VERDICT_KEYS = (
    "kind", "enable", "isolation", "entrypoint", "ctx", "secret", "boundary",
    "transaction", "fail_closed", "reasons",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_plugin_host.rs
# --------------------------------------------------------------------------- #


def _valid_plugin_name(raw: str) -> bool:
    if not raw or len(raw) > 64 or not (raw[0].isascii() and raw[0].isalnum()):
        return False
    return all(ch.isascii() and (ch.isalnum() or ch in "_-") for ch in raw[1:])


def _valid_identifier(part: str) -> bool:
    return bool(part) and (part[0].isalpha() or part[0] == "_") and all(
        ch.isalnum() or ch == "_" for ch in part[1:]
    )


def _valid_module_name(raw: str) -> bool:
    return bool(raw) and all(_valid_identifier(part) for part in raw.split("."))


def _valid_entry(raw: str) -> bool:
    if not raw:
        return True
    module, sep, attr = raw.partition(":")
    return bool(sep) and bool(module) and (module.endswith(".py") or _valid_module_name(module)) \
        and _valid_identifier(attr)


def _normalize_isolation(raw: str, host_process: bool) -> str:
    if host_process:
        return "in_process"
    mode = raw.strip().lower().replace("-", "_")
    return mode if mode in ("in_process", "host") else "in_process"


def _normalize_kind(f: dict) -> tuple[str, str]:
    if not f["kind_declared"]:
        if f["detected_kind"].strip() in DETECTABLE_KINDS:
            return f["detected_kind"].strip(), "auto_detected"
        return "standalone", "defaulted"
    declared = f["kind"].strip().lower()
    if declared in VALID_KINDS:
        return declared, "declared"
    return "standalone", "unknown_defaulted"


def _classify_method(method: str, snapshot: list[str], in_host: bool) -> tuple[str, bool]:
    if not method or method.startswith("_") or method not in snapshot:
        return "not_snapshot", False
    if method in HOST_CTX_RESERVED:
        return "host_refused", False
    if method in UNSUPPORTED:
        return ("unsupported", False) if in_host else ("public", True)
    if method in SKIPPED:
        return ("skipped", True) if in_host else ("public", True)
    if method in DEGRADED:
        return "degraded", True
    return "public", True


def _api_import_allowed(module: str, name: str, published: set[str]) -> bool:
    if not name:
        return module in published
    return f"{module}.{name}" in published or f"{module}:{name}" in published \
        or (module in published and not name.startswith("_"))


def _rollback_step(phase: str) -> str | None:
    return {
        "publish": "restore_target",
        "dependencies": "restore_venv",
        "carry_user_files": "drop_carried_files",
        "stage": "discard_staged",
    }.get(phase)


def mirror(facts: dict) -> dict:
    """Byte-exact Python mirror of Rust ``decide``."""
    reasons: set[str] = set()

    kind_name, kind_reason = _normalize_kind(facts["plugin"])
    kind = {
        "normalized": kind_name,
        "valid": kind_reason != "unknown_defaulted",
        "reason": kind_reason,
    }
    if not kind["valid"]:
        reasons.add("kind:unknown_defaulted")

    p = facts["plugin"]
    if p["removed"] and not p["allow_removed"]:
        active, enable_reason = False, "removed_refused"
    elif p["disabled"]:
        active, enable_reason = False, "disabled"
    elif p["enabled"]:
        active, enable_reason = True, "enabled"
    else:
        active, enable_reason = False, "inactive"
    enable = {"active": active, "reason": enable_reason}
    if not active:
        reasons.add(f"enable:{enable_reason}")

    iso = facts["isolation"]
    resolved = _normalize_isolation(iso["mode"], iso["host_process"])
    host_required = resolved == "host"
    user_code = p["source"] != "bundled"
    iso_refusal = "in_process_user_import_refused" if user_code and host_required else ""
    isolation = {
        "resolved_mode": resolved,
        "user_code_host_required": host_required,
        "import_allowed": not bool(iso_refusal),
        "refusal": iso_refusal,
    }
    if not isolation["import_allowed"]:
        reasons.add("isolation:import_refused")

    ep = facts["entrypoint"]
    name_ok, module_ok, entry_ok = (
        _valid_plugin_name(ep["name"]),
        _valid_module_name(ep["module_name"]),
        _valid_entry(ep["entry"]),
    )
    ep_refusals: list[str] = []
    if not name_ok:
        ep_refusals.append("invalid_plugin_name")
    if not module_ok:
        ep_refusals.append("invalid_module_name")
    if not entry_ok:
        ep_refusals.append("invalid_entrypoint")
    if host_required and user_code and not iso["routed_to_host"]:
        ep_refusals.append("unrouted_user_import")
    entrypoint = {
        "name_valid": name_ok,
        "module_valid": module_ok,
        "entry_valid": entry_ok,
        "resolved": not ep_refusals,
        "refusal": ",".join(ep_refusals),
    }
    if not entrypoint["resolved"]:
        reasons.add(f"entrypoint:{entrypoint['refusal']}")

    c = facts["ctx"]
    in_host = host_required
    method_class, method_allowed = _classify_method(c["called_method"], c["snapshot_methods"], in_host)
    frozen = sorted({
        field for field in c["written_fields"]
        if field.startswith("_") or field in HOST_CTX_RESERVED or field not in c["snapshot_methods"]
    })
    known_registration = c["registration_kind"] in {"tool", "command", "hook", "provider", "locale"}
    if not c["registration_method"]:
        reg_allowed, reg_reason = False, "no_registration"
    elif not known_registration:
        reg_allowed, reg_reason = False, "unknown_registration_kind"
    elif c["registration_method"] not in c["snapshot_methods"]:
        reg_allowed, reg_reason = False, "not_in_snapshot"
    else:
        reg_class, _ = _classify_method(c["registration_method"], c["snapshot_methods"], in_host)
        if reg_class in ("not_snapshot", "host_refused", "unsupported"):
            reg_allowed, reg_reason = False, "method_unsupported"
        elif reg_class == "skipped":
            reg_allowed, reg_reason = False, "skipped_in_host"
        elif reg_class == "degraded":
            reg_allowed, reg_reason = False, "degraded_in_host"
        elif c["registration_kind"] == "tool" and c["capability"] == "tools.override" \
                and "tools.override" not in c["granted_capabilities"]:
            reg_allowed, reg_reason = False, "capability_not_granted"
        elif c["registration_kind"] == "provider" and c["registration_method"] not in BASES:
            reg_allowed, reg_reason = False, "no_object_base"
        else:
            reg_allowed, reg_reason = True, "registered"
    ctx = {
        "snapshot_count": len(c["snapshot_methods"]),
        "method": c["called_method"],
        "method_class": method_class,
        "method_allowed": method_allowed,
        "frozen_violations": frozen,
        "registration_allowed": reg_allowed,
        "registration_reason": reg_reason,
    }
    if not method_allowed:
        reasons.add(f"ctx:{method_class}")
    if frozen:
        reasons.add("ctx:frozen_fields")
    if not reg_allowed:
        reasons.add(f"registration:{reg_reason}")

    s = facts["secret"]
    bound, caller = bool(s["bound_profile"]), bool(s["caller_profile"])
    cross = bound and caller and s["bound_profile"] != s["caller_profile"] \
        and s["caller_profile"] not in s["inherited_profiles"]
    if cross:
        verdict, available, handoff = "cross_profile_denied", False, "refused"
    elif s["multiplex_active"] and not bound:
        verdict, available, handoff = "unscoped", False, "refused"
    elif not s["multiplex_active"] and not bound:
        verdict, available, handoff = "multiplex_inactive", False, "refused"
    else:
        verdict, available, handoff = "granted", s["requested_key"] in s["available_keys"], "profile_scope"
    secret = {"verdict": verdict, "key_available": available, "handoff": handoff}
    if handoff == "refused":
        reasons.add(f"secret:{verdict}")

    b = facts["boundary"]
    published = set(b["published_entries"])
    denied = sorted({
        (imp["module"] + "." + imp["name"]) if imp["name"] else imp["module"]
        for imp in b["imports"]
        if not _api_import_allowed(imp["module"], imp["name"], published)
    })
    core_touch = bool(b["core_files_touched"])
    lint = b["observed_count"] > b["baseline_count"]
    if core_touch:
        refusal = "core_file_touch"
    elif lint:
        refusal = "lint_regression"
    else:
        refusal = denied[0] if denied else ""
    boundary = {
        "allowed": not denied and not core_touch and not lint,
        "denied_imports": denied,
        "core_touch_refusal": core_touch,
        "lint_regression": lint,
        "refusal": refusal,
    }
    if not boundary["allowed"]:
        reasons.add(f"boundary:{refusal}")

    t = facts["transaction"]
    if t["pinned"] and not t["explicit_ref"] and t["operation"] == "update":
        txn_refusal = "pinned_refusal"
    elif not t["checkout_owned"]:
        txn_refusal = "no_owned_checkout"
    elif t["dependency_change"] and not t["interactive"] and not t["assume_consent"]:
        txn_refusal = "dependency_consent_required"
    elif t["require_consent"] and not t["assume_consent"] and not t["interactive"] and t["target_exists"]:
        txn_refusal = "active_replacement_consent_required"
    elif t["failure_phase"]:
        txn_refusal = f"phase_failed:{t['failure_phase']}"
    else:
        txn_refusal = ""

    if txn_refusal.startswith("phase_failed:"):
        failed = txn_refusal[len("phase_failed:"):]
        stop_at = (TXN_PHASES.index(failed) + 1) if failed in TXN_PHASES else 1
    elif not txn_refusal:
        stop_at = len(TXN_PHASES)
    else:
        stop_at = 0
    done = set(t["phases_done"])
    phases = [phase for index, phase in enumerate(TXN_PHASES) if index < stop_at and phase in done]
    rollback = [step for phase in reversed(phases) if (step := _rollback_step(phase)) is not None]
    if not rollback and "stage" in phases:
        rollback.append("discard_staged")
    committed = not txn_refusal and not t["failure_phase"] and len(phases) == len(TXN_PHASES)
    transaction = {
        "phases": phases,
        "rollback": rollback,
        "committed": committed,
        "refusal": txn_refusal,
    }
    if not committed:
        reasons.add(f"transaction:{txn_refusal}")

    return {
        "kind": kind,
        "enable": enable,
        "isolation": isolation,
        "entrypoint": entrypoint,
        "ctx": ctx,
        "secret": secret,
        "boundary": boundary,
        "transaction": transaction,
        "fail_closed": bool(reasons),
        "reasons": sorted(reasons),
    }


# --------------------------------------------------------------------------- #
# Case builders
# --------------------------------------------------------------------------- #

SNAPSHOT = tuple(sorted({
    "get_config", "has_plugin", "llm", "on_unload", "platform_actions",
    "pre_gateway_dispatch", "register_approval_transport", "register_browser_provider",
    "register_cli_command", "register_context_engine", "register_dashboard_auth_provider",
    "register_hook", "register_image_gen_provider", "register_locale_dir",
    "register_memory_provider", "register_platform", "register_secret_source",
    "register_tool", "set_config", "spawn_task", "state",
}))


def plugin(**overrides: Any) -> dict:
    result: dict[str, Any] = {
        "name": "demo", "kind": "standalone", "kind_declared": True, "detected_kind": "",
        "source": "bundled", "enabled": True, "disabled": False, "removed": False,
        "allow_removed": False,
    }
    result.update(overrides)
    assert tuple(result) == PLUGIN_KEYS
    return result


def isolation(**overrides: Any) -> dict:
    result: dict[str, Any] = {"mode": "in_process", "host_process": False, "routed_to_host": False}
    result.update(overrides)
    assert tuple(result) == ISOLATION_KEYS
    return result


def entrypoint(**overrides: Any) -> dict:
    result: dict[str, Any] = {
        "name": "demo", "module_name": "plugins.demo", "entry": "plugin.py:register",
    }
    result.update(overrides)
    assert tuple(result) == ENTRYPOINT_KEYS
    return result


def ctx(**overrides: Any) -> dict:
    result: dict[str, Any] = {
        "snapshot_methods": list(SNAPSHOT), "called_method": "register_tool",
        "written_fields": [], "registration_kind": "tool",
        "registration_method": "register_tool", "registration_name": "demo.tool",
        "capability": "", "granted_capabilities": [],
    }
    result.update(overrides)
    assert tuple(result) == CTX_KEYS
    return result


def secret(**overrides: Any) -> dict:
    result: dict[str, Any] = {
        "multiplex_active": True, "bound_profile": "alpha", "caller_profile": "alpha",
        "inherited_profiles": [], "requested_key": "OPAQUE_KEY", "available_keys": ["OPAQUE_KEY"],
    }
    result.update(overrides)
    assert tuple(result) == SECRET_KEYS
    return result


def boundary(**overrides: Any) -> dict:
    result: dict[str, Any] = {
        "published_entries": list(MINI_PUBLISHED), "imports": [], "core_files_touched": [],
        "baseline_count": 0, "observed_count": 0,
    }
    result.update(overrides)
    assert tuple(result) == BOUNDARY_KEYS
    for imp in result["imports"]:
        assert tuple(imp) == IMPORT_KEYS
    return result


def transaction(**overrides: Any) -> dict:
    result: dict[str, Any] = {
        "operation": "install", "phases_done": list(TXN_PHASES), "failure_phase": "",
        "target_exists": False, "dependency_change": False, "interactive": False,
        "require_consent": False, "assume_consent": False, "pinned": False,
        "explicit_ref": False, "checkout_owned": True,
    }
    result.update(overrides)
    assert tuple(result) == TRANSACTION_KEYS
    return result


def facts(**sections: Any) -> dict:
    result: dict[str, Any] = {
        "plugin": plugin(), "isolation": isolation(), "entrypoint": entrypoint(),
        "ctx": ctx(), "secret": secret(), "boundary": boundary(), "transaction": transaction(),
    }
    result.update(sections)
    assert tuple(result) == FACT_KEYS
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(cid: str, f: dict) -> None:
        expected = mirror(f)
        assert tuple(expected) == VERDICT_KEYS
        recorded.append({"id": cid, "input": f, "expected": expected})

    add("clean_bundled_register_tool", facts())
    add("user_host_routed_tool", facts(
        plugin=plugin(source="user"),
        isolation=isolation(mode="host", routed_to_host=True),
    ))
    add("unknown_kind_defaults", facts(plugin=plugin(kind="magic")))
    add("undeclared_auto_detected", facts(
        plugin=plugin(kind="", kind_declared=False, detected_kind="model-provider"),
    ))
    add("undeclared_defaults_standalone", facts(plugin=plugin(kind="", kind_declared=False)))
    add("kind_case_and_space_normalized", facts(plugin=plugin(kind=" Backend ")))
    add("disabled_wins_over_enabled", facts(plugin=plugin(enabled=True, disabled=True)))
    add("removed_catalog_refusal", facts(plugin=plugin(removed=True)))
    add("removed_with_installer_allow", facts(plugin=plugin(removed=True, allow_removed=True)))
    add("host_mode_unrouted_user_import", facts(
        plugin=plugin(source="user"), isolation=isolation(mode="host"),
    ))
    add("host_process_never_spawns_host", facts(
        plugin=plugin(source="user"), isolation=isolation(mode="host", host_process=True),
    ))
    add("unknown_isolation_mode_defaults", facts(isolation=isolation(mode="bogus")))
    add("host_dash_mode_normalized", facts(
        plugin=plugin(source="user"), isolation=isolation(mode="HOST", routed_to_host=True),
    ))
    add("unsafe_plugin_name", facts(entrypoint=entrypoint(name="../evil")))
    add("unsafe_module_name", facts(entrypoint=entrypoint(module_name="plugins..demo")))
    add("entrypoint_missing_attr", facts(entrypoint=entrypoint(entry="plugin.py:")))
    add("unsupported_ctx_method_in_host", facts(
        isolation=isolation(mode="host"), ctx=ctx(called_method="register_platform"),
    ))
    add("unsupported_ctx_method_in_process", facts(ctx=ctx(called_method="register_platform")))
    add("skipped_cli_command_in_host", facts(
        isolation=isolation(mode="host"),
        ctx=ctx(registration_kind="command", registration_method="register_cli_command"),
    ))
    add("command_in_process_allowed", facts(
        ctx=ctx(registration_kind="command", registration_method="register_cli_command"),
    ))
    add("frozen_fields_refused", facts(ctx=ctx(written_fields=["state", "_manager", "spawn_task"])))
    add("private_ctx_method_not_snapshot", facts(ctx=ctx(called_method="_serve_ctx")))
    add("tool_override_without_capability", facts(
        ctx=ctx(capability="tools.override"),
    ))
    add("tool_override_granted", facts(
        ctx=ctx(capability="tools.override", granted_capabilities=["tools.override"]),
    ))
    add("provider_without_object_base", facts(
        ctx=ctx(registration_kind="provider", registration_method="get_config"),
    ))
    add("provider_with_object_base", facts(
        ctx=ctx(registration_kind="provider", registration_method="register_context_engine"),
    ))
    add("secret_granted_hit", facts())
    add("secret_cross_profile", facts(secret=secret(caller_profile="beta")))
    add("secret_unscoped", facts(secret=secret(bound_profile="", caller_profile="")))
    add("secret_multiplex_inactive", facts(
        secret=secret(multiplex_active=False, bound_profile="", caller_profile=""),
    ))
    add("secret_inherited_child", facts(
        secret=secret(caller_profile="child-alpha", inherited_profiles=["child-alpha"]),
    ))
    add("published_module_import", facts(
        boundary=boundary(
            imports=[{"module": "hermes_cli.config", "name": "load_config_readonly"}],
        ),
    ))
    add("published_name_import", facts(
        boundary=boundary(
            published_entries=list(PUBLISHED),
            imports=[{"module": "hermes_cli.plugins", "name": "PluginContext"}],
        ),
    ))
    add("unpublished_import", facts(
        boundary=boundary(
            published_entries=list(PUBLISHED),
            imports=[{"module": "gateway.run", "name": "run_gateway"}],
        ),
    ))
    add("published_module_underscore_name", facts(
        boundary=boundary(imports=[{"module": "hermes_cli.config", "name": "_private"}]),
    ))
    add("core_file_touch", facts(boundary=boundary(core_files_touched=["cli.py"])))
    add("lint_regression", facts(boundary=boundary(baseline_count=2, observed_count=3)))
    add("txn_pinned_refusal", facts(transaction=transaction(operation="update", pinned=True)))
    add("txn_dependency_consent", facts(
        transaction=transaction(dependency_change=True),
    ))
    add("txn_active_replacement_consent", facts(
        transaction=transaction(require_consent=True, target_exists=True),
    ))
    add("txn_no_owned_checkout", facts(transaction=transaction(checkout_owned=False)))
    add("txn_phase_failed_rollback", facts(transaction=transaction(
        failure_phase="digest_check",
        phases_done=[phase for phase in TXN_PHASES if phase != "digest_check" and phase != "publish"
                     and phase != "verify"],
    )))
    add("txn_clean_commit", facts())

    assert len({case["id"] for case in recorded}) == len(recorded)
    for case in recorded:
        assert tuple(case["input"]) == FACT_KEYS
        for key, shape in (
            ("plugin", PLUGIN_KEYS), ("isolation", ISOLATION_KEYS),
            ("entrypoint", ENTRYPOINT_KEYS), ("ctx", CTX_KEYS), ("secret", SECRET_KEYS),
            ("boundary", BOUNDARY_KEYS), ("transaction", TRANSACTION_KEYS),
        ):
            assert tuple(case["input"][key]) == shape
        for key in ("kind", "enable", "isolation", "entrypoint", "ctx", "secret", "boundary",
                    "transaction"):
            assert tuple(case["expected"][key]) == {
                "kind": ("normalized", "valid", "reason"),
                "enable": ("active", "reason"),
                "isolation": ("resolved_mode", "user_code_host_required", "import_allowed", "refusal"),
                "entrypoint": ("name_valid", "module_valid", "entry_valid", "resolved", "refusal"),
                "ctx": ("snapshot_count", "method", "method_class", "method_allowed",
                        "frozen_violations", "registration_allowed", "registration_reason"),
                "secret": ("verdict", "key_available", "handoff"),
                "boundary": ("allowed", "denied_imports", "core_touch_refusal", "lint_regression",
                             "refusal"),
                "transaction": ("phases", "rollback", "committed", "refusal"),
            }[key]
    return recorded


def build_fixture() -> dict:
    return {
        "schema": "hermes-gateway-plugin-host-v1",
        "partial": (
            "Pure decisions only: no module loading, no Python execution, no filesystem, env, "
            "clock, config, network, subprocess or plugin state; every input is an injected fact."
        ),
        "source": (
            "hermes_cli/plugin_host.py + plugin_isolation.py + plugins_manifest.py + "
            "plugins/plugin_loader.py + plugins_load_guard.py + plugins_transaction.py + "
            "plugin_validate_private_imports.py + scripts/boundary_lint.py + plugins/AGENTS.md"
        ),
        "host_process_env": HOST_PROCESS_ENV,
        "restart_budget": CONTRACT["restart_budget"],
        "restart_window_secs": CONTRACT["restart_window"],
        "published_entry_count": PUBLISHED_COUNT,
        "unsupported_ctx_methods": list(UNSUPPORTED),
        "skipped_ctx_methods": list(SKIPPED),
        "ctx_facades": list(FACADES),
        "object_bases": list(BASES),
        "degraded_hooks": list(DEGRADED),
        "valid_plugin_kinds": list(VALID_KINDS),
        "transaction_phases": list(TXN_PHASES),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": list(VERDICT_KEYS),
        "cases": cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
