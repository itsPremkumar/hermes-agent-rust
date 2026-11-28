"""Record deterministic PROCESS LIFECYCLE / CHILD ENV / SHUTDOWN decisions from the pinned sources.

Source of truth (read with :mod:`ast`, never imported -- no service, config,
socket, env, filesystem mutation, clock, store or process probe is touched):

  * ``gateway/status.py`` -- the canonical process-identity matchers
    (``_gateway_command_subcommand``, the strict ``looks_like_gateway_command_line``
    / ``looks_like_gateway_runtime_command_line`` wrappers and ``profile_flag_value``).
  * ``hermes_cli/gateway_supervised_restart.py`` -- SIGUSR1 handoff for an
    externally supervised gateway, the fresh supervised PID gate, and the
    systemd-any-unit restart refusal.
  * ``tools/environments/local.py`` -- ``served_profile_child_env``,
    ``strip_launch_profile_env``, ``_is_routed_home``, ``_carry_bridge_markers``.
  * ``gateway/run_shutdown.py`` / ``run_shutdown_session_end.py`` -- the
    ``_stop_impl`` phase order, resume-pending-before-drain, the five drain
    work classes and the bounded off-loop profile-scoped finalize.
  * ``hermes_cli/update_cmd.py`` / ``update_cmd_zip.py`` -- ZIP fallback
    preconditions, snapshot / rollback / verify gates and preserved entries.
  * ``hermes_cli/gateway_runtime_service.py`` / ``main_dashboard.py`` --
    per-platform service manager dispatch and systemd restart commands.
  * ``hermes_platform/resolver/core.py`` / ``app.py`` -- executable lookup goes
    through the resolver; ``agent/deadline.py::kill_process_tree`` -- the
    parent-first whole-tree teardown (``utils/process_tree.py`` is absent here).
  * root ``AGENTS.md`` (HX001/HX003) + ``hermes_cli/AGENTS.md`` -- canonical
    identity, explicit profile scope for child spawns and service installs.

The native core is ``rust/hermes_backend/src/gateway_lifecycle.rs``; its byte
replay is ``rust/hermes_backend/tests/gateway_lifecycle_parity.rs``; the
freshness guard is ``migration/test_gateway_lifecycle_parity.py``.

Run with the pinned test python (stdlib only):
    python migration/gen_gateway_lifecycle_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_STATUS = _REPO / "gateway" / "status.py"
_SUPERVISED = _REPO / "hermes_cli" / "gateway_supervised_restart.py"
_LOCAL = _REPO / "tools" / "environments" / "local.py"
_SHUTDOWN = _REPO / "gateway" / "run_shutdown.py"
_SHUTDOWN_END = _REPO / "gateway" / "run_shutdown_session_end.py"
_UPDATE = _REPO / "hermes_cli" / "update_cmd.py"
_UPDATE_ZIP = _REPO / "hermes_cli" / "update_cmd_zip.py"
_SERVICE = _REPO / "hermes_cli" / "gateway_runtime_service.py"
_DASHBOARD = _REPO / "hermes_cli" / "main_dashboard.py"
_PLATFORM_CORE = _REPO / "hermes_platform" / "resolver" / "core.py"
_PLATFORM_APP = _REPO / "hermes_platform" / "resolver" / "app.py"
_DEADLINE = _REPO / "agent" / "deadline.py"
_ROOT_AGENTS = _REPO / "AGENTS.md"
_CLI_AGENTS = _REPO / "hermes_cli" / "AGENTS.md"
OUT = _REPO / "migration" / "fixtures" / "gateway_lifecycle.json"

MODULE = "gateway_lifecycle"

# Fact key order == Rust struct field order == serde JSON field order.
IDENTITY_FACT_KEYS = (
    "text_present", "subcommand", "inline_source", "inline_bootstrap", "osascript_wrapper",
    "gateway_dedicated_entrypoint", "hermes_entrypoint", "gateway_token", "profile_flag_present",
    "profile_flag_named", "current_profile", "help_flag", "pid_start_time_verified",
    "home_assignment_matches", "profile_bound",
)
HANDOFF_FACT_KEYS = (
    "pid_valid", "externally_supervised", "supervisor_self_declared", "argv_marker",
    "systemd_owned_any_unit", "sigusr1_delivered", "old_pid_exited", "fresh_pid_registered",
    "fresh_pid_is_old", "still_working", "force", "detach", "profile_bound",
)
CHILD_FACT_KEYS = (
    "profile_bound", "target_home_set", "routed_home", "multiplex_active", "inherit_credentials",
    "hermes_home_pinned", "tmpdir_follows_home", "launch_residue_stripped", "secrets_scrubbed",
    "bridge_markers_stripped", "gate_env_stripped", "target_secrets_overlaid",
    "bootstrap_tokens_restored", "base_is_launch_environ",
)
SHUTDOWN_FACT_KEYS = (
    "watchdog_armed", "resume_pending_marked", "drain_complete", "drain_timed_out",
    "remaining_interrupted", "runtime_settled", "transcripts_flushed", "sessions_finalized",
    "pending_messages_flushed", "overflow_fifo_flushed", "adapters_torn_down",
    "session_dbs_closed", "runtime_status_flushed", "profile_scope_bound", "restart_requested",
    "signal_initiated",
)
UPDATE_FACT_KEYS = (
    "git_failed", "dep_install_failed", "windows", "checkout_untouched", "dirty_tree",
    "snapshot_id_present", "backup_mode_off", "all_profiles_snapshotted", "head_moved",
    "unexpected_branch", "syntax_error_in_pulled_code", "rollback_succeeded", "verify_fleet_ok",
    "restart_pending", "post_commit_failure",
)
SERVICE_FACT_KEYS = (
    "platform", "s6_running", "systemd_unit_present", "systemd_main_pid_verified", "user_scope",
    "sudo_available", "launchd_domain_resolved", "launchd_plist_present", "launchd_job_loaded",
    "windows_task_present", "windows_startup_entry", "profile_home_pinned",
    "service_user_resolvable", "profile_bound",
)
FACT_KEYS = {
    "identity": IDENTITY_FACT_KEYS,
    "handoff": HANDOFF_FACT_KEYS,
    "child": CHILD_FACT_KEYS,
    "shutdown": SHUTDOWN_FACT_KEYS,
    "update": UPDATE_FACT_KEYS,
    "service": SERVICE_FACT_KEYS,
}
VERDICT_FIELDS = {
    "identity": ("decision", "identity", "reason", "is_gateway", "hosting_runtime"),
    "handoff": ("decision", "handoff", "spawn_foreground", "signal", "reason"),
    "child": ("decision", "spawn", "reason"),
    "shutdown": ("decision", "next_phase", "flush_required", "may_exit", "exit_code"),
    "update": ("decision", "stage", "may_proceed", "rollback", "reason"),
    "service": ("decision", "backend", "command", "may_start", "reason"),
}


# --------------------------------------------------------------------------- #
# AST reads + import-time allowlist assertions
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assigned_value(tree: ast.Module, name: str) -> ast.expr:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            if any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
                return node.value
        elif isinstance(node, ast.AnnAssign):
            if isinstance(node.target, ast.Name) and node.target.id == name and node.value is not None:
                return node.value
    raise AssertionError(f"missing assignment for {name}")


def _literal(tree: ast.Module, name: str) -> Any:
    return ast.literal_eval(_assigned_value(tree, name))


def _function(tree: ast.Module, name: str) -> ast.FunctionDef | ast.AsyncFunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _unparse(node: ast.AST) -> str:
    return ast.unparse(node)


_STATUS_TREE = _module(_STATUS)
_SUPERVISED_TREE = _module(_SUPERVISED)
_LOCAL_TREE = _module(_LOCAL)
_SHUTDOWN_TREE = _module(_SHUTDOWN)
_SHUTDOWN_END_TREE = _module(_SHUTDOWN_END)
_UPDATE_TREE = _module(_UPDATE)
_UPDATE_ZIP_TREE = _module(_UPDATE_ZIP)
_SERVICE_TREE = _module(_SERVICE)
_DASHBOARD_TREE = _module(_DASHBOARD)
_PLATFORM_CORE_TREE = _module(_PLATFORM_CORE)
_PLATFORM_APP_TREE = _module(_PLATFORM_APP)
_DEADLINE_TREE = _module(_DEADLINE)

# Machine facts / executable lookup go through hermes_platform; the process
# tree teardown is the bounded parent-first snapshot in agent.deadline (the
# obsolete utils/process_tree.py is absent from this tree).
assert "locate_command" in {
    n.name for n in ast.walk(_PLATFORM_CORE_TREE)
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
}
assert "def locate(" in _unparse(_PLATFORM_APP_TREE)
assert "kill_process_tree" in {
    n.name for n in ast.walk(_DEADLINE_TREE)
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
}

# Canonical identity matcher: quote-aware tokens, inline-source peel, osascript
# refusal, dedicated entrypoints, profile-flag strip, strict run wrapper.
_IDENTITY_SRC = _unparse(_function(_STATUS_TREE, "_gateway_command_subcommand"))
for token in (
    "gateway/run.py", "gateway.run", "desktop-gateway.py", "hermes-gateway",
    "hermes-gateway.exe", "--profile", "-p", "--help", "osascript", "shlex.split",
):
    assert token in _IDENTITY_SRC, token
assert "hermes_cli.main" in _IDENTITY_SRC and "hermes_cli/main.py" in _IDENTITY_SRC
_IDENTITY_ENTRYPOINTS = (
    "desktop-gateway.py", "gateway.run", "gateway/run.py", "hermes", "hermes-gateway",
    "hermes-gateway.exe", "hermes.exe", "hermes_cli.main",
)
_STRICT_RUN = _unparse(_function(_STATUS_TREE, "looks_like_gateway_command_line"))
_WIDE_RUN = _unparse(_function(_STATUS_TREE, "looks_like_gateway_runtime_command_line"))
assert "== 'run'" in _STRICT_RUN and "_gateway_command_subcommand" in _STRICT_RUN
assert "in {'run', 'restart'}" in _WIDE_RUN
assert "profile_flag_value" in _unparse(_function(_STATUS_TREE, "profile_flag_value"))
PROFILE_FLAGS = ("-p", "--profile")
GATEWAY_IDENTITY_VERBS = ("run", "restart")

# Supervised restart handoff: the timeout, the self-declared marker and the
# no-fallback refusal are all load-bearing.
SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT = _literal(
    _SUPERVISED_TREE, "SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT"
)
assert SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT == 15.0
_DECLARES_SRC = _unparse(_function(_SUPERVISED_TREE, "gateway_declares_external_supervisor"))
_RESTART_SRC = _unparse(_function(_SUPERVISED_TREE, "restart_externally_supervised_gateway"))
_REFUSE_SRC = _unparse(_function(_SUPERVISED_TREE, "refuse_restart_of_service_managed_gateway"))
for token in ("--external-supervisor", "launch_supervisor", "identify_gateway", "'manual'"):
    assert token in _DECLARES_SRC, token
assert "_graceful_restart_via_sigusr1" in _RESTART_SRC
assert "exit(1)" in _RESTART_SRC and "spawn_foreground" not in _RESTART_SRC
assert "_systemd_owner_for_pid" in _REFUSE_SRC
assert "_systemd_restart_commands" in _REFUSE_SRC

# Child env: target home pin, routed residue strip, provenance-blind scrub and
# fail-closed scope are asserted from the real function bodies.
_CHILD_SRC = _unparse(_function(_LOCAL_TREE, "served_profile_child_env"))
for token in (
    "HERMES_HOME", "apply_scratch_tmp_env", "_is_routed_home", "strip_launch_profile_env",
    "_scrub_credentials", "UnscopedSecretError", "is_multiplex_active",
    "build_profile_secret_scope", "current_secret_scope", "_restore_bootstrap_tokens",
    "_carry_bridge_markers", "inherit_credentials",
):
    assert token in _CHILD_SRC, token
_ROUTED_SRC = _unparse(_function(_LOCAL_TREE, "_is_routed_home"))
assert "get_routing_process_hermes_home" in _ROUTED_SRC
_STRIP_SRC = _unparse(_function(_LOCAL_TREE, "strip_launch_profile_env"))
assert "strip_profile_gate_env" in _STRIP_SRC and "TERMINAL_" in _STRIP_SRC
_BRIDGE_SRC = _unparse(_function(_LOCAL_TREE, "_carry_bridge_markers"))
assert "own_profile" in _BRIDGE_SRC and "BRIDGED_ENV_MARKER_PREFIX" in _BRIDGE_SRC

# Shutdown: exact _stop_impl phase order, resume-pending before the drain wait,
# the five drain work classes, and the bounded profile-scoped finalize.
_STOP_IMPL = _function(_SHUTDOWN_TREE, "_stop_impl")
_calls: list[tuple[int, int, str]] = []
for node in ast.walk(_STOP_IMPL):
    if not isinstance(node, ast.Call):
        continue
    name = node.func.attr if isinstance(node.func, ast.Attribute) else (
        node.func.id if isinstance(node.func, ast.Name) else ""
    )
    if name.startswith("_stop_") or name == "settle_gateway_runtime":
        _calls.append((node.lineno, node.col_offset, name))
_order: list[str] = []
for _ln, _col, name in sorted(set(_calls)):
    if name not in _order:
        _order.append(name)
SHUTDOWN_PHASES = tuple(_order)
assert SHUTDOWN_PHASES == (
    "_stop_begin_teardown", "_stop_drain_active_work", "_stop_interrupt_remaining_work",
    "settle_gateway_runtime", "_stop_finalize_agents_and_adapters",
    "_stop_release_runtime_state", "_stop_quiesce_and_close_session_dbs",
    "_stop_persist_exit_state",
), SHUTDOWN_PHASES
_DRAIN_SRC = _unparse(_function(_SHUTDOWN_TREE, "_stop_drain_active_work"))
assert "mark_running_sessions_resume_pending" in _DRAIN_SRC
assert "mark_running_sessions_resume_pending" in _unparse(
    _function(_SHUTDOWN_TREE, "_mark_running_sessions_resume_pending")
)
_drain_doc = ast.get_docstring(_function(_SHUTDOWN_TREE, "_drain_work_counts")) or ""
assert "(agents, cron, api, deferred, delegations)" in _drain_doc, _drain_doc
DRAIN_WORK_KINDS = ("agents", "cron", "api", "deferred", "delegations")
_FINALIZE_SRC = _unparse(_function(_SHUTDOWN_END_TREE, "_finalize_session_off_loop"))
assert "_run_release_in_profile_scope" in _FINALIZE_SRC and "wait_for" in _FINALIZE_SRC
assert "_flush_agent_transcript_at_shutdown" in {
    n.name for n in ast.walk(_SHUTDOWN_TREE)
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
}
assert "flush_pending_to_file" in _unparse(
    _function(_SHUTDOWN_TREE, "_stop_release_runtime_state")
)

# Update pipeline: ZIP fallback preconditions, preserved top-level / nested
# entries, snapshot stage states and rollback / verify gates.
_ZIP_FALLBACK_SRC = _unparse(_function(_UPDATE_TREE, "_should_zip_fallback_on_update_error"))
for token in ("_is_windows", "_called_process_error_is_git", "run_checkout_untouched"):
    assert token in _ZIP_FALLBACK_SRC, token
_SNAPSHOT_SRC = _unparse(_function(_UPDATE_TREE, "_record_snapshot_stage"))
for token in ("success", "skipped", "failed"):
    assert token in _SNAPSHOT_SRC, token
assert "_rollback_if_pulled_syntax_error" in {
    n.name for n in ast.walk(_UPDATE_TREE)
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
}
assert "record_stage('verify'" in _unparse(_UPDATE_TREE) or "verify" in _unparse(_UPDATE_TREE)
ZIP_PRESERVED_TOP_LEVEL = tuple(sorted(_literal(_UPDATE_ZIP_TREE, "_ZIP_PRESERVED_TOP_LEVEL")))
assert ZIP_PRESERVED_TOP_LEVEL == (".env", ".git", ".venv", "node_modules", "venv")
ZIP_PRESERVED_NESTED = tuple(sorted(_literal(_UPDATE_ZIP_TREE, "_ZIP_PRESERVED_NESTED").items()))
assert ZIP_PRESERVED_NESTED == (
    ("apps", ("desktop/release", "desktop/dist", "desktop/dist-webapp", "desktop/build")),
    ("hermes_cli", ("web_dist",)),
    ("scripts", ("whatsapp-bridge/node_modules",)),
    ("ui-tui", ("dist", "packages/hermes-ink/dist")),
)
assert "_abort_zip_update_if_dirty_tree" in {
    n.name for n in ast.walk(_UPDATE_ZIP_TREE)
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
}

# Service managers: the platform table and the systemd command variants.
_DISPATCH_SRC = _unparse(_function(_SERVICE_TREE, "discover_existing_gateway_service"))
assert (
    "{'linux': _systemd, 'darwin': _launchd, 'win32': _windows, 'android': _no_supervisor}"
    in _DISPATCH_SRC
), _DISPATCH_SRC
assert "_s6_running()" in _DISPATCH_SRC and "unsupported_supervisor_platform" in _DISPATCH_SRC
SERVICE_PLATFORMS = (
    ("android", "_no_supervisor"), ("darwin", "_launchd"), ("linux", "_systemd"),
    ("win32", "_windows"),
)
_RESTART_CMDS_SRC = _unparse(_function(_DASHBOARD_TREE, "_systemd_restart_commands"))
assert "systemctl --user restart" in _RESTART_CMDS_SRC
assert "sudo systemctl restart" in _RESTART_CMDS_SRC
assert "launchctl" in _unparse(_function(_SERVICE_TREE, "_launchd"))
assert "schtasks.exe" in _unparse(_function(_SERVICE_TREE, "_windows"))

# Root invariants: canonical identity, explicit child scope, service home pin.
_ROOT_TEXT = _ROOT_AGENTS.read_text(encoding="utf-8")
_CLI_TEXT = _CLI_AGENTS.read_text(encoding="utf-8")
assert "HX003" in _ROOT_TEXT
assert "child spawns) binds the owning profile scope" in _ROOT_TEXT
assert "get_hermes_home()" in _ROOT_TEXT
assert "profile's `HERMES_HOME` (and `HOME` for the service user) explicitly" in _CLI_TEXT
assert "Process liveness is `(pid, start_time)` or the canonical matchers" in _CLI_TEXT
ROOT_HX003 = "HX003"
SCOPE_BIND_PHRASE = "child spawns) binds the owning profile scope"
SERVICE_HOME_PHRASE = "profile's `HERMES_HOME` (and `HOME` for the service user) explicitly"


# --------------------------------------------------------------------------- #
# Pure Python mirrors of gateway_lifecycle.rs
# --------------------------------------------------------------------------- #

def _verdict(kind: str, **fields: Any) -> dict[str, Any]:
    result = {name: fields[name] for name in VERDICT_FIELDS[kind]}
    assert tuple(result) == VERDICT_FIELDS[kind]
    return result


def identity_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def res(decision: str, identity: str, reason: str, gateway: bool, runtime: bool) -> dict[str, Any]:
        return _verdict(
            "identity", decision=decision, identity=identity, reason=reason,
            is_gateway=gateway, hosting_runtime=runtime,
        )

    if not f["text_present"]:
        return res("non_gateway", "other", "no_command_line", False, False)
    if f["osascript_wrapper"]:
        return res("refuse_ambiguous", "ambiguous", "osascript_wrapper_child", False, False)
    if f["inline_source"] and not f["inline_bootstrap"]:
        return res("refuse_ambiguous", "ambiguous", "inline_source_argv_is_data", False, False)
    if f["profile_flag_present"] and not f["profile_bound"]:
        return res("refuse_ambiguous", "ambiguous", "profile_flag_unbound", False, False)
    if (
        f["profile_flag_present"] and f["profile_flag_named"] and f["current_profile"]
        and f["profile_flag_named"].strip().lower() != f["current_profile"].strip().lower()
        and f["home_assignment_matches"]
    ):
        return res("refuse_ambiguous", "ambiguous", "profile_home_conflict", False, False)
    if (
        not f["hermes_entrypoint"] and not f["gateway_dedicated_entrypoint"]
        and f["gateway_token"]
    ):
        return res("refuse_ambiguous", "ambiguous", "bare_gateway_token", False, False)
    if f["help_flag"] and f["subcommand"]:
        return res("refuse_ambiguous", "ambiguous", "help_probe_not_identity", False, False)
    if f["gateway_dedicated_entrypoint"]:
        return res("run", "gateway_run", "dedicated_entrypoint", True, True)
    if f["subcommand"] == "run":
        return res("run", "gateway_run", "canonical_run", True, True)
    if f["subcommand"] in GATEWAY_IDENTITY_VERBS:
        return res("runtime", "gateway_runtime", "runtime_hosting_verb", False, True)
    return res("non_gateway", "other", "no_gateway_identity", False, False)


def handoff_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def res(decision: str, handoff: bool, foreground: bool, signal: str, reason: str) -> dict[str, Any]:
        return _verdict(
            "handoff", decision=decision, handoff=handoff, spawn_foreground=foreground,
            signal=signal, reason=reason,
        )

    if not f["pid_valid"]:
        return res("refuse_invalid_pid", False, False, "", "pid_not_checkable")
    if not f["profile_bound"]:
        return res("refuse_unbound", False, False, "", "restart_without_profile_scope")
    if f["systemd_owned_any_unit"]:
        return res("refuse_service_managed", False, False, "", "restart_through_unit")
    if f["externally_supervised"]:
        if not f["sigusr1_delivered"]:
            if f["still_working"]:
                return res("handoff_pending", True, False, "SIGUSR1", "old_gateway_still_draining")
            return res("refuse_handoff_failed", True, False, "SIGUSR1", "sigusr1_not_delivered")
        if f["fresh_pid_registered"] and not f["fresh_pid_is_old"]:
            return res("handoff_verified", True, False, "SIGUSR1", "fresh_supervised_pid")
        if f["still_working"]:
            return res("handoff_pending", True, False, "SIGUSR1", "supervisor_relaunch_pending")
        return res("refuse_handoff_failed", True, False, "SIGUSR1", "supervisor_did_not_relaunch")
    return res("manual_stop_foreground", False, True, "", "manual_fallback")


def child_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def res(decision: str, spawn: bool, reason: str) -> dict[str, Any]:
        return _verdict("child", decision=decision, spawn=spawn, reason=reason)

    if (
        f["multiplex_active"] and f["inherit_credentials"] and not f["target_home_set"]
        and (not f["profile_bound"] or not f["target_secrets_overlaid"])
    ):
        return res("refuse_unbound", False, "no_target_no_scope_under_multiplex")
    if not f["hermes_home_pinned"] or not f["tmpdir_follows_home"]:
        return res("refuse_home_pin", False, "target_home_not_pinned")
    if f["routed_home"]:
        if not f["launch_residue_stripped"]:
            return res("refuse_launch_residue", False, "launch_env_residue")
        if not f["secrets_scrubbed"]:
            return res("refuse_secret_scrub", False, "unprovenance_scrub_missing")
        if not f["gate_env_stripped"] or not f["bridge_markers_stripped"]:
            return res("refuse_gate_env", False, "inherited_gate_or_bridge_marker")
        if f["inherit_credentials"] and not f["target_secrets_overlaid"]:
            return res("refuse_credential_source", False, "target_secrets_not_overlaid")
        return res("spawn_scoped", True, "routed_profile_env_scoped")
    if f["inherit_credentials"]:
        if not f["target_secrets_overlaid"] and not f["profile_bound"]:
            return res("refuse_credential_source", False, "no_credential_scope")
        if not f["bootstrap_tokens_restored"] and f["base_is_launch_environ"]:
            return res("refuse_bootstrap_token", False, "bootstrap_token_missing")
    return res("spawn_own_profile", True, "own_profile_env")


def shutdown_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def res(decision: str, phase: str, flush: bool, code: int = -1) -> dict[str, Any]:
        return _verdict(
            "shutdown", decision=decision, next_phase=phase, flush_required=flush,
            may_exit=False, exit_code=code,
        )

    if not f["profile_scope_bound"]:
        return res("refuse_unbound", "none", False)
    if not f["watchdog_armed"]:
        return res("arm_watchdog", "_stop_impl", False)
    if not f["resume_pending_marked"]:
        return res("mark_resume_pending", "_stop_drain_active_work", False)
    if not f["drain_complete"]:
        return res("drain_active_work", "_stop_drain_active_work", False)
    if f["drain_timed_out"] and not f["remaining_interrupted"]:
        return res("interrupt_remaining_work", "_stop_interrupt_remaining_work", False)
    if not f["runtime_settled"]:
        return res("settle_runtime", "settle_gateway_runtime", False)
    if not f["transcripts_flushed"] or not f["sessions_finalized"]:
        return res("finalize_agents", "_stop_finalize_agents_and_adapters", True)
    if (
        not f["pending_messages_flushed"] or not f["overflow_fifo_flushed"]
        or not f["adapters_torn_down"]
    ):
        return res("release_runtime_state", "_stop_release_runtime_state", True)
    if not f["session_dbs_closed"]:
        return res("close_session_dbs", "_stop_quiesce_and_close_session_dbs", True)
    if not f["runtime_status_flushed"]:
        return res("persist_exit_state", "_stop_persist_exit_state", True)
    code = 1 if f["signal_initiated"] and not f["restart_requested"] else 0
    return _verdict(
        "shutdown", decision="exit_ready", next_phase="stop_return", flush_required=False,
        may_exit=True, exit_code=code,
    )


def update_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def res(decision: str, stage: str, proceed: bool, rollback: bool, reason: str) -> dict[str, Any]:
        return _verdict(
            "update", decision=decision, stage=stage, may_proceed=proceed,
            rollback=rollback, reason=reason,
        )

    if f["dirty_tree"] and not f["checkout_untouched"]:
        return res("refuse_dirty_tree", "snapshot", False, False, "unknown_dirtiness")
    if f["git_failed"] or f["dep_install_failed"]:
        if (
            f["git_failed"] and f["windows"] and f["checkout_untouched"]
            and not f["dep_install_failed"]
        ):
            return res("zip_fallback", "apply", True, False, "windows_git_file_io_broken")
        return res("refuse_zip_fallback", "apply", False, False, "zip_preconditions_unmet")
    if not f["snapshot_id_present"] and not f["backup_mode_off"]:
        return res("refuse_snapshot", "snapshot", False, False, "requested_backup_missing")
    if not f["all_profiles_snapshotted"] and not f["backup_mode_off"]:
        return res("refuse_partial_snapshot", "snapshot", False, False, "partial_snapshot")
    if f["unexpected_branch"]:
        return res("refuse_unexpected_branch", "apply", False, False, "branch_not_pinned")
    if not f["head_moved"]:
        return res("refuse_head_unchanged", "apply", False, False, "code_did_not_move")
    if f["syntax_error_in_pulled_code"]:
        if f["rollback_succeeded"]:
            return res("rolled_back", "rollback", False, True, "pre_pull_sha_restored")
        return res("refuse_rollback_failed", "rollback", False, True, "broken_tree_not_restored")
    if not f["verify_fleet_ok"]:
        return res("verify_failed", "verify", True, False, "post_commit_followup_owed")
    if f["restart_pending"]:
        return res("restart_pending", "verify", True, False, "fleet_restart_followup_owed")
    if f["post_commit_failure"]:
        return res("verify_failed", "report", True, False, "post_commit_followup_owed")
    return res("update_verified", "report", True, False, "verified")


def service_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def res(decision: str, backend: str, command: str, start: bool, reason: str) -> dict[str, Any]:
        return _verdict(
            "service", decision=decision, backend=backend, command=command,
            may_start=start, reason=reason,
        )

    if not f["profile_bound"]:
        return res("refuse_unbound", "none", "", False, "service_without_profile_scope")
    if not f["profile_home_pinned"] or not f["service_user_resolvable"]:
        return res("refuse_home_unpinned", "none", "", False, "empty_supervisor_environment")
    if f["s6_running"]:
        return res("s6_start", "s6", "s6 start", True, "s6_supervisor")
    platform = f["platform"]
    if platform == "linux":
        if not f["systemd_unit_present"]:
            return res("no_supervisor", "none", "", True, "unmanaged_start")
        if not f["systemd_main_pid_verified"]:
            return res("refuse_unverified_owner", "systemd", "", False, "main_pid_not_verified")
        if f["user_scope"]:
            command = "systemctl --user restart"
        elif f["sudo_available"]:
            command = "sudo -n systemctl restart"
        else:
            command = "systemctl restart"
        return res("systemd_restart", "systemd", command, True, "verified_unit_owner")
    if platform == "darwin":
        if f["launchd_domain_resolved"] and f["launchd_job_loaded"]:
            return res("launchctl_kickstart", "launchd", "launchctl kickstart", True, "resolved_domain")
        if f["launchd_plist_present"] and f["launchd_domain_resolved"]:
            return res("launchctl_bootstrap", "launchd", "launchctl bootstrap", True, "load_new_job")
        return res("no_supervisor", "none", "", True, "unmanaged_start")
    if platform == "win32":
        if f["windows_task_present"]:
            return res("schtasks_run", "windows", "schtasks.exe /Run /TN", True, "scheduled_task")
        if f["windows_startup_entry"]:
            return res("no_supervisor", "none", "", True, "startup_folder_no_manager")
        return res("no_supervisor", "none", "", True, "unmanaged_start")
    if platform == "android":
        return res("no_supervisor", "none", "", True, "no_supervisor_platform")
    return res("refuse_unsupported_platform", "none", "", False, "platform_not_in_table")


_MIRRORS = {
    "identity": identity_mirror,
    "handoff": handoff_mirror,
    "child": child_mirror,
    "shutdown": shutdown_mirror,
    "update": update_mirror,
    "service": service_mirror,
}


# --------------------------------------------------------------------------- #
# Case builders
# --------------------------------------------------------------------------- #

def _case(kind: str, name: str, **overrides: Any) -> dict[str, Any]:
    keys = FACT_KEYS[kind]
    string_keys = {
        "identity": ("subcommand", "profile_flag_named", "current_profile"),
        "service": ("platform",),
    }.get(kind, ())
    facts: dict[str, Any] = {
        key: ("" if key in string_keys else False) for key in keys
    }
    facts.update(overrides)
    assert tuple(facts) == keys
    return {"name": name, "input": facts, "expected": _MIRRORS[kind](facts)}


def build_identity_cases() -> list[dict[str, Any]]:
    return [
        _case("identity", "id_empty"),
        _case("identity", "id_bare_gateway_word", gateway_token=True),
        _case("identity", "id_inline_source_argv_is_data", text_present=True, inline_source=True,
              gateway_dedicated_entrypoint=True, subcommand="run"),
        _case("identity", "id_inline_bootstrap_own_argv", text_present=True, inline_source=True,
              inline_bootstrap=True, hermes_entrypoint=True, subcommand="run", profile_bound=True),
        _case("identity", "id_osascript_wrapper_child", text_present=True, osascript_wrapper=True,
              gateway_dedicated_entrypoint=True),
        _case("identity", "id_profile_flag_unbound", text_present=True, profile_flag_present=True,
              profile_flag_named="ops", hermes_entrypoint=True, subcommand="stop"),
        _case("identity", "id_profile_home_conflict", text_present=True, profile_flag_present=True,
              profile_bound=True, profile_flag_named="ops", current_profile="default",
              home_assignment_matches=True, hermes_entrypoint=True, subcommand="run"),
        _case("identity", "id_help_probe", text_present=True, help_flag=True, subcommand="run",
              hermes_entrypoint=True),
        _case("identity", "id_dedicated_entrypoint", text_present=True,
              gateway_dedicated_entrypoint=True, gateway_token=True),
        _case("identity", "id_canonical_run", text_present=True, hermes_entrypoint=True,
              subcommand="run", profile_bound=True, pid_start_time_verified=True),
        _case("identity", "id_restart_hosts_runtime", text_present=True, hermes_entrypoint=True,
              subcommand="restart", profile_bound=True),
        _case("identity", "id_status_command", text_present=True, hermes_entrypoint=True,
              subcommand="status", profile_bound=True),
    ]


def build_handoff_cases() -> list[dict[str, Any]]:
    return [
        _case("handoff", "rh_invalid_pid", pid_valid=False),
        _case("handoff", "rh_unbound", pid_valid=True),
        _case("handoff", "rh_systemd_any_unit", pid_valid=True, profile_bound=True,
              systemd_owned_any_unit=True, externally_supervised=True),
        _case("handoff", "rh_sigusr1_not_delivered", pid_valid=True, profile_bound=True,
              externally_supervised=True),
        _case("handoff", "rh_sigusr1_pending", pid_valid=True, profile_bound=True,
              externally_supervised=True, still_working=True),
        _case("handoff", "rh_fresh_pid_verified", pid_valid=True, profile_bound=True,
              externally_supervised=True, supervisor_self_declared=True, sigusr1_delivered=True,
              old_pid_exited=True, fresh_pid_registered=True),
        _case("handoff", "rh_stale_pid_pending", pid_valid=True, profile_bound=True,
              externally_supervised=True, sigusr1_delivered=True, fresh_pid_registered=True,
              fresh_pid_is_old=True, still_working=True),
        _case("handoff", "rh_supervisor_dead", pid_valid=True, profile_bound=True,
              externally_supervised=True, sigusr1_delivered=True),
        _case("handoff", "rh_argv_marker", pid_valid=True, profile_bound=True,
              externally_supervised=True, argv_marker=True, sigusr1_delivered=True,
              fresh_pid_registered=True),
        _case("handoff", "rh_manual_foreground", pid_valid=True, profile_bound=True),
        _case("handoff", "rh_manual_detach", pid_valid=True, profile_bound=True, detach=True),
    ]


def build_child_cases() -> list[dict[str, Any]]:
    pinned = dict(hermes_home_pinned=True, tmpdir_follows_home=True)
    stripped = dict(pinned, launch_residue_stripped=True, secrets_scrubbed=True,
                    bridge_markers_stripped=True, gate_env_stripped=True)
    return [
        _case("child", "ce_unbound_multiplex", multiplex_active=True, inherit_credentials=True,
              base_is_launch_environ=True),
        _case("child", "ce_no_home_pin", profile_bound=True, target_home_set=True,
              routed_home=True, tmpdir_follows_home=True),
        _case("child", "ce_tmpdir_not_following", profile_bound=True, target_home_set=True,
              routed_home=True, hermes_home_pinned=True),
        _case("child", "ce_launch_residue", profile_bound=True, target_home_set=True,
              routed_home=True, **pinned),
        _case("child", "ce_unscrubbed_secrets", profile_bound=True, target_home_set=True,
              routed_home=True, launch_residue_stripped=True, **pinned),
        _case("child", "ce_inherited_gate_env", profile_bound=True, target_home_set=True,
              routed_home=True, launch_residue_stripped=True, secrets_scrubbed=True,
              bridge_markers_stripped=True, **pinned),
        _case("child", "ce_bridge_marker_leak", profile_bound=True, target_home_set=True,
              routed_home=True, launch_residue_stripped=True, secrets_scrubbed=True,
              gate_env_stripped=True, **pinned),
        _case("child", "ce_credential_source_missing", profile_bound=True, target_home_set=True,
              routed_home=True, inherit_credentials=True, **stripped),
        _case("child", "ce_routed_scoped_spawn", profile_bound=True, target_home_set=True,
              routed_home=True, multiplex_active=True, inherit_credentials=True,
              target_secrets_overlaid=True, **stripped),
        _case("child", "ce_routed_non_credentialed_spawn", profile_bound=True,
              target_home_set=True, routed_home=True, multiplex_active=True, **stripped),
        _case("child", "ce_own_profile_bootstrap_token", profile_bound=True,
              inherit_credentials=True, target_secrets_overlaid=True,
              base_is_launch_environ=True, **pinned),
        _case("child", "ce_own_profile_spawn", profile_bound=True, inherit_credentials=True,
              target_secrets_overlaid=True, bootstrap_tokens_restored=True,
              base_is_launch_environ=True, **pinned),
    ]


def build_shutdown_cases() -> list[dict[str, Any]]:
    scope = dict(profile_scope_bound=True)
    watchdog = dict(scope, watchdog_armed=True)
    resume = dict(watchdog, resume_pending_marked=True)
    drained = dict(resume, drain_complete=True, remaining_interrupted=True)
    settled = dict(drained, runtime_settled=True)
    finalized = dict(settled, transcripts_flushed=True, sessions_finalized=True)
    released = dict(finalized, pending_messages_flushed=True, overflow_fifo_flushed=True,
                    adapters_torn_down=True)
    closed = dict(released, session_dbs_closed=True)
    done = dict(closed, runtime_status_flushed=True)
    return [
        _case("shutdown", "sd_unbound"),
        _case("shutdown", "sd_watchdog", **scope),
        _case("shutdown", "sd_resume_pending", **watchdog),
        _case("shutdown", "sd_drain", **resume),
        _case("shutdown", "sd_interrupt_remaining", **dict(resume, drain_complete=True,
              drain_timed_out=True)),
        _case("shutdown", "sd_settle_runtime", **drained),
        _case("shutdown", "sd_finalize_transcripts", **settled),
        _case("shutdown", "sd_finalize_sessions", **dict(settled, transcripts_flushed=True)),
        _case("shutdown", "sd_release_pending", **finalized),
        _case("shutdown", "sd_release_overflow", **dict(finalized, pending_messages_flushed=True)),
        _case("shutdown", "sd_release_adapters", **dict(finalized, pending_messages_flushed=True,
              overflow_fifo_flushed=True)),
        _case("shutdown", "sd_close_session_dbs", **released),
        _case("shutdown", "sd_persist_status", **closed),
        _case("shutdown", "sd_signal_exit_code_one", **dict(done, signal_initiated=True)),
        _case("shutdown", "sd_restart_exit_code_zero", **dict(done, signal_initiated=True,
              restart_requested=True)),
    ]


def _update_ready(**overrides: Any) -> dict[str, Any]:
    base = dict(snapshot_id_present=True, all_profiles_snapshotted=True, head_moved=True,
                verify_fleet_ok=True)
    base.update(overrides)
    return base


def build_update_cases() -> list[dict[str, Any]]:
    return [
        _case("update", "up_dirty_tree", dirty_tree=True),
        _case("update", "up_zip_fallback", git_failed=True, windows=True,
              checkout_untouched=True),
        _case("update", "up_zip_requires_windows", git_failed=True, checkout_untouched=True),
        _case("update", "up_zip_requires_clean_tree", git_failed=True, windows=True,
              checkout_untouched=False),
        _case("update", "up_dependency_install_no_zip", dep_install_failed=True, windows=True,
              checkout_untouched=True),
        _case("update", "up_snapshot_missing", head_moved=True),
        _case("update", "up_backup_off_skipped", backup_mode_off=True, head_moved=True,
              verify_fleet_ok=True),
        _case("update", "up_partial_snapshot", **_update_ready(all_profiles_snapshotted=False)),
        _case("update", "up_unexpected_branch", **_update_ready(unexpected_branch=True)),
        _case("update", "up_head_unchanged", **_update_ready(head_moved=False)),
        _case("update", "up_syntax_rollback_ok", **_update_ready(syntax_error_in_pulled_code=True,
              rollback_succeeded=True)),
        _case("update", "up_syntax_rollback_failed", **_update_ready(syntax_error_in_pulled_code=True)),
        _case("update", "up_verify_failed", **_update_ready(verify_fleet_ok=False)),
        _case("update", "up_restart_pending", **_update_ready(restart_pending=True)),
        _case("update", "up_post_commit_failure", **_update_ready(post_commit_failure=True)),
        _case("update", "up_verified", **_update_ready()),
    ]


def _svc(**overrides: Any) -> dict[str, Any]:
    base = dict(profile_bound=True, profile_home_pinned=True, service_user_resolvable=True)
    base.update(overrides)
    return base


def build_service_cases() -> list[dict[str, Any]]:
    return [
        _case("service", "sv_unbound", platform="linux"),
        _case("service", "sv_home_unpinned", **_svc(platform="linux", profile_home_pinned=False)),
        _case("service", "sv_user_unresolvable", **_svc(platform="linux",
              service_user_resolvable=False)),
        _case("service", "sv_s6_before_platform", **_svc(platform="linux", s6_running=True,
              systemd_unit_present=True, systemd_main_pid_verified=True)),
        _case("service", "sv_linux_no_unit", **_svc(platform="linux")),
        _case("service", "sv_linux_unverified_owner", **_svc(platform="linux",
              systemd_unit_present=True)),
        _case("service", "sv_linux_user_scope", **_svc(platform="linux",
              systemd_unit_present=True, systemd_main_pid_verified=True, user_scope=True)),
        _case("service", "sv_linux_system_sudo", **_svc(platform="linux",
              systemd_unit_present=True, systemd_main_pid_verified=True, sudo_available=True)),
        _case("service", "sv_linux_system_no_sudo", **_svc(platform="linux",
              systemd_unit_present=True, systemd_main_pid_verified=True)),
        _case("service", "sv_darwin_kickstart", **_svc(platform="darwin",
              launchd_domain_resolved=True, launchd_job_loaded=True)),
        _case("service", "sv_darwin_bootstrap", **_svc(platform="darwin",
              launchd_domain_resolved=True, launchd_plist_present=True)),
        _case("service", "sv_darwin_no_domain", **_svc(platform="darwin",
              launchd_plist_present=True)),
        _case("service", "sv_windows_task", **_svc(platform="win32", windows_task_present=True)),
        _case("service", "sv_windows_startup", **_svc(platform="win32", windows_startup_entry=True)),
        _case("service", "sv_android_no_supervisor", **_svc(platform="android")),
        _case("service", "sv_unsupported_platform", **_svc(platform="freebsd")),
    ]


def build_cases() -> dict[str, Any]:
    families = {
        "identity": build_identity_cases(),
        "handoff": build_handoff_cases(),
        "child": build_child_cases(),
        "shutdown": build_shutdown_cases(),
        "update": build_update_cases(),
        "service": build_service_cases(),
    }
    assert [len(families[k]) for k in FACT_KEYS] == [12, 11, 12, 15, 16, 16]
    return {
        "schema": {
            "module": MODULE,
            "sources": [
                "gateway/status.py", "hermes_cli/gateway_supervised_restart.py",
                "tools/environments/local.py", "gateway/run_shutdown.py",
                "gateway/run_shutdown_session_end.py", "hermes_cli/update_cmd.py",
                "hermes_cli/update_cmd_zip.py", "hermes_cli/gateway_runtime_service.py",
                "hermes_cli/main_dashboard.py", "hermes_platform/resolver/core.py",
                "hermes_platform/resolver/app.py", "agent/deadline.py",
                "AGENTS.md", "hermes_cli/AGENTS.md",
            ],
            "defaults": {
                "supervised_replacement_verify_timeout_s": SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT,
                "zip_preserved_top_level": list(ZIP_PRESERVED_TOP_LEVEL),
                "zip_preserved_nested": [[k, list(v)] for k, v in ZIP_PRESERVED_NESTED],
                "shutdown_phases": list(SHUTDOWN_PHASES),
                "drain_work_kinds": list(DRAIN_WORK_KINDS),
                "service_platforms": [list(pair) for pair in SERVICE_PLATFORMS],
                "identity_entrypoints": list(_IDENTITY_ENTRYPOINTS),
                "profile_flags": list(PROFILE_FLAGS),
                "gateway_identity_verbs": list(GATEWAY_IDENTITY_VERBS),
                "root_hx003": ROOT_HX003,
                "scope_bind_phrase": SCOPE_BIND_PHRASE,
                "service_home_phrase": SERVICE_HOME_PHRASE,
            },
            "fact_keys": FACT_KEYS,
            "verdict_fields": VERDICT_FIELDS,
        },
        **{f"{k}_cases": families[k] for k in FACT_KEYS},
    }


def main() -> None:
    doc = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n",
    )
    total = sum(len(doc[f"{key}_cases"]) for key in FACT_KEYS)
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
