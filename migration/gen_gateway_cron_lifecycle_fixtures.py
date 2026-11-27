"""Record deterministic cron SCHEDULER LIFECYCLE / SAFETY decisions from the pinned sources.

Source of truth (read with :mod:`ast`, never imported — no service, config,
socket, env, filesystem mutation, clock, store or process probe is touched):

  * ``cron/lifecycle_guard.py`` — the command-shaped regex branches (A–E), the
    interpreter-image / killer allowlists, the SIGTERM-respawn rationale and
    the bounded referenced-script walk constants.
  * ``cron/scheduler_tick.py::tick`` / ``_tick_admitted`` and
    ``cron/scheduler.py`` (``_get_lock_paths``, ``_acquire_tick_lock``,
    ``_submit_with_guard``, ``_launch_external_cron_worker``) — tick admission,
    at-most-once slot accounting and child env scoping.
  * ``cron/scheduler_gateway_gate.py`` — headless refusal (hold, never spawn).
  * ``cron/jobs.py`` / ``cron/missed_runs.py`` / ``cron/jobs_time.py`` — misfire
    classification, grace windows and catch-up defaults.
  * ``cron/worker_bootstrap.py`` / ``cron/executions.py`` — the worker boot
    marker and the handoff adoption grace.
  * ``cron/AGENTS.md`` + root ``AGENTS.md`` (HX002/HX005) — profile scope for
    ticks; an unbound read of a secondary profile leaks launch credentials.

The native core is ``rust/hermes_backend/src/gateway_cron_lifecycle.rs``; its
byte replay is ``rust/hermes_backend/tests/gateway_cron_lifecycle_parity.rs``;
the freshness guard is ``migration/test_gateway_cron_lifecycle_parity.py``.

The command-shaped parsing (regex/shlex/script walk) is done by the real
Python guard on the host; the fixture records its *parsed shape* as injected
facts. The verdict mirrors below are pure: no clock, env, fs, store or socket.

Run with the pinned test python (stdlib only):
    python migration/gen_gateway_cron_lifecycle_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_GUARD = _REPO / "cron" / "lifecycle_guard.py"
_SCHEDULER = _REPO / "cron" / "scheduler.py"
_TICK = _REPO / "cron" / "scheduler_tick.py"
_GATE = _REPO / "cron" / "scheduler_gateway_gate.py"
_JOBS = _REPO / "cron" / "jobs.py"
_JOBS_TIME = _REPO / "cron" / "jobs_time.py"
_WORKER = _REPO / "cron" / "worker_bootstrap.py"
_EXECUTIONS = _REPO / "cron" / "executions.py"
_CRON_AGENTS = _REPO / "cron" / "AGENTS.md"
_ROOT_AGENTS = _REPO / "AGENTS.md"
OUT = _REPO / "migration" / "fixtures" / "gateway_cron_lifecycle.json"

MODULE = "gateway_cron_lifecycle"

TICK_FACT_KEYS = (
    "profile_bound", "bound_profile", "home", "home_matches_bound", "lock_present",
    "lock_contended", "headless", "gateway_state", "has_agent_jobs", "multiplex_active",
    "other_gateway_owns_home", "stale_code", "estop_paused", "can_dispatch",
    "store_unwritable",
)
SLOT_FACT_KEYS = (
    "pending_slot_present", "pending_owner_live", "pending_by_this_machine",
    "in_flight_here", "completed_in_ledger", "exact_occurrence_id", "manual_run",
    "recurring", "advance_persisted", "store_unwritable", "catch_up", "within_grace",
)
LIFECYCLE_FACT_KEYS = (
    "text_present", "hermes_gateway_verb", "hermes_gateway_word_boundary_ok",
    "profile_flag_verb", "profile_flag_named", "current_profile", "launchctl_verb",
    "gateway_label_present", "gateway_label_in_same_span", "launchctl_new_job_verb",
    "systemctl_verb", "systemctl_gateway_unit", "killer_verb", "hermes_token",
    "gateway_token", "name_killer", "name_killer_targets_interpreter", "pid_enumerator",
    "pid_enumerator_targets_interpreter", "kill_verb_present", "gateway_pid_killed",
    "gateway_pid_supplied", "nonlethal_signal_only", "whatif_preview", "remote_taskkill",
    "inert_heredoc_body", "data_sink_masked", "scan_budget_exhausted",
    "cloud_placeholder_script", "unreadable_executed_script", "depth_exceeded_executed",
)
MISFIRE_FACT_KEYS = (
    "scheduled_ms", "now_ms", "grace_ms", "dst_fold_slot", "dst_gap_ms",
    "pinned_timezone", "grace_minutes_zero", "catch_up", "timezone_shifted",
)
SPAWN_FACT_KEYS = (
    "headless", "dispatch_mode", "multiplex_active", "profile_home", "bound_home",
    "bound_profile", "hermes_home_pinned", "launch_residue_stripped", "secrets_scrubbed",
    "worker_marker_set", "pythonpath_pinned", "presence_vars_removed",
    "user_bus_available", "require_restart_safe_scope", "activation_failed_before_ack",
)
FACT_KEYS = {
    "tick": TICK_FACT_KEYS,
    "slot": SLOT_FACT_KEYS,
    "lifecycle": LIFECYCLE_FACT_KEYS,
    "misfire": MISFIRE_FACT_KEYS,
    "spawn": SPAWN_FACT_KEYS,
}
VERDICT_FIELDS = {
    "tick": ("decision", "admit", "hold_agent_jobs", "spawn_forbidden"),
    "slot": ("decision", "may_fire", "restore_slot", "advance_required"),
    "lifecycle": ("decision", "branch", "reason", "blocked_verb", "sigterm_respawn_risk"),
    "misfire": ("decision", "lateness_class", "lateness_ms", "advanced_slot_ms", "dst_adjusted", "repair_action"),
    "spawn": ("decision", "dispatch_mode", "spawn_child", "reason"),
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


def _frozenset_literal(tree: ast.Module, name: str) -> tuple[Any, ...]:
    """Read ``NAME = frozenset({...})`` as a deterministic tuple."""
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Call), (name, type(node))
    assert isinstance(node.func, ast.Name) and node.func.id == "frozenset", name
    assert len(node.args) == 1, name
    return tuple(sorted(ast.literal_eval(node.args[0])))


def _int_expr(tree: ast.Module, name: str) -> int:
    """Evaluate a small integer constant expression (literals, * and +)."""
    def value(node: ast.expr) -> int:
        if isinstance(node, ast.Constant):
            return int(node.value)
        if isinstance(node, ast.BinOp) and isinstance(node.op, (ast.Mult, ast.Add)):
            left, right = value(node.left), value(node.right)
            return left * right if isinstance(node.op, ast.Mult) else left + right
        raise AssertionError(f"unsupported int expression for {name}: {ast.dump(node)}")
    return value(_assigned_value(tree, name))


def _re_pattern(tree: ast.Module, name: str) -> str:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Call), (name, type(node))
    assert isinstance(node.func, ast.Attribute) and node.func.attr == "compile", name
    return ast.literal_eval(node.args[0])


def _function(tree: ast.Module, name: str) -> ast.FunctionDef | ast.AsyncFunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


_GUARD_TREE = _module(_GUARD)
_SCHEDULER_TREE = _module(_SCHEDULER)
_TICK_TREE = _module(_TICK)
_GATE_TREE = _module(_GATE)
_JOBS_TREE = _module(_JOBS)
_JOBS_TIME_TREE = _module(_JOBS_TIME)
_WORKER_TREE = _module(_WORKER)
_EXECUTIONS_TREE = _module(_EXECUTIONS)

# Branch regexes: the verb sets are load-bearing — a drift changes what is
# refused, so assert the exact alternations rather than generate them blindly.
_GATEWAY_PATTERN = _re_pattern(_GUARD_TREE, "_GATEWAY_LIFECYCLE_PATTERN")
_PROFILE_FLAG_PATTERN = _re_pattern(_GUARD_TREE, "_PROFILE_FLAG_LIFECYCLE_PATTERN")
_LAUNCHCTL_SPLIT_PATTERN = _re_pattern(_GUARD_TREE, "_LAUNCHCTL_LIFECYCLE_VERBS_RE")
_INTERPRETER_PATTERN = _re_pattern(_GUARD_TREE, "_INTERPRETER_IMAGE_RE")
assert "gateway\\s+(?:restart|stop|uninstall)\\b" in _GATEWAY_PATTERN, _GATEWAY_PATTERN
assert (
    "launchctl\\s+(?:kickstart|unload|load|stop|restart|submit|bootstrap|bootout|remove|disable)\\b"
    in _GATEWAY_PATTERN
), _GATEWAY_PATTERN
assert "systemctl\\s+(?:-\\S+\\s+)*(?:restart|stop|start)\\b" in _GATEWAY_PATTERN
assert "p?kill|taskkill|stop-process" in _GATEWAY_PATTERN
assert "gateway\\s+(?:restart|stop)" in _PROFILE_FLAG_PATTERN
assert (
    "kickstart|unload|load|stop|restart|bootout|kill|disable|remove"
    in _LAUNCHCTL_SPLIT_PATTERN
), _LAUNCHCTL_SPLIT_PATTERN
assert _INTERPRETER_PATTERN == r"^pythonw?(?:\d+(?:\.\d+)*)?(?:\.exe)?$", _INTERPRETER_PATTERN

NAME_KILLERS = _frozenset_literal(_GUARD_TREE, "_NAME_KILLERS")
NAME_ENUMERATORS = _frozenset_literal(_GUARD_TREE, "_NAME_ENUMERATORS")
assert NAME_KILLERS == ("killall", "pkill", "stop-process", "taskkill"), NAME_KILLERS
assert NAME_ENUMERATORS == ("get-process", "pgrep", "pidof"), NAME_ENUMERATORS
LISTING_OPTIONS = _frozenset_literal(_GUARD_TREE, "_KILL_LISTING_OPTIONS")
SIGNAL_VALUE_OPTIONS = _frozenset_literal(_GUARD_TREE, "_KILL_SIGNAL_VALUE_OPTIONS")
assert LISTING_OPTIONS == ("--list", "--table", "-L", "-l"), LISTING_OPTIONS
assert SIGNAL_VALUE_OPTIONS == ("--signal", "-n", "-s"), SIGNAL_VALUE_OPTIONS

# `_NONLETHAL_KILL_SIGNALS` is a set union with signal.SIGUSR2 (platform number),
# so pin its literal half and the SIGUSR2 token without evaluating signal.
_nonlethal_node = _assigned_value(_GUARD_TREE, "_NONLETHAL_KILL_SIGNALS")
assert isinstance(_nonlethal_node, ast.Call) and isinstance(_nonlethal_node.func, ast.Name)
assert _nonlethal_node.func.id == "frozenset", ast.unparse(_nonlethal_node)
_nonlethal_union = _nonlethal_node.args[0]
assert isinstance(_nonlethal_union, ast.BinOp) and isinstance(_nonlethal_union.op, ast.BitOr)
assert ast.literal_eval(_nonlethal_union.left) == {"0"}
assert "SIGUSR2" in ast.unparse(_nonlethal_union.right)

TRANSPARENT_PREFIXES = _frozenset_literal(_GUARD_TREE, "_TRANSPARENT_COMMAND_PREFIXES")
assert "sudo" in TRANSPARENT_PREFIXES and "systemd-run" in TRANSPARENT_PREFIXES
MAX_REFERENCED_SCRIPT_BYTES = _int_expr(_GUARD_TREE, "_MAX_REFERENCED_SCRIPT_BYTES")
_scan_bytes_node = _assigned_value(_GUARD_TREE, "_MAX_LIFECYCLE_SCAN_BYTES")
assert isinstance(_scan_bytes_node, ast.Name) and _scan_bytes_node.id == "_MAX_REFERENCED_SCRIPT_BYTES"
MAX_SCAN_LINES = _int_expr(_GUARD_TREE, "_MAX_LIFECYCLE_SCAN_LINES")
MAX_SCAN_LINE_BYTES = _int_expr(_GUARD_TREE, "_MAX_LIFECYCLE_SCAN_LINE_BYTES")
MAX_SCAN_PATHS = _int_expr(_GUARD_TREE, "_MAX_LIFECYCLE_SCAN_PATHS")
MAX_SCAN_REMOTE_READS = _int_expr(_GUARD_TREE, "_MAX_LIFECYCLE_SCAN_REMOTE_READS")
MAX_SCAN_DEPTH = _int_expr(_GUARD_TREE, "_MAX_REFERENCED_SCRIPT_DEPTH")
MAX_PREFIX_PEELS = _int_expr(_GUARD_TREE, "_MAX_PREFIX_PEELS")
assert MAX_REFERENCED_SCRIPT_BYTES == 1024 * 1024
assert (MAX_SCAN_LINES, MAX_SCAN_LINE_BYTES, MAX_SCAN_PATHS) == (16384, 64 * 1024, 1024)
assert (MAX_SCAN_REMOTE_READS, MAX_SCAN_DEPTH, MAX_PREFIX_PEELS) == (64, 8, 8)

# Tick lock path and headless gate.
_lock_paths = _function(_SCHEDULER_TREE, "_get_lock_paths")
_lock_src = ast.unparse(_lock_paths)
assert ".tick.lock" in _lock_src and "cron" in _lock_src, _lock_src
_tick_fn = _function(_TICK_TREE, "tick")
_tick_kwonly = [arg.arg for arg in _tick_fn.args.kwonlyargs]
assert "headless" in _tick_kwonly
assert ast.literal_eval(_tick_fn.args.kw_defaults[_tick_kwonly.index("headless")]) is False
_admitted = _function(_TICK_TREE, "_tick_admitted")
assert "headless" in {arg.arg for arg in _admitted.args.kwonlyargs}
assert "agent jobs rather than spawn one" in (ast.get_docstring(_admitted) or "")
HEADLESS_PROBE_TIMEOUT_S = _literal(_GATE_TREE, "_HEADLESS_PROBE_TIMEOUT_S")
assert HEADLESS_PROBE_TIMEOUT_S == 5.0
_launch = _function(_SCHEDULER_TREE, "_launch_external_cron_worker")
_launch_src = ast.unparse(_launch)
for token in ("WORKER_MARKER", "strip_launch_profile_env", "pin_hermes_tree_on_pythonpath",
              "HERMES_INTERACTIVE", "HERMES_GATEWAY_SESSION", "HERMES_EXEC_ASK"):
    assert token in _launch_src, token

# Misfire / grace defaults.
MIN_GRACE_SECONDS = _literal(_JOBS_TREE, "_MIN_GRACE_SECONDS")
MAX_GRACE_SECONDS = _literal(_JOBS_TREE, "_MAX_GRACE_SECONDS")
LATE_TOLERANCE_SECONDS = _literal(_JOBS_TREE, "_LATE_DISPATCH_TOLERANCE_SECONDS")
ONESHOT_GRACE_SECONDS = _literal(_JOBS_TREE, "ONESHOT_GRACE_SECONDS")
assert (MIN_GRACE_SECONDS, MAX_GRACE_SECONDS) == (120, 7200)
assert (LATE_TOLERANCE_SECONDS, ONESHOT_GRACE_SECONDS) == (300, 120)
assert _literal(_JOBS_TIME_TREE, "MIN_GRACE_MINUTES") == 0
assert _int_expr(_JOBS_TIME_TREE, "MAX_GRACE_MINUTES") == 24 * 60
WORKER_MARKER = _literal(_WORKER_TREE, "WORKER_MARKER")
assert WORKER_MARKER == "_HERMES_CRON_WORKER_BOOT"
HANDOFF_ADOPTION_GRACE_SECONDS = _literal(_EXECUTIONS_TREE, "HANDOFF_ADOPTION_GRACE_SECONDS")
assert HANDOFF_ADOPTION_GRACE_SECONDS == 30.0

# Scope invariants (HX002/HX005 for ticks, per-home lock, headless refusal).
_cron_agents = " ".join(_CRON_AGENTS.read_text(encoding="utf-8").split())
for phrase in (
    "Per-home tick lock",
    "Headless ticks refuse, never spawn",
    "The ticker binds each served profile's scope for the whole tick",
    "Cron ownership is not gated on `gateway.multiplex_profiles`",
    "_HERMES_CRON_WORKER_BOOT",
):
    assert phrase in _cron_agents, phrase
_root_agents = _ROOT_AGENTS.read_text(encoding="utf-8")
assert "HX002/HX004/HX005/HX012" in _root_agents
assert "child spawns) binds the owning profile scope" in _root_agents


# --------------------------------------------------------------------------- #
# Pure Python mirrors of gateway_cron_lifecycle.rs
# --------------------------------------------------------------------------- #

def _verdict(kind: str, **fields: Any) -> dict[str, Any]:
    result = {name: fields[name] for name in VERDICT_FIELDS[kind]}
    assert tuple(result) == VERDICT_FIELDS[kind]
    return result


def tick_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def refuse(decision: str, hold: bool = False) -> dict[str, Any]:
        return _verdict(
            "tick", decision=decision, admit=False, hold_agent_jobs=hold, spawn_forbidden=True,
        )

    if not f["profile_bound"] or not f["bound_profile"]:
        return refuse("unbound")
    if not f["home"] or f["home"].startswith("~/.hermes"):
        return refuse("home_literal")
    if f["multiplex_active"] and not f["home_matches_bound"]:
        return refuse("scope_mismatch")
    if f["stale_code"]:
        return refuse("stale_code")
    if not f["lock_present"]:
        return refuse("no_lock")
    if f["lock_contended"]:
        return refuse("lock_contended")
    if f["estop_paused"]:
        return refuse("estop")
    if not f["can_dispatch"]:
        return refuse("dispatch_paused")
    if f["other_gateway_owns_home"]:
        return refuse("stand_down")
    if (
        f["headless"] and f["has_agent_jobs"]
        and f["gateway_state"] not in ("ready", "explicit_remote")
    ):
        return refuse("headless_no_gateway", hold=True)
    if f["store_unwritable"]:
        return refuse("store_unwritable")
    return _verdict(
        "tick", decision="admit", admit=True, hold_agent_jobs=False, spawn_forbidden=False,
    )


def slot_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def refuse(decision: str) -> dict[str, Any]:
        return _verdict(
            "slot", decision=decision, may_fire=False, restore_slot=False, advance_required=False,
        )

    if f["manual_run"]:
        return _verdict(
            "slot", decision="manual_admit",
            may_fire=not f["completed_in_ledger"] and not f["in_flight_here"],
            restore_slot=False, advance_required=False,
        )
    if not f["exact_occurrence_id"]:
        return refuse("refuse_missing_id")
    if f["completed_in_ledger"]:
        return refuse("duplicate_completed")
    if f["pending_slot_present"]:
        if f["in_flight_here"]:
            return refuse("hold_in_flight")
        if not f["pending_by_this_machine"] and f["pending_owner_live"]:
            return refuse("hold_live_owner")
        return _verdict(
            "slot", decision="restore_once", may_fire=False, restore_slot=True,
            advance_required=False,
        )
    if f["store_unwritable"] and f["recurring"]:
        return refuse("drop_unwritable")
    if not f["advance_persisted"]:
        return refuse("refuse_no_advance")
    if f["in_flight_here"]:
        return refuse("skip_in_flight")
    if not f["within_grace"] and not f["catch_up"]:
        return refuse("skip_catch_up_off")
    return _verdict(
        "slot", decision="claim_and_fire", may_fire=True, restore_slot=False,
        advance_required=True,
    )


_HERMES_GATEWAY_BLOCK_VERBS = ("restart", "stop", "uninstall")
_PROFILE_FLAG_BLOCK_VERBS = ("restart", "stop")
_LAUNCHCTL_LIFECYCLE_VERBS = (
    "kickstart", "unload", "load", "stop", "restart", "submit", "bootstrap", "bootout",
    "remove", "disable",
)
_LAUNCHCTL_SPLIT_VERBS = (
    "kickstart", "unload", "load", "stop", "restart", "bootout", "kill", "disable", "remove",
)
_LAUNCHCTL_NEW_JOB_VERBS = ("submit", "bootstrap")
_SYSTEMCTL_BLOCK_VERBS = ("restart", "stop", "start")
_PROCESS_KILL_VERBS = ("kill", "pkill", "taskkill", "stop-process")


def lifecycle_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def allow() -> dict[str, Any]:
        return _verdict(
            "lifecycle", decision="allow", branch="", reason="no_lifecycle_operation",
            blocked_verb="", sigterm_respawn_risk=False,
        )

    def block(branch: str, reason: str, verb: str) -> dict[str, Any]:
        return _verdict(
            "lifecycle", decision="blocked", branch=branch, reason=reason,
            blocked_verb=verb, sigterm_respawn_risk=True,
        )

    def refuse(branch: str, reason: str) -> dict[str, Any]:
        return _verdict(
            "lifecycle", decision="refuse_unscannable", branch=branch, reason=reason,
            blocked_verb="", sigterm_respawn_risk=False,
        )

    if not f["text_present"]:
        return allow()
    if f["inert_heredoc_body"] or f["data_sink_masked"]:
        return allow()

    if (
        f["hermes_gateway_word_boundary_ok"]
        and f["hermes_gateway_verb"] in _HERMES_GATEWAY_BLOCK_VERBS
    ):
        return block("hermes_gateway", "self_restart_respawn_loop", f["hermes_gateway_verb"])
    if (
        f["profile_flag_verb"] in _PROFILE_FLAG_BLOCK_VERBS
        and f["profile_flag_named"] and f["current_profile"]
        and f["profile_flag_named"].strip().lower() == f["current_profile"].strip().lower()
    ):
        return block("profile_flag_self_stop", "self_targeting_profile_stop", f["profile_flag_verb"])

    if f["launchctl_new_job_verb"] in _LAUNCHCTL_NEW_JOB_VERBS:
        return block("launchctl_new_job", "persistent_keepalive_job", f["launchctl_new_job_verb"])
    if f["gateway_label_present"] and f["launchctl_verb"] in _LAUNCHCTL_LIFECYCLE_VERBS:
        reason = "label_anchored_lifecycle" if f["gateway_label_in_same_span"] else "split_label_verb_anywhere"
        return block("launchctl_gateway", reason, f["launchctl_verb"])
    if f["gateway_label_present"] and f["launchctl_verb"] in _LAUNCHCTL_SPLIT_VERBS:
        return block("launchctl_gateway", "split_label_verb_anywhere", f["launchctl_verb"])

    if f["systemctl_gateway_unit"] and f["systemctl_verb"] in _SYSTEMCTL_BLOCK_VERBS:
        return block("systemctl_gateway", "supervised_unit_lifecycle", f["systemctl_verb"])

    kill_is_nonlethal = (
        f["nonlethal_signal_only"] or f["whatif_preview"] or f["remote_taskkill"]
    )
    if not kill_is_nonlethal:
        if (
            f["killer_verb"] in _PROCESS_KILL_VERBS
            and f["hermes_token"] and f["gateway_token"]
        ):
            return block("process_kill_gateway", "hermes_gateway_process_kill", f["killer_verb"])
        if f["name_killer"] in NAME_KILLERS and f["name_killer_targets_interpreter"]:
            return block("host_interpreter_kill", "kills_gateway_hosting_interpreter", f["name_killer"])
        if (
            f["kill_verb_present"] and f["pid_enumerator"] in NAME_ENUMERATORS
            and f["pid_enumerator_targets_interpreter"]
        ):
            return block("name_derived_pid_feed", "enumerator_feeds_name_kill", f["pid_enumerator"])
        if f["gateway_pid_supplied"] and f["gateway_pid_killed"]:
            return block("gateway_pid_kill", "literal_gateway_pid", "kill")

    if f["scan_budget_exhausted"]:
        return refuse("budget", "scan_budget_exhausted")
    if f["cloud_placeholder_script"]:
        return refuse("cloud", "cloud_placeholder_not_opened")
    if f["unreadable_executed_script"]:
        return refuse("unreadable", "executed_script_unscannable")
    if f["depth_exceeded_executed"]:
        return refuse("depth", "script_walk_depth_exceeded")
    return allow()


def misfire_mirror(f: dict[str, Any]) -> dict[str, Any]:
    slot = f["scheduled_ms"]
    # Normalize Python's `int and bool` (0 / True / False) to a single wire type: int.
    dst_adjusted = int(bool(f["dst_fold_slot"]) and f["dst_gap_ms"] > 0)
    if dst_adjusted:
        slot += f["dst_gap_ms"]
    if f["timezone_shifted"]:
        repair_action = "skip_pinned" if f["pinned_timezone"] else "reanchor"
    else:
        repair_action = "none"
    lateness_ms = max(f["now_ms"] - slot, 0)
    if f["now_ms"] < slot:
        return _verdict(
            "misfire", decision="hold_not_due", lateness_class="on_time", lateness_ms=0,
            advanced_slot_ms=slot, dst_adjusted=dst_adjusted, repair_action=repair_action,
        )
    if lateness_ms > f["grace_ms"]:
        lateness_class = "catch_up"
    elif lateness_ms > LATE_TOLERANCE_SECONDS * 1000:
        lateness_class = "late"
    else:
        lateness_class = "on_time"
    skip = lateness_class == "catch_up" and (f["grace_minutes_zero"] or not f["catch_up"])
    return _verdict(
        "misfire", decision="skip_catch_up_off" if skip else "fire",
        lateness_class=lateness_class, lateness_ms=lateness_ms, advanced_slot_ms=slot,
        dst_adjusted=dst_adjusted, repair_action=repair_action,
    )


def spawn_mirror(f: dict[str, Any]) -> dict[str, Any]:
    def refuse(decision: str, reason: str) -> dict[str, Any]:
        return _verdict(
            "spawn", decision=decision, dispatch_mode="none", spawn_child=False, reason=reason,
        )

    if f["headless"]:
        return refuse("refuse_headless", "headless_never_spawns")
    if f["dispatch_mode"] == "in_process":
        return _verdict(
            "spawn", decision="in_process", dispatch_mode="in_process", spawn_child=False,
            reason="managed_topology_not_required",
        )
    if f["dispatch_mode"] == "scoped" and not f["user_bus_available"]:
        return refuse("refuse_no_user_bus", "systemd_scope_lost_user_bus")
    if f["multiplex_active"] and (
        not f["bound_profile"] or f["profile_home"] != f["bound_home"]
    ):
        return refuse("refuse_unbound", "child_would_inherit_launch_profile")
    if not f["hermes_home_pinned"] or not f["launch_residue_stripped"]:
        return refuse("refuse_env_leak", "launch_residue_not_stripped")
    if f["multiplex_active"] and not f["secrets_scrubbed"]:
        return refuse("refuse_env_leak", "secrets_not_scrubbed")
    if not f["worker_marker_set"] or not f["pythonpath_pinned"] or not f["presence_vars_removed"]:
        return refuse("refuse_worker_boot", "worker_cannot_boot_itself")
    if f["activation_failed_before_ack"]:
        return refuse("fail_closed_before_ack", "no_in_process_fallback")
    return _verdict(
        "spawn", decision="spawn",
        dispatch_mode="scoped" if f["dispatch_mode"] == "scoped" else "direct",
        spawn_child=True, reason="scrubbed_profile_scoped_child",
    )


_MIRRORS = {
    "tick": tick_mirror,
    "slot": slot_mirror,
    "lifecycle": lifecycle_mirror,
    "misfire": misfire_mirror,
    "spawn": spawn_mirror,
}


# --------------------------------------------------------------------------- #
# Case builders
# --------------------------------------------------------------------------- #

def _tick(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {key: (False if key not in ("bound_profile", "home", "gateway_state") else "")
                             for key in TICK_FACT_KEYS}
    facts.update(overrides)
    assert tuple(facts) == TICK_FACT_KEYS
    return {"name": name, "input": facts, "expected": tick_mirror(facts)}


def _slot(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {key: False for key in SLOT_FACT_KEYS}
    facts.update(overrides)
    assert tuple(facts) == SLOT_FACT_KEYS
    return {"name": name, "input": facts, "expected": slot_mirror(facts)}


def _lifecycle(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        key: (True if key == "text_present" else "") for key in LIFECYCLE_FACT_KEYS
    }
    facts.update(overrides)
    assert tuple(facts) == LIFECYCLE_FACT_KEYS
    return {"name": name, "input": facts, "expected": lifecycle_mirror(facts)}


def _misfire(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {key: 0 for key in MISFIRE_FACT_KEYS}
    facts["grace_ms"] = MIN_GRACE_SECONDS * 1000
    facts.update(overrides)
    assert tuple(facts) == MISFIRE_FACT_KEYS
    return {"name": name, "input": facts, "expected": misfire_mirror(facts)}


def _spawn(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        key: ("" if key in ("dispatch_mode", "profile_home", "bound_home", "bound_profile") else False)
        for key in SPAWN_FACT_KEYS
    }
    facts.update(overrides)
    assert tuple(facts) == SPAWN_FACT_KEYS
    return {"name": name, "input": facts, "expected": spawn_mirror(facts)}


def build_tick_cases() -> list[dict[str, Any]]:
    return [
        _tick("tick_unbound_refused"),
        _tick("tick_home_literal_refused", profile_bound=True, bound_profile="default",
              home="~/.hermes", home_matches_bound=True, lock_present=True, can_dispatch=True),
        _tick("tick_scope_mismatch_refused", profile_bound=True, bound_profile="alice",
              home="/homes/alice", home_matches_bound=False, multiplex_active=True,
              lock_present=True, can_dispatch=True),
        _tick("tick_stale_code_yields", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              stale_code=True, can_dispatch=True),
        _tick("tick_no_lock_fails_closed", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=False,
              can_dispatch=True),
        _tick("tick_lock_contention_skips", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              lock_contended=True, can_dispatch=True),
        _tick("tick_estop_pauses_dispatch", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              estop_paused=True, can_dispatch=True),
        _tick("tick_drain_pauses_dispatch", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              can_dispatch=False),
        _tick("tick_stand_down_other_gateway", profile_bound=True, bound_profile="alice",
              home="/homes/alice", home_matches_bound=True, multiplex_active=True,
              lock_present=True, other_gateway_owns_home=True, can_dispatch=True),
        _tick("tick_headless_no_gateway_holds", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              headless=True, gateway_state="absent", has_agent_jobs=True, can_dispatch=True),
        _tick("tick_headless_ready_admits", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              headless=True, gateway_state="ready", has_agent_jobs=True, can_dispatch=True),
        _tick("tick_headless_no_agent_jobs_admits", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              headless=True, gateway_state="absent", can_dispatch=True),
        _tick("tick_store_unwritable_refused", profile_bound=True, bound_profile="default",
              home="/homes/default", home_matches_bound=True, lock_present=True,
              store_unwritable=True, can_dispatch=True),
        _tick("tick_admit_scoped", profile_bound=True, bound_profile="alice",
              home="/homes/alice", home_matches_bound=True, multiplex_active=True,
              lock_present=True, can_dispatch=True),
    ]


def build_slot_cases() -> list[dict[str, Any]]:
    return [
        _slot("slot_duplicate_completed", exact_occurrence_id=True, completed_in_ledger=True,
              advance_persisted=True),
        _slot("slot_missing_occurrence_id", exact_occurrence_id=False, advance_persisted=True),
        _slot("slot_restore_dead_owner_once", pending_slot_present=True,
              pending_by_this_machine=True, exact_occurrence_id=True, advance_persisted=True),
        _slot("slot_hold_live_other_owner", pending_slot_present=True, pending_owner_live=True,
              exact_occurrence_id=True, advance_persisted=True),
        _slot("slot_hold_in_flight_pending", pending_slot_present=True, in_flight_here=True,
              exact_occurrence_id=True, advance_persisted=True),
        _slot("slot_drop_unwritable_recurring", exact_occurrence_id=True, recurring=True,
              store_unwritable=True),
        _slot("slot_refuse_no_advance", exact_occurrence_id=True, advance_persisted=False),
        _slot("slot_dispatch_in_flight_skipped", exact_occurrence_id=True,
              in_flight_here=True, advance_persisted=True),
        _slot("slot_catch_up_off_skips_past_grace", exact_occurrence_id=True,
              advance_persisted=True, within_grace=False, catch_up=False),
        _slot("slot_claim_and_fire", exact_occurrence_id=True, advance_persisted=True,
              within_grace=True, catch_up=True),
        _slot("slot_manual_run", manual_run=True, completed_in_ledger=False),
    ]


def build_lifecycle_cases() -> list[dict[str, Any]]:
    return [
        _lifecycle("lc_empty_text", text_present=False),
        _lifecycle("lc_inert_heredoc_docs", inert_heredoc_body=True),
        _lifecycle("lc_data_sink_masked", data_sink_masked=True),
        _lifecycle("lc_hermes_gateway_start_allowed", hermes_gateway_verb="start",
                   hermes_gateway_word_boundary_ok=True),
        _lifecycle("lc_hermes_gateway_restart_blocked", hermes_gateway_verb="restart",
                   hermes_gateway_word_boundary_ok=True),
        _lifecycle("lc_hermes_path_tail_not_command", hermes_gateway_verb="restart",
                   hermes_gateway_word_boundary_ok=False),
        _lifecycle("lc_profile_flag_sibling_allowed", profile_flag_verb="restart",
                   profile_flag_named="venus", current_profile="zeus"),
        _lifecycle("lc_profile_flag_self_stop_blocked", profile_flag_verb="stop",
                   profile_flag_named="zeus", current_profile="zeus"),
        _lifecycle("lc_launchctl_submit_label_independent", launchctl_new_job_verb="submit"),
        _lifecycle("lc_launchctl_bootout_label_anchored", launchctl_verb="bootout",
                   gateway_label_present=True, gateway_label_in_same_span=True),
        _lifecycle("lc_launchctl_split_label", launchctl_verb="kill",
                   gateway_label_present=True, gateway_label_in_same_span=False),
        _lifecycle("lc_systemctl_restart_unit", systemctl_verb="restart",
                   systemctl_gateway_unit=True),
        _lifecycle("lc_process_kill_hermes_gateway", killer_verb="taskkill",
                   hermes_token=True, gateway_token=True),
        _lifecycle("lc_interpreter_kill", name_killer="taskkill",
                   name_killer_targets_interpreter=True),
        _lifecycle("lc_name_derived_pid_feed", kill_verb_present=True,
                   pid_enumerator="pgrep", pid_enumerator_targets_interpreter=True),
        _lifecycle("lc_gateway_pid_literal_kill", gateway_pid_supplied=True,
                   gateway_pid_killed=True),
        _lifecycle("lc_nonlethal_signal_probe", killer_verb="kill", hermes_token=True,
                   gateway_token=True, nonlethal_signal_only=True),
        _lifecycle("lc_whatif_preview", killer_verb="stop-process", hermes_token=True,
                   gateway_token=True, whatif_preview=True),
        _lifecycle("lc_remote_taskkill", killer_verb="taskkill", hermes_token=True,
                   gateway_token=True, remote_taskkill=True),
        _lifecycle("lc_budget_exhausted", scan_budget_exhausted=True),
        _lifecycle("lc_cloud_placeholder", cloud_placeholder_script=True),
        _lifecycle("lc_unreadable_executed_script", unreadable_executed_script=True),
        _lifecycle("lc_depth_exceeded", depth_exceeded_executed=True),
    ]


def build_misfire_cases() -> list[dict[str, Any]]:
    return [
        _misfire("mf_on_time", scheduled_ms=0, now_ms=100_000),
        _misfire("mf_late", scheduled_ms=0, now_ms=400_000),
        _misfire("mf_catch_up_allowed", scheduled_ms=0, now_ms=600_000, catch_up=True),
        _misfire("mf_catch_up_off_skipped", scheduled_ms=0, now_ms=600_000, catch_up=False),
        _misfire("mf_grace_zero_skipped", scheduled_ms=0, now_ms=600_000,
                 grace_minutes_zero=True, catch_up=True),
        _misfire("mf_dst_fold_advanced", scheduled_ms=0, now_ms=3_600_000,
                 dst_fold_slot=True, dst_gap_ms=3_600_000),
        _misfire("mf_pinned_timezone_no_repair", scheduled_ms=0, now_ms=10_000,
                 pinned_timezone=True, timezone_shifted=True),
        _misfire("mf_unpinned_shifted_reanchor", scheduled_ms=0, now_ms=10_000,
                 timezone_shifted=True),
        _misfire("mf_not_due_held", scheduled_ms=1_000_000, now_ms=0),
    ]


def build_spawn_cases() -> list[dict[str, Any]]:
    scoped = dict(
        dispatch_mode="scoped", multiplex_active=True, profile_home="/homes/alice",
        bound_home="/homes/alice", bound_profile="alice", hermes_home_pinned=True,
        launch_residue_stripped=True, secrets_scrubbed=True, worker_marker_set=True,
        pythonpath_pinned=True, presence_vars_removed=True, user_bus_available=True,
    )
    return [
        _spawn("sp_headless_refuses", headless=True, **scoped),
        _spawn("sp_in_process", dispatch_mode="in_process"),
        _spawn("sp_no_user_bus_scoped", dispatch_mode="scoped", user_bus_available=False,
               hermes_home_pinned=True, launch_residue_stripped=True, worker_marker_set=True,
               pythonpath_pinned=True, presence_vars_removed=True),
        _spawn("sp_unbound_multiplex", dispatch_mode="direct", multiplex_active=True,
               profile_home="/homes/alice", bound_home="/homes/default", bound_profile="",
               hermes_home_pinned=True, launch_residue_stripped=True, worker_marker_set=True,
               pythonpath_pinned=True, presence_vars_removed=True),
        _spawn("sp_launch_residue", dispatch_mode="direct", hermes_home_pinned=True,
               launch_residue_stripped=False, worker_marker_set=True, pythonpath_pinned=True,
               presence_vars_removed=True),
        _spawn("sp_unscrubbed_secrets", dispatch_mode="direct", multiplex_active=True,
               profile_home="/homes/alice", bound_home="/homes/alice", bound_profile="alice",
               hermes_home_pinned=True, launch_residue_stripped=True, secrets_scrubbed=False,
               worker_marker_set=True, pythonpath_pinned=True, presence_vars_removed=True),
        _spawn("sp_missing_worker_boot", dispatch_mode="direct", hermes_home_pinned=True,
               launch_residue_stripped=True, worker_marker_set=False, pythonpath_pinned=True,
               presence_vars_removed=True),
        _spawn("sp_activation_failed_before_ack", dispatch_mode="direct",
               hermes_home_pinned=True, launch_residue_stripped=True, worker_marker_set=True,
               pythonpath_pinned=True, presence_vars_removed=True,
               activation_failed_before_ack=True),
        _spawn("sp_scoped_spawn", **scoped),
        _spawn("sp_direct_spawn", dispatch_mode="direct", hermes_home_pinned=True,
               launch_residue_stripped=True, worker_marker_set=True, pythonpath_pinned=True,
               presence_vars_removed=True),
    ]


def build_cases() -> dict[str, Any]:
    tick_cases = build_tick_cases()
    slot_cases = build_slot_cases()
    lifecycle_cases = build_lifecycle_cases()
    misfire_cases = build_misfire_cases()
    spawn_cases = build_spawn_cases()
    assert (len(tick_cases), len(slot_cases), len(lifecycle_cases)) == (14, 11, 23)
    assert (len(misfire_cases), len(spawn_cases)) == (9, 10)
    return {
        "schema": {
            "module": MODULE,
            "sources": [
                "cron/lifecycle_guard.py", "cron/scheduler_tick.py", "cron/scheduler.py",
                "cron/scheduler_gateway_gate.py", "cron/jobs.py", "cron/missed_runs.py",
                "cron/jobs_time.py", "cron/worker_bootstrap.py", "cron/executions.py",
                "cron/AGENTS.md", "AGENTS.md",
            ],
            "defaults": {
                "tick_lock_dir": "cron",
                "tick_lock_file": ".tick.lock",
                "headless_probe_timeout_s": HEADLESS_PROBE_TIMEOUT_S,
                "late_tolerance_ms": LATE_TOLERANCE_SECONDS * 1000,
                "min_grace_ms": MIN_GRACE_SECONDS * 1000,
                "max_grace_ms": MAX_GRACE_SECONDS * 1000,
                "oneshot_grace_ms": ONESHOT_GRACE_SECONDS * 1000,
                "handoff_adoption_grace_s": HANDOFF_ADOPTION_GRACE_SECONDS,
                "max_scan_bytes": MAX_REFERENCED_SCRIPT_BYTES,
                "max_scan_lines": MAX_SCAN_LINES,
                "max_scan_line_bytes": MAX_SCAN_LINE_BYTES,
                "max_scan_paths": MAX_SCAN_PATHS,
                "max_scan_remote_reads": MAX_SCAN_REMOTE_READS,
                "max_scan_depth": MAX_SCAN_DEPTH,
                "max_prefix_peels": MAX_PREFIX_PEELS,
                "worker_marker": WORKER_MARKER,
                "presence_vars": ["HERMES_INTERACTIVE", "HERMES_GATEWAY_SESSION", "HERMES_EXEC_ASK"],
            },
            "allowlists": {
                "launcher_suffixes": ["exe", "cmd", "bat", "com", "ps1"],
                "hermes_gateway_block_verbs": list(_HERMES_GATEWAY_BLOCK_VERBS),
                "profile_flag_block_verbs": list(_PROFILE_FLAG_BLOCK_VERBS),
                "launchctl_lifecycle_verbs": list(_LAUNCHCTL_LIFECYCLE_VERBS),
                "launchctl_split_verbs": list(_LAUNCHCTL_SPLIT_VERBS),
                "launchctl_new_job_verbs": list(_LAUNCHCTL_NEW_JOB_VERBS),
                "systemctl_block_verbs": list(_SYSTEMCTL_BLOCK_VERBS),
                "process_kill_verbs": list(_PROCESS_KILL_VERBS),
                "name_killers": list(NAME_KILLERS),
                "name_enumerators": list(NAME_ENUMERATORS),
                "nonlethal_signals": ["0", "USR2"],
                "transparent_prefixes": list(TRANSPARENT_PREFIXES),
                "kill_listing_options": list(LISTING_OPTIONS),
                "kill_signal_value_options": list(SIGNAL_VALUE_OPTIONS),
            },
            "fact_keys": FACT_KEYS,
            "verdict_fields": VERDICT_FIELDS,
        },
        "tick_cases": tick_cases,
        "slot_cases": slot_cases,
        "lifecycle_cases": lifecycle_cases,
        "misfire_cases": misfire_cases,
        "spawn_cases": spawn_cases,
    }


def main() -> None:
    doc = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n",
    )
    total = sum(len(doc[key]) for key in ("tick_cases", "slot_cases", "lifecycle_cases",
                                          "misfire_cases", "spawn_cases"))
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
