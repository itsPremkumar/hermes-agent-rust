"""Record deterministic SUBAGENT / DELEGATION LIFECYCLE decisions from real Python sources.

This module is the pinned Python reference for the ``gateway_delegation`` Rust port. It is a
PURE decision layer: every clock, transport, store, child set and credential fact is injected.
Nothing here spawns a child, reads an env var, opens a socket or touches the user's home; no
hermes module is imported, so recording has no import side effects.

The generator never trusts a hand-written copy of a Python rule: it parses the real sources with
``ast``, asserts every constant/key set the port relies on and asserts the decision-bearing source
segments still contain the pinned tokens, then computes each expected verdict with a small Python
MIRROR of those decisions. Drift in the real source OR the mirror fails generation loudly;
``migration/test_gateway_delegation_parity.py`` re-runs it as a freshness guard.

Sources asserted (all read-only):
  * ``tools/delegate_tool.py`` — depth gate + depth-derived role
  * ``tools/delegate_tool_config.py`` — defaults, gateway mode, child credential pool
  * ``tools/delegate_tool_dispatch.py`` — run-mode selection, async fallback notes
  * ``tools/async_delegation.py`` — slot admission, stale/stall monitor
  * ``tools/delegate_tool_child_run.py`` — heartbeat stale cycles, result-entry contract
  * ``tools/delegate_tool_registry.py`` — lineage ownership, exact-generation transport authority
  * ``tui_gateway/methods_subagents.py`` — shared snapshots: list follows lineage, control exact
  * ``gateway/session_ancillary.py`` — the second (canonical) shared subagent snapshot
  * ``tools/environments/local.py`` — served-profile child env, fail-closed credential scope
  * ``agent/delegation_context.py`` — the delegated-child env marker

Run with the pinned test python:
    <test python> migration/gen_gateway_delegation_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_delegation.json"

# Pinned Python defaults (all ast-asserted below against the owning module).
DEFAULT_MAX_CONCURRENT_CHILDREN = 10
DEFAULT_MAX_SPAWN_DEPTH = 1  # MAX_DEPTH
MIN_SPAWN_DEPTH = 1
HEARTBEAT_INTERVAL_S = 30
STALE_CYCLES_IDLE = 15
STALE_CYCLES_IN_TOOL = 40
STALE_IDLE_SECONDS = 450.0
STALE_IN_TOOL_SECONDS = 1200.0
STALL_GRACE_SECONDS = 120.0
TAIL_BYTES = 16384
DELEGATED_CHILD_ENV_MARKER = "HERMES_DELEGATED_CHILD_CONTEXT"
GATEWAY_MODES = {"inline": True, "background": False, "async": False}
CONTROL_ACTIONS = ("list", "steer", "stop")
SUBAGENT_SNAPSHOT_FIELDS = (
    "subagent_id", "parent_id", "depth", "goal", "delegation_id", "model",
    "started_at", "status", "tool_count", "last_tool", "accepting_steer",
)

# --------------------------------------------------------------------------- source asserts ----


def _source(path: str) -> tuple[str, ast.Module]:
    text = (_REPO / path).read_text(encoding="utf-8")
    return text, ast.parse(text, filename=path)


def _literal(node: ast.AST) -> Any:
    """Safe recursive literal reader: bounded constructors/math, never eval()."""
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and len(node.args) == 1
        and not node.keywords
    ):
        ctor = {"frozenset": frozenset, "set": set, "tuple": tuple, "list": list}[node.func.id]
        return ctor(_literal(node.args[0]))
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mult):
        return _literal(node.left) * _literal(node.right)
    if isinstance(node, ast.Dict):
        return {_literal(k): _literal(v) for k, v in zip(node.keys, node.values)}
    if isinstance(node, ast.Set):
        return {_literal(e) for e in node.elts}
    if isinstance(node, (ast.Tuple, ast.List)):
        values = [_literal(e) for e in node.elts]
        return tuple(values) if isinstance(node, ast.Tuple) else values
    return ast.literal_eval(node)


def _const(tree: ast.Module, name: str) -> Any:
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ):
            return _literal(node.value)
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef):
            for child in node.body:
                if isinstance(child, ast.Assign) and any(
                    isinstance(t, ast.Name) and t.id == name for t in child.targets
                ):
                    return _literal(child.value)
    raise AssertionError(f"{name} not assigned at module level")


def _function(tree: ast.Module, name: str) -> ast.FunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"function {name} not found")


def _method(tree: ast.Module, name: str) -> ast.FunctionDef:
    """A handler registered by ``@method("name")`` (several handlers are named ``_``)."""
    for node in ast.walk(tree):
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        for dec in node.decorator_list:
            if (
                isinstance(dec, ast.Call)
                and isinstance(dec.func, ast.Name)
                and dec.func.id == "method"
                and dec.args
                and isinstance(dec.args[0], ast.Constant)
                and dec.args[0].value == name
            ):
                return node
    raise AssertionError(f"method {name} not found")


def _segment(text: str, node: ast.AST) -> str:
    return ast.get_source_segment(text, node) or ""


def assert_source_shapes() -> None:
    """Fail here — not in a later Rust test — when a pinned source shape changes."""
    _, config = _source("tools/delegate_tool_config.py")
    assert _const(config, "_DEFAULT_MAX_CONCURRENT_CHILDREN") == DEFAULT_MAX_CONCURRENT_CHILDREN
    assert _const(config, "MAX_DEPTH") == DEFAULT_MAX_SPAWN_DEPTH
    assert _const(config, "_MIN_SPAWN_DEPTH") == MIN_SPAWN_DEPTH
    assert _const(config, "_GATEWAY_MODES") == GATEWAY_MODES
    config_text, _ = _source("tools/delegate_tool_config.py")
    mode_fn = _segment(config_text, _function(config, "gateway_delegation_inline"))
    for needle in ("mode in _GATEWAY_MODES", "not interim_enabled", "NON_MESSAGING_SESSION_SURFACES"):
        assert needle in mode_fn, needle
    pool_fn = _segment(config_text, _function(config, "_resolve_child_credential_pool"))
    for needle in ("get_custom_provider_pool_key", "parent_pool", "effective_provider == \"custom\""):
        assert needle in pool_fn, needle

    delegate_text, delegate = _source("tools/delegate_tool.py")
    build = _segment(delegate_text, _function(delegate, "_build_child_agent"))
    for needle in ("child_depth < max_spawn", '"orchestrator"', '"leaf"',
                   "delegated_profile_scope(profile_home)"):
        assert needle in build, needle

    dispatch_text, dispatch = _source("tools/delegate_tool_dispatch.py")
    run_batch = _segment(dispatch_text, _function(dispatch, "_run_batch"))
    assert "background and not session_joins_delegation" in run_batch
    dispatch_bg = _segment(dispatch_text, _function(dispatch, "_dispatch_background"))
    for needle in ("wake_sid is None", '_run_sync_with_note(batch, "no_async")', "at_capacity"):
        assert needle in dispatch_bg, needle
    wake = _segment(dispatch_text, _function(dispatch, "_resolve_async_wake_sid"))
    for needle in ("async_delivery_supported()", "HERMES_SINGLE_QUERY_SESSION"):
        assert needle in wake, needle

    async_text, async_mod = _source("tools/async_delegation.py")
    assert _const(async_mod, "_STALE_IDLE_SECONDS") == STALE_IDLE_SECONDS
    assert _const(async_mod, "_STALE_IN_TOOL_SECONDS") == STALE_IN_TOOL_SECONDS
    assert _const(async_mod, "_STALL_GRACE_SECONDS") == STALL_GRACE_SECONDS
    assert _const(async_mod, "_DEFAULT_MAX_ASYNC_CHILDREN") == 3
    assert set(_const(async_mod, "_LIVE_STATES")) == {"running", "stalling", "finalizing"}
    assert tuple(_const(async_mod, "_ACTIVE_STATES")) == ("running", "stalling")
    admitted = _segment(async_text, _function(async_mod, "_dispatch_admitted"))
    for needle in ("len(active_slots) >= max_async_children", "slot_key or delegation_id",
                   'record["slot_key"]'):
        assert needle in admitted, needle
    sweep = _segment(async_text, _function(async_mod, "_sweep_stale_locked"))
    for needle in ("_STALE_IN_TOOL_SECONDS if in_tool else _STALE_IDLE_SECONDS",
                   "_STALL_GRACE_SECONDS", "token != record.get(\"_progress_token\")"):
        assert needle in sweep, needle

    child_text, child = _source("tools/delegate_tool_child_run.py")
    assert _const(child, "_HEARTBEAT_INTERVAL") == HEARTBEAT_INTERVAL_S
    assert _const(child, "_HEARTBEAT_STALE_CYCLES_IDLE") == STALE_CYCLES_IDLE
    assert _const(child, "_HEARTBEAT_STALE_CYCLES_IN_TOOL") == STALE_CYCLES_IN_TOOL
    # The two threshold sources must agree: cycles * interval == seconds.
    assert STALE_CYCLES_IDLE * HEARTBEAT_INTERVAL_S == int(STALE_IDLE_SECONDS)
    assert STALE_CYCLES_IN_TOOL * HEARTBEAT_INTERVAL_S == int(STALE_IN_TOOL_SECONDS)
    entry = _segment(child_text, _function(child, "_build_result_entry"))
    for needle in ('"max_iterations"', '"(empty)"', '"missed_steer"', '"completed"'):
        assert needle in entry, needle

    _, registry = _source("tools/delegate_tool_registry.py")
    assert set(_const(registry, "_CONTROL_ACTIONS")) == set(CONTROL_ACTIONS)
    registry_text, _ = _source("tools/delegate_tool_registry.py")
    owns = _segment(registry_text, _function(registry, "_owns_subagent_record"))
    for needle in ("_resolve_session_lineage", "owner_agent_session_id", "ancestor_owner_session_ids"):
        assert needle in owns, needle
    transport = _segment(registry_text, _function(registry, "_subagent_transport_matches"))
    for needle in ('record.get("owner_transport") is None', "bound is transport", "contains(transport)"):
        assert needle in transport, needle

    sub_text, sub = _source("tui_gateway/methods_subagents.py")
    assert _const(sub, "_SUBAGENT_TAIL_BYTES") == TAIL_BYTES
    assert tuple(_const(sub, "_SUBAGENT_SNAPSHOT_FIELDS")) == SUBAGENT_SNAPSHOT_FIELDS
    visible = _segment(sub_text, _function(sub, "_visible_subagent_records"))
    for needle in ("_owns_subagent_record", "_subagent_transport_matches", "owner_agent_session_id"):
        assert needle in visible, needle
    tail = _segment(sub_text, _method(sub, "subagent.tail"))
    for needle in ("_SUBAGENT_TAIL_BYTES", '"available"', '"truncated"'):
        assert needle in tail, needle
    listing = _segment(sub_text, _method(sub, "subagent.list"))
    assert '"delegations"' in listing

    _, ancillary = _source("gateway/session_ancillary.py")
    assert _const(ancillary, "_TAIL_BYTES") == TAIL_BYTES
    assert tuple(_const(ancillary, "_SUBAGENT_FIELDS")) == SUBAGENT_SNAPSHOT_FIELDS

    local_text, local = _source("tools/environments/local.py")
    served = _segment(local_text, _function(local, "served_profile_child_env"))
    for needle in ("UnscopedSecretError", "strip_launch_profile_env", "inherit_credentials"):
        assert needle in served, needle
    routed = _segment(local_text, _function(local, "_is_routed_home"))
    assert "get_routing_process_hermes_home" in routed

    _, context = _source("agent/delegation_context.py")
    assert _const(context, "DELEGATED_CHILD_ENV_MARKER") == DELEGATED_CHILD_ENV_MARKER
    context_text, _ = _source("agent/delegation_context.py")
    spawned = _segment(context_text, _function(context, "is_delegated_child_process_context"))
    assert "os.environ.get(DELEGATED_CHILD_ENV_MARKER)" in spawned


# --------------------------------------------------------------------------- Python mirrors ----


def _spawn(f: dict) -> dict:
    """Spawn authorization: depth/slot/profile/one-shot gates plus depth-derived role."""
    child_depth = int(f["depth"]) + 1
    max_spawn = max(int(f["max_spawn_depth"]), MIN_SPAWN_DEPTH)
    cap = max(1, int(f["max_concurrent_children"]))
    role = "orchestrator" if f["orchestrator_enabled"] and child_depth < max_spawn else "leaf"
    active = sorted(f["active_slots"])
    reason = None
    if f["spawn_paused"]:
        reason = "paused"
    elif int(f["depth"]) >= max_spawn:
        reason = "depth_exhausted"
    elif bool(f["profile_home"]) and not f["profile_bound"]:
        reason = "profile_unbound"
    elif (f["oneshot_session"] and f["oneshot_max_children"] > 0
          and int(f["oneshot_spent"]) + int(f["requested_children"]) > f["oneshot_max_children"]):
        reason = "oneshot_exhausted"
    elif f["slot_key"] not in active and len(active) >= cap:
        reason = "slot_exhausted"
    return {
        "allowed": reason is None,
        "reason": reason,
        "effective_role": role,
        "child_depth": child_depth,
        "active_slots": active,
    }


def _run_mode(f: dict) -> dict:
    """inline / async / external child run selection (gateway_mode + finite-consumer gates)."""
    mode = f["gateway_mode"]
    if mode == "inline":
        joins = True
    elif mode in ("background", "async"):
        joins = False
    else:  # auto
        joins = not f["interim_enabled"] and not f["non_messaging_surface"]
    if f["external_backend"]:
        return {"mode": "external", "note": None}
    if int(f["depth"]) > 0:
        return {"mode": "inline", "note": None}
    if not f["background_requested"] or joins:
        return {"mode": "inline", "note": None}
    finite_inline = (f["oneshot_session"] or f["finite_turn"] is True
                     or (f["finite_turn"] is None and f["session_env_single_query"]))
    if finite_inline or not f["async_delivery_supported"]:
        return {"mode": "inline", "note": "no_async"}
    if f["pool_at_capacity"]:
        return {"mode": "inline", "note": "at_capacity"}
    return {"mode": "async", "note": None}


def _resolve_target(sid: str, lineage: dict) -> str:
    """Best-effort compression-tip resolution; unchanged when unavailable."""
    return lineage.get(sid, sid)


def _tip_set(ids: list[str], lineage: dict) -> set[str]:
    return {_resolve_target(sid, lineage) for sid in ids if sid}


def _record_visible(record: dict, sid: str, tips: set[str], lineage: dict) -> bool:
    if record["is_completion_unit"]:
        return False
    if (record["exact_owner_session_id"] == sid
            and record["transport_matches"] and record["record_is_owner"]):
        return True
    if record["is_descendant"]:
        return True
    return _resolve_target(record["owner_agent_session_id"], lineage) in tips


def _lineage(f: dict) -> dict:
    """Shared snapshot spine: list follows durable lineage; control stays exact-generation."""
    sid = f["session_id"]
    gen_ok = bool(f["live_session_id"]) and bool(f["live_generation"]) and (
        f["requested_session_id"] == f["live_session_id"]
        and f["requested_generation"] == f["live_generation"]
    )
    tip = _resolve_target(sid, f["lineage"])
    tips = _tip_set([sid, f["owner_agent_session_id"], *f["extra_owner_ids"]], f["lineage"])
    action = f["action"]
    base = {"decision": "rejected", "reason": None, "visible": [], "delegations": [],
            "target": None, "spine_tip": tip}
    if action == "list":
        if not gen_ok:
            return {**base, "reason": "no_authority"}
        visible = sorted(r["subagent_id"] for r in f["records"]
                         if _record_visible(r, sid, tips, f["lineage"]))
        return {**base, "decision": "listed", "visible": visible}

    candidate = next((r for r in f["records"] if r["subagent_id"] == f["subagent_id"]), None)
    if candidate is None:
        return {**base, "reason": "not_found"}
    if candidate["is_completion_unit"]:
        return {**base, "decision": "unavailable", "reason": "completion_unit",
                "target": candidate["subagent_id"]}
    if not gen_ok:
        return {**base, "decision": "unavailable", "reason": "foreign_generation",
                "target": candidate["subagent_id"]}
    owned = ((candidate["exact_owner_session_id"] == sid
              and candidate["transport_matches"] and candidate["record_is_owner"])
             or candidate["is_descendant"])
    if not owned:
        return {**base, "decision": "unavailable", "reason": "no_authority",
                "target": candidate["subagent_id"]}
    target = candidate["subagent_id"]
    if action == "tail":
        return {**base, "decision": "available", "target": target}
    if action == "steer":
        if f["empty_steer"]:
            return {**base, "reason": "empty_steer", "target": target}
        if not candidate["accepting_steer"]:
            return {**base, "reason": "steer_closed", "target": target}
        return {**base, "decision": "queued", "target": target}
    if action == "interrupt":
        return {**base, "decision": "interrupted", "target": target}
    return {**base, "reason": "not_found"}


def _stall(f: dict) -> dict:
    """Async stale/stall verdict; complements (never duplicates) the heartbeat tick."""
    if f["status"] == "stalling":
        if float(f["interrupted_for_s"]) >= float(f["grace_s"]):
            return {"next": "stalling", "action": "force_finalize",
                    "quiet_for_s": float(f["quiet_for_s"]),
                    "threshold_s": float(f["threshold_s"]), "phase": f["phase"]}
        return {"next": "stalling", "action": "none", "quiet_for_s": float(f["quiet_for_s"]),
                "threshold_s": float(f["threshold_s"]), "phase": f["phase"]}
    if f["status"] != "running" or not f["started"] or f["token_changed"]:
        return {"next": f["status"], "action": "none", "quiet_for_s": float(f["quiet_for_s"]),
                "threshold_s": 0.0, "phase": "none"}
    limit = float(f["in_tool_threshold_s"] if f["in_tool"] else f["idle_threshold_s"])
    quiet = float(f["quiet_for_s"])
    if quiet >= limit:
        return {"next": "stalling", "action": "interrupt", "quiet_for_s": quiet,
                "threshold_s": limit, "phase": "in_tool" if f["in_tool"] else "idle"}
    return {"next": f["status"], "action": "none", "quiet_for_s": quiet,
            "threshold_s": 0.0, "phase": "none"}


def _adoption(f: dict) -> dict:
    """Child result adoption into the parent transcript (status/exit_reason/truncated contract)."""
    if f["interrupted"]:
        if f["stale_stop"]:
            status = exit_reason = "timeout"
        else:
            status = exit_reason = "interrupted"
    elif f["failed"]:
        status, exit_reason = "failed", "error"
    else:
        exit_reason = "completed" if f["completed"] else "max_iterations"
        status = "completed" if f["usable_summary"] else "failed"
    return {
        "status": status,
        "exit_reason": exit_reason,
        "truncated": exit_reason == "max_iterations",
        "adopt": True,  # never silently drop a child's terminal entry
        "note": "steer_missed" if f["missed_steer"] else None,
    }


def _credential(f: dict) -> dict:
    """Child-worker credential scope: served-profile env + parent pool sharing rules."""
    home = f["profile_home"] or ""
    routed = bool(f["profile_home"]) and not f["target_is_launch_profile"]
    reason = None
    if f["inherit_credentials"] and not f["profile_bound"] and f["multiplex_active"]:
        reason = "unbound_profile"
    if not f["provider"]:
        share = bool(f["parent_pool_exists"])
    elif f["custom_endpoint"]:
        share = bool(f["custom_endpoint_registered"] and f["parent_pool_exists"]
                     and f["same_provider"] and f["endpoint_matches"])
    else:
        share = bool(f["same_provider"] and f["parent_pool_exists"] and f["endpoint_matches"])
    return {
        "allowed": reason is None,
        "reason": reason,
        "home": home,
        "strip_launch_env": routed,
        "scrub_credentials": routed,
        "overlay_target_secrets": bool(f["inherit_credentials"] and f["profile_bound"]
                                       and reason is None),
        "share_parent_pool": share,
        "marker": DELEGATED_CHILD_ENV_MARKER,
        "fenced": bool(f["delegated_context_marker"]),
    }


MIRRORS = {
    "spawn": _spawn,
    "run_mode": _run_mode,
    "lineage": _lineage,
    "stall": _stall,
    "adoption": _adoption,
    "credential": _credential,
}


# --------------------------------------------------------------------------- fact builders ----


def _spawn_facts(**changes: Any) -> dict:
    facts = {
        "depth": 0, "max_spawn_depth": 1, "max_concurrent_children": 10,
        "active_slots": [], "slot_key": "c1", "spawn_paused": False,
        "oneshot_session": False, "oneshot_spent": 0, "oneshot_max_children": 2,
        "orchestrator_enabled": True, "profile_home": None, "profile_bound": True,
        "requested_children": 1,
    }
    facts.update(changes)
    return facts


def _run_mode_facts(**changes: Any) -> dict:
    facts = {
        "depth": 0, "background_requested": False, "gateway_mode": "auto",
        "interim_enabled": False, "non_messaging_surface": False,
        "async_delivery_supported": True, "oneshot_session": False,
        "finite_turn": None, "session_env_single_query": False,
        "pool_at_capacity": False, "external_backend": False,
    }
    facts.update(changes)
    return facts


def _record(sid: str, **changes: Any) -> dict:
    record = {
        "subagent_id": sid, "exact_owner_session_id": "s-live", "transport_matches": True,
        "record_is_owner": True, "is_descendant": False, "owner_agent_session_id": "s-live",
        "is_completion_unit": False, "accepting_steer": True, "exists": True,
    }
    record.update(changes)
    return record


def _lineage_facts(action: str, **changes: Any) -> dict:
    facts = {
        "action": action, "session_id": "s-live", "requested_session_id": "s-live",
        "requested_generation": "g1", "live_session_id": "s-live", "live_generation": "g1",
        "owner_agent_session_id": "s-owner", "extra_owner_ids": [], "lineage": {},
        "subagent_id": "sa-1", "empty_steer": False, "records": [_record("sa-1")],
    }
    facts.update(changes)
    return facts


def _stall_facts(**changes: Any) -> dict:
    facts = {
        "status": "running", "started": True, "token_changed": False, "in_tool": False,
        "quiet_for_s": 0.0, "interrupted_for_s": 0.0, "grace_s": STALL_GRACE_SECONDS,
        "idle_threshold_s": STALE_IDLE_SECONDS, "in_tool_threshold_s": STALE_IN_TOOL_SECONDS,
        "threshold_s": 0.0, "phase": "none",
    }
    facts.update(changes)
    return facts


def _adoption_facts(**changes: Any) -> dict:
    facts = {
        "interrupted": False, "stale_stop": False, "failed": False, "completed": True,
        "usable_summary": True, "missed_steer": None,
    }
    facts.update(changes)
    return facts


def _credential_facts(**changes: Any) -> dict:
    facts = {
        "profile_home": None, "target_is_launch_profile": True, "profile_bound": True,
        "multiplex_active": False, "inherit_credentials": False, "provider": True,
        "parent_pool_exists": True, "same_provider": True, "endpoint_matches": True,
        "custom_endpoint": False, "custom_endpoint_registered": False,
        "delegated_context_marker": True,
    }
    facts.update(changes)
    return facts


def _case(name: str, kind: str, facts: dict) -> dict:
    return {"kind": kind, "name": name, "facts": facts, "expected": MIRRORS[kind](facts)}


def _cases() -> list[dict]:
    assert_source_shapes()
    cases: list[dict] = []

    # spawn authorization (7)
    cases.append(_case("spawn_allowed_leaf", "spawn", _spawn_facts()))
    cases.append(_case("spawn_allowed_orchestrator", "spawn", _spawn_facts(
        depth=1, max_spawn_depth=3)))
    cases.append(_case("spawn_paused", "spawn", _spawn_facts(spawn_paused=True)))
    cases.append(_case("spawn_depth_exhausted", "spawn", _spawn_facts(
        depth=2, max_spawn_depth=2)))
    cases.append(_case("spawn_slot_exhausted", "spawn", _spawn_facts(
        max_concurrent_children=1, active_slots=["s1"], slot_key="s2")))
    cases.append(_case("spawn_slot_shared_when_active", "spawn", _spawn_facts(
        max_concurrent_children=1, active_slots=["c1"])))
    cases.append(_case("spawn_profile_unbound", "spawn", _spawn_facts(
        profile_home="secondary", profile_bound=False)))
    cases.append(_case("spawn_oneshot_exhausted", "spawn", _spawn_facts(
        oneshot_session=True, oneshot_spent=2, requested_children=1)))

    # run mode (7)
    cases.append(_case("mode_inline_default", "run_mode", _run_mode_facts()))
    cases.append(_case("mode_inline_gateway", "run_mode", _run_mode_facts(
        background_requested=True, gateway_mode="inline")))
    cases.append(_case("mode_auto_human_joins", "run_mode", _run_mode_facts(
        background_requested=True, interim_enabled=False)))
    cases.append(_case("mode_async_background", "run_mode", _run_mode_facts(
        background_requested=True, gateway_mode="background")))
    cases.append(_case("mode_no_async_finite", "run_mode", _run_mode_facts(
        background_requested=True, gateway_mode="background", oneshot_session=True)))
    cases.append(_case("mode_at_capacity", "run_mode", _run_mode_facts(
        background_requested=True, gateway_mode="background", pool_at_capacity=True)))
    cases.append(_case("mode_external_route", "run_mode", _run_mode_facts(
        background_requested=True, external_backend=True)))
    cases.append(_case("mode_nested_always_sync", "run_mode", _run_mode_facts(
        background_requested=True, gateway_mode="background", depth=1)))

    # lineage spine (8)
    cases.append(_case("list_exact_owner", "lineage", _lineage_facts("list")))
    cases.append(_case("list_durable_lineage", "lineage", _lineage_facts(
        "list", owner_agent_session_id="s-old", lineage={"s-old": "s-tip"},
        extra_owner_ids=["s-old"], records=[_record(
            "sa-durable", exact_owner_session_id="s-old", transport_matches=False,
            record_is_owner=False, owner_agent_session_id="s-old")])))
    cases.append(_case("list_completion_units_hidden", "lineage", _lineage_facts(
        "list", records=[_record("unit", is_completion_unit=True)])))
    cases.append(_case("list_foreign_generation", "lineage", _lineage_facts(
        "list", requested_generation="g-stale")))
    cases.append(_case("tail_exact_owner", "lineage", _lineage_facts("tail")))
    cases.append(_case("tail_foreign_record", "lineage", _lineage_facts(
        "tail", records=[_record("sa-1", exact_owner_session_id="s-other",
                                 transport_matches=False, record_is_owner=False)])))
    cases.append(_case("steer_queued", "lineage", _lineage_facts("steer")))
    cases.append(_case("steer_closed", "lineage", _lineage_facts(
        "steer", records=[_record("sa-1", accepting_steer=False)])))
    cases.append(_case("interrupt_subtree", "lineage", _lineage_facts(
        "interrupt", records=[_record("sa-nested", exact_owner_session_id="s-parent",
                                      is_descendant=True)], subagent_id="sa-nested")))

    # heartbeat/stall (6)
    cases.append(_case("stall_idle_fires", "stall", _stall_facts(
        quiet_for_s=STALE_IDLE_SECONDS)))
    cases.append(_case("stall_in_tool_fires", "stall", _stall_facts(
        quiet_for_s=STALE_IN_TOOL_SECONDS, in_tool=True)))
    cases.append(_case("stall_progress_refreshes", "stall", _stall_facts(
        token_changed=True, quiet_for_s=999.0)))
    cases.append(_case("stall_queued_not_stalled", "stall", _stall_facts(
        started=False, quiet_for_s=9999.0)))
    cases.append(_case("stall_grace_expires", "stall", _stall_facts(
        status="stalling", interrupted_for_s=STALL_GRACE_SECONDS, quiet_for_s=460.0,
        threshold_s=STALE_IDLE_SECONDS, phase="idle")))
    cases.append(_case("stall_grace_pending", "stall", _stall_facts(
        status="stalling", interrupted_for_s=30.0, quiet_for_s=460.0,
        threshold_s=STALE_IDLE_SECONDS, phase="idle")))

    # result adoption (7)
    cases.append(_case("adopt_completed", "adoption", _adoption_facts()))
    cases.append(_case("adopt_max_iterations", "adoption", _adoption_facts(completed=False)))
    cases.append(_case("adopt_failed", "adoption", _adoption_facts(failed=True)))
    cases.append(_case("adopt_interrupted", "adoption", _adoption_facts(interrupted=True)))
    cases.append(_case("adopt_stale_timeout", "adoption", _adoption_facts(
        interrupted=True, stale_stop=True)))
    cases.append(_case("adopt_missed_steer", "adoption", _adoption_facts(
        missed_steer="do X instead")))
    cases.append(_case("adopt_empty_summary", "adoption", _adoption_facts(
        usable_summary=False)))

    # credential scope (7)
    cases.append(_case("cred_inherit_same_profile", "credential", _credential_facts()))
    cases.append(_case("cred_routed_scrub", "credential", _credential_facts(
        profile_home="secondary", target_is_launch_profile=False)))
    cases.append(_case("cred_routed_inherit", "credential", _credential_facts(
        profile_home="secondary", target_is_launch_profile=False,
        inherit_credentials=True)))
    cases.append(_case("cred_unbound_multiplex", "credential", _credential_facts(
        inherit_credentials=True, profile_bound=False, multiplex_active=True)))
    cases.append(_case("cred_custom_unregistered", "credential", _credential_facts(
        custom_endpoint=True)))
    cases.append(_case("cred_custom_registered", "credential", _credential_facts(
        custom_endpoint=True, custom_endpoint_registered=True)))
    cases.append(_case("cred_no_provider_fixed", "credential", _credential_facts(
        provider=False)))

    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names), names
    return cases


def _build() -> dict:
    return {
        "schema": {
            "note": "All facts injected; no clock/env/process/store reads. Pure Python mirrors.",
            "defaults": {
                "max_concurrent_children": DEFAULT_MAX_CONCURRENT_CHILDREN,
                "max_spawn_depth": DEFAULT_MAX_SPAWN_DEPTH,
                "min_spawn_depth": MIN_SPAWN_DEPTH,
                "heartbeat_interval_s": HEARTBEAT_INTERVAL_S,
                "stale_cycles_idle": STALE_CYCLES_IDLE,
                "stale_cycles_in_tool": STALE_CYCLES_IN_TOOL,
                "stale_idle_seconds": STALE_IDLE_SECONDS,
                "stale_in_tool_seconds": STALE_IN_TOOL_SECONDS,
                "stall_grace_seconds": STALL_GRACE_SECONDS,
                "tail_bytes": TAIL_BYTES,
                "capabilities": list(CONTROL_ACTIONS),
                "snapshot_fields": list(SUBAGENT_SNAPSHOT_FIELDS),
            },
        },
        "cases": _cases(),
    }


def main() -> None:
    doc = _build()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    print(f"wrote {OUT} ({len(doc['cases'])} cases)")


if __name__ == "__main__":
    main()
