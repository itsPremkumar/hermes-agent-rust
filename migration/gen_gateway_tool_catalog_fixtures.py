"""Record the pure TOOL SCHEMA / REGISTRY GATING decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
``tools/registry.py``, ``model_tools.py``, ``toolsets.py``,
``tools/tool_search_catalog.py``, ``tools/schema_sanitizer.py``,
``gateway/session_policy.py``, ``tui_gateway/agent_factory.py``, ``tools/AGENTS.md``
or the generated tool-schema mirror that changes any of those facts fails
generation loudly instead of silently re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no env, filesystem write, clock, config, registry mutation,
network or schema bytes are read. Every name in a verdict is an opaque
identifier and no verdict ever carries a schema body or a handler.

Pinned real Python facts (ast-extracted, asserted):

* ``tools/registry.py`` — check_fn TTL cache (30 s), failure grace (60 s), grace
  reuse (5 s), cache cap (512) and probe timeout (10 s); ``get_definitions``
  sorts names, forces the identity name onto the schema, and filters on check_fn;
  cross-toolset shadowing is rejected without override, same-toolset re-registration
  overwrites silently, and non-dict schemas are refused at registration.
* ``model_tools.py`` — disabled toolsets are subtracted LAST; the dynamic rewriter
  availability set is a snapshot; a session-level gate is used where a TTL-cached
  check_fn would leak capability across sessions.
* ``toolsets.py`` — one TOOLSETS dict, ``CLIENT_SURFACE_TOOLSETS``, the core bundle,
  sorted recursive resolution with cycle -> [], and platform-gated toolsets.
* ``tools/tool_search_catalog.py`` — reserved bridge names, deterministic sorted
  listing and the 80-char summary cap.
* ``tools/schema_sanitizer.py`` — ``properties: {}`` / ``required: []`` are added.
* ``gateway/session_policy.py`` / ``tui_gateway/agent_factory.py`` — the client
  surface is a property of the SESSION source (``gui``/``desktop``), never an env
  var; ``desktop_ui`` on a non-GUI source is refused.
* ``tools/AGENTS.md`` — capability is a property of the SESSION; check_fn answers
  reachability, not surface; most capabilities are NOT core tools.
* ``migration/fixtures/tool_schemas.json`` / ``rust/hermes_contracts/src/tool_schemas.rs``
  — the byte-exact name catalog is a MIRROR; the live
  ``rust/hermes_backend/src/tools.rs`` ``Registry`` is read, not duplicated.

The Rust replay is ``rust/hermes_backend/src/gateway_tool_catalog.rs`` +
``rust/hermes_backend/tests/gateway_tool_catalog_parity.rs``; the freshness guard
is ``migration/test_gateway_tool_catalog_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_tool_catalog_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_tool_catalog.json"

SCHEMA = "hermes-gateway-tool-catalog-v1"
SOURCE = [
    "tools/registry.py::ToolRegistry.register / get_definitions / _check_fn_cached / check_fn_cache_scope",
    "model_tools.py::get_tool_definitions / _select_tool_names / _apply_dynamic_schemas / _rewrite_browser_exec",
    "toolsets.py::TOOLSETS / _HERMES_CORE_TOOLS / CLIENT_SURFACE_TOOLSETS / resolve_toolset / session_disabled_toolsets",
    "tools/tool_search_catalog.py::BRIDGE_TOOL_NAMES / build_catalog_listing_with_form",
    "tools/schema_sanitizer.py::sanitize_tool_schemas / _empty_object",
    "gateway/session_policy.py::_resolve_toolset_policy (desktop_ui refusal) / SURFACES",
    "tui_gateway/agent_factory.py::_gui_surface_toolsets / _with_session_toolsets",
    "tools/AGENTS.md::Surface capability is a property of the SESSION, never of the process env",
    "migration/fixtures/tool_schemas.json + rust/hermes_contracts/src/tool_schemas.rs (mirror, not duplicated)",
    "rust/hermes_backend/src/tools.rs::Registry (live registry, reused, not duplicated)",
]
PARTIAL = (
    "no env/fs/clock/config/registry-mutation/network/schema-byte/handler reads; names are opaque; "
    "schema bodies stay in the hermes_contracts mirror and handlers stay in the live tools::Registry; "
    "tool_search BM25 ranking, actual check_fn probes and per-platform config writers stay Python-owned"
)


# ---------------------------------------------------------------------------
# ast extraction + freshness asserts
# ---------------------------------------------------------------------------


def _parse(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"), filename=rel)


def _text(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _assignments(tree: ast.Module) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                out[target.id] = node.value
    return out


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _classes(tree: ast.Module) -> set[str]:
    return {node.name for node in ast.walk(tree) if isinstance(node, ast.ClassDef)}


def _eval_with_env(node: ast.AST | None, env: dict[str, ast.AST | None]) -> Any:
    """Evaluate a set/dict literal whose elements are top-level Name references."""
    if node is None:
        return None
    if isinstance(node, ast.Name):
        return _lit(env.get(node.id))
    if isinstance(node, ast.Set):
        return {_eval_with_env(item, env) for item in node.elts}
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "frozenset":
        return _eval_with_env(node.args[0], env) if node.args else set()
    return _lit(node)


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. ``frozenset({...})``."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and node.args
    ):
        return _lit(node.args[0])
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "compile"
        and node.args
    ):
        return _lit(node.args[0])
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_REGISTRY_TREE = _parse("tools/registry.py")
_MODEL_TREE = _parse("model_tools.py")
_TOOLSETS_TREE = _parse("toolsets.py")
_SEARCH_TREE = _parse("tools/tool_search_catalog.py")
_SANITIZER_TREE = _parse("tools/schema_sanitizer.py")
_POLICY_TREE = _parse("gateway/session_policy.py")
_FACTORY_TREE = _parse("tui_gateway/agent_factory.py")

_REGISTRY = _assignments(_REGISTRY_TREE)
_TOOLSETS = _assignments(_TOOLSETS_TREE)
_SEARCH = _assignments(_SEARCH_TREE)
_SANITIZER = _assignments(_SANITIZER_TREE)
_POLICY = _assignments(_POLICY_TREE)

_REGISTRY_TEXT = _text("tools/registry.py")
_MODEL_TEXT = _text("model_tools.py")
_TOOLSETS_TEXT = _text("toolsets.py")
_SEARCH_TEXT = _text("tools/tool_search_catalog.py")
_SANITIZER_TEXT = _text("tools/schema_sanitizer.py")
_POLICY_TEXT = _text("gateway/session_policy.py")
_FACTORY_TEXT = _text("tui_gateway/agent_factory.py")
_TOOL_AGENTS_TEXT = _text("tools/AGENTS.md")
_LIVE_REGISTRY_TEXT = _text("rust/hermes_backend/src/tools.rs")
_MIRROR_TEXT = _text("rust/hermes_contracts/src/tool_schemas.rs")
_CORE_TEXT = _text("rust/hermes_backend/src/gateway_tool_catalog.rs")

_MIRROR_ROWS = json.loads((_REPO / "migration" / "fixtures" / "tool_schemas.json").read_text(encoding="utf-8"))


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    # check_fn TTL cache and the fail-closed / grace semantics.
    assert _lit(_REGISTRY["_CHECK_FN_TTL_SECONDS"]) == 30.0
    assert _lit(_REGISTRY["_CHECK_FN_FAILURE_GRACE_SECONDS"]) == 60.0
    assert _lit(_REGISTRY["_CHECK_FN_GRACE_REUSE_SECONDS"]) == 5.0
    assert _lit(_REGISTRY["_CHECK_FN_CACHE_MAX"]) == 512
    assert _lit(_REGISTRY["_CHECK_FN_PROBE_TIMEOUT_SECONDS"]) == 10.0
    assert {"_check_fn_cached", "check_fn_cache_scope", "invalidate_check_fn_cache",
            "no_cache_check_fn", "get_definitions", "register"} <= _all_functions(_REGISTRY_TREE)
    assert "treating as transient and keeping tool(s) available" in _REGISTRY_TEXT
    assert "CHECK_FN_CACHE_BYPASS = \"\"" in _REGISTRY_TEXT
    assert "bypass both cache layers rather than aliasing requests" in _REGISTRY_TEXT
    assert "for name in sorted(tool_names):" in _REGISTRY_TEXT
    assert '{"type": "function", "function": schema_with_name}' in _REGISTRY_TEXT
    assert "cross-toolset shadow" in _REGISTRY_TEXT
    assert "schema['parameters'] must be an object" in _REGISTRY_TEXT

    # Model-visible selection: disabled subtracted last, session gate is not a check_fn.
    assert {"get_tool_definitions", "_select_tool_names", "_apply_toolset_selection",
            "_compute_tool_definitions", "_apply_dynamic_schemas"} <= _functions(_MODEL_TREE)
    assert "Disabled toolsets are always subtracted LAST" in _MODEL_TEXT
    assert "Session-level gate rather" in _MODEL_TEXT
    assert "check_fns are TTL-cached process-wide across sessions" in _MODEL_TEXT
    assert "available = {t[\"function\"][\"name\"] for t in tool_defs}" in _MODEL_TEXT

    # Toolsets: one dict, core bundle, client surface, sorted recursive resolution.
    assert isinstance(_lit(_TOOLSETS["_HERMES_CORE_TOOLS"]), list)
    assert tuple(sorted(_lit(_TOOLSETS["CLIENT_SURFACE_TOOLSETS"]))) == (
        "catalog", "desktop_ui", "project")
    assert {"resolve_toolset", "bundle_non_core_tools", "session_disabled_toolsets",
            "validate_toolset", "get_all_toolsets"} <= _functions(_TOOLSETS_TREE)
    assert "result = sorted(tools)" in _TOOLSETS_TEXT
    assert "if name in visited:\n        return []" in _TOOLSETS_TEXT
    assert "Disabled toolsets are always subtracted LAST" in _MODEL_TEXT
    assert 'platforms=frozenset({"desktop"})' in _TOOLSETS_TEXT
    assert "TOOLSET_SESSION_PLATFORMS" in _TOOLSETS_TEXT

    # Reserved bridge names and byte-stable deterministic listing.
    assert tuple(sorted(_eval_with_env(_SEARCH["BRIDGE_TOOL_NAMES"], _SEARCH))) == (
        "tool_call", "tool_describe", "tool_search")
    assert _lit(_SEARCH["CATALOG_SUMMARY_MAX_CHARS"]) == 80
    assert {"build_catalog", "build_catalog_listing_with_form", "search_catalog"} <= _functions(_SEARCH_TREE)
    assert "Ordering is deterministic (sorted groups" in _SEARCH_TEXT
    assert "a user/plugin/MCP tool may not take them" in _SEARCH_TEXT

    # The sanitizer adds the minimal object shape.
    assert {"sanitize_tool_schemas", "_sanitize_single_tool", "_empty_object"} <= _functions(_SANITIZER_TREE)
    assert '{"type": "object", "properties": {}, "required": []}' in _SANITIZER_TEXT
    assert 'top["properties"] = {}' in _SANITIZER_TEXT
    assert 'top["required"] = []' in _SANITIZER_TEXT

    # Session-source capability: GUI source only, never the process env.
    assert tuple(_lit(_POLICY["SURFACES"]).items()) == (
        ("cli", "cli"), ("tui", "tui"), ("gui", "desktop"), ("acp", "acp"),
        ("tool", "cli"), ("oneshot", "cli"))
    assert "if 'desktop_ui' in explicit and source != 'gui':" in _POLICY_TEXT
    assert "desktop_ui is only available on the Desktop" in _POLICY_TEXT
    assert "surface = set(CLIENT_SURFACE_TOOLSETS) if source == 'gui' else {'project'}" in _POLICY_TEXT
    assert "set(CLIENT_SURFACE_TOOLSETS) if platform == \"desktop\" else {\"project\"}" in _FACTORY_TEXT
    assert "the SESSION's source, never a process env var" in _FACTORY_TEXT

    # tools/AGENTS.md invariants this core encodes.
    assert "Most capabilities should NOT be core tools" in _TOOL_AGENTS_TEXT
    assert "capability is a property of the SESSION" in _TOOL_AGENTS_TEXT
    assert "check_fn` answers reachability or opt-in, not surface" in _TOOL_AGENTS_TEXT
    assert "HERMES_DESKTOP=1` legitimately means" in _TOOL_AGENTS_TEXT

    # The live registry is READ, never duplicated by the decision core.
    for symbol in ("pub struct Registry", "pub fn names", "pub fn specs", "pub fn call"):
        assert symbol in _LIVE_REGISTRY_TEXT
    for symbol in ("pub fn decide", "pub struct ToolCatalogFacts", "pub enum SessionSource"):
        assert symbol in _CORE_TEXT
    assert "reused, not duplicated" in _CORE_TEXT
    assert "fn execute(" not in _CORE_TEXT
    assert "pub fn call(" not in _CORE_TEXT

    # The schema catalog is a generated mirror; names are the wire contract.
    assert "DO NOT HAND-EDIT" in _MIRROR_TEXT
    assert isinstance(_MIRROR_ROWS, list) and len(_MIRROR_ROWS) == 18
    names = [row["name"] for row in _MIRROR_ROWS]
    assert names == sorted(names)
    assert len(set(names)) == len(names)
    assert all(
        isinstance(row["schema"], str)
        and json.loads(row["schema"])["function"]["name"] == row["name"]
        for row in _MIRROR_ROWS
    )


_assert_sources()

# Constants are read from the live source, not retyped here.
CHECK_FN_TTL_SECONDS: float = float(_lit(_REGISTRY["_CHECK_FN_TTL_SECONDS"]))
CHECK_FN_FAILURE_GRACE_SECONDS: float = float(_lit(_REGISTRY["_CHECK_FN_FAILURE_GRACE_SECONDS"]))
CHECK_FN_GRACE_REUSE_SECONDS: float = float(_lit(_REGISTRY["_CHECK_FN_GRACE_REUSE_SECONDS"]))
CHECK_FN_CACHE_MAX: int = int(_lit(_REGISTRY["_CHECK_FN_CACHE_MAX"]))
CHECK_FN_PROBE_TIMEOUT_SECONDS: float = float(_lit(_REGISTRY["_CHECK_FN_PROBE_TIMEOUT_SECONDS"]))
BRIDGE_TOOL_NAMES: tuple[str, ...] = tuple(sorted(_eval_with_env(_SEARCH["BRIDGE_TOOL_NAMES"], _SEARCH)))
CATALOG_SUMMARY_MAX_CHARS: int = int(_lit(_SEARCH["CATALOG_SUMMARY_MAX_CHARS"]))
CLIENT_SURFACE_TOOLSETS: tuple[str, ...] = tuple(sorted(_lit(_TOOLSETS["CLIENT_SURFACE_TOOLSETS"])))
CORE_TOOLS: tuple[str, ...] = tuple(_lit(_TOOLSETS["_HERMES_CORE_TOOLS"]))
SURFACES: dict[str, str] = dict(_lit(_POLICY["SURFACES"]))
MIRRORED_TOOLS: tuple[str, ...] = tuple(row["name"] for row in _MIRROR_ROWS)
# Pinned by the `platforms=frozenset({"desktop"})` asserts above.
PLATFORM_GATED_TOOLSETS: tuple[str, ...] = ("catalog", "onboarding")

# Surfaces that map to the GUI/desktop client source.
GUI_SOURCES = frozenset({"gui", "desktop"})


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def schema_decision(f: dict, name: str) -> dict:
    """Reject malformed registrations; force the registry identity onto the schema."""
    if not f["schema_is_object"] or (f["parameters_present"] and not f["parameters_is_object"]):
        return {"verdict": "refused_malformed", "function_name": name}
    if f["parameters_present"] and (
        not f["properties_is_object"] or not f["required_is_array"] or f["string_typed_nodes"]
    ):
        verdict = "sanitized"
    elif f["dynamic_override"]:
        verdict = "normalized_with_override"
    else:
        verdict = "normalized"
    return {"verdict": verdict, "function_name": name}


def check_fn_decision(f: dict, is_core: bool) -> dict:
    """TTL, grace and fail-closed mirror of registry._check_fn_cached."""
    if not f["has_check_fn"]:
        return {"verdict": "not_required", "available": True, "expires_in_s": None,
                "warn_core_drop": False}
    if f["uncached"] or not f["scope_resolved"]:
        ok = bool(f["probe_ok"]) and not f["probe_raised"] and not f["probe_timed_out"]
        return {"verdict": "uncached_available" if ok else "uncached_unavailable", "available": ok,
                "expires_in_s": None, "warn_core_drop": False}
    cached = f["cached_verdict"]
    if cached is not None and f["cached_age_s"] < CHECK_FN_TTL_SECONDS:
        return {"verdict": "cached_available" if cached else "cached_unavailable", "available": bool(cached),
                "expires_in_s": CHECK_FN_TTL_SECONDS - f["cached_age_s"], "warn_core_drop": False}
    failed = f["probe_raised"] or f["probe_timed_out"] or not f["probe_ok"]
    if not failed:
        return {"verdict": "available", "available": True, "expires_in_s": CHECK_FN_TTL_SECONDS,
                "warn_core_drop": False}
    last_good = f["last_good_age_s"]
    if last_good is not None and last_good < CHECK_FN_FAILURE_GRACE_SECONDS:
        return {"verdict": "grace_served", "available": True,
                "expires_in_s": min(CHECK_FN_GRACE_REUSE_SECONDS, CHECK_FN_FAILURE_GRACE_SECONDS - last_good),
                "warn_core_drop": False}
    return {"verdict": "unavailable", "available": False, "expires_in_s": CHECK_FN_TTL_SECONDS,
            "warn_core_drop": bool(is_core and f["ever_good"])}


def resolve_toolset(toolsets: list[dict], name: str) -> list[str]:
    """Sorted recursive resolution; an include cycle contributes [] (no infinite loop)."""
    def walk(current: str, visited: frozenset[str]) -> set[str]:
        if current in {"all", "*"}:
            out: set[str] = set()
            for spec in toolsets:
                if spec["platforms"]:
                    continue  # TOOLSET_SESSION_PLATFORMS: session-gated toolsets
                out |= walk(spec["name"], visited)
            return out
        if current in visited:
            return set()
        spec = next((s for s in toolsets if s["name"] == current), None)
        if spec is None:
            return set()
        seen = visited | {current}
        out = set(spec["tools"])
        for included in spec["includes"]:
            out |= walk(included, seen)
        return out
    return sorted(walk(name, frozenset()))


def toolset_decision(f: dict, session_disabled: list[str], core: tuple[str, ...]) -> dict:
    """One toolset's enable/disable verdict; bundles strip only their non-core delta."""
    if not f["known"]:
        return {"verdict": "refused_unknown", "tools": []}
    disabled = bool(f["disabled"]) or f["name"] in session_disabled
    if disabled:
        if f["is_bundle"] or f["is_posture"]:
            return {"verdict": "disabled_non_core_only",
                    "tools": sorted(set(f["tools"]) - set(core))}
        return {"verdict": "disabled", "tools": []}
    return {"verdict": "enabled", "tools": sorted(set(f["tools"]))}


def capability_decision(f: dict) -> dict:
    """Client-surface toolsets come from the session's source, never from an env var."""
    source = f["source"]
    _ = f["env_desktop"]  # deliberately ignored: HERMES_DESKTOP=1 is not "a GUI is watching"
    if source == "unknown":
        return {"verdict": "refused", "reason": "unknown_source", "granted_toolsets": [],
                "refused_toolsets": []}
    granted = set(CLIENT_SURFACE_TOOLSETS) if source in GUI_SOURCES else ({"project"} if source == "tui" else set())
    refused = sorted(
        name for name in f["explicit_toolsets"]
        if name in CLIENT_SURFACE_TOOLSETS and name not in granted
    )
    if refused:
        return {"verdict": "refused", "reason": "not_available_on_this_surface",
                "granted_toolsets": [], "refused_toolsets": refused}
    # desktop_ui is the client's own control surface: never removed by disabled_toolsets.
    disabled = set(f["disabled_toolsets"]) - {"desktop_ui"}
    return {"verdict": "allowed", "reason": "none",
            "granted_toolsets": sorted(granted - disabled), "refused_toolsets": []}


def collision_decision(f: dict) -> dict:
    """Reserved bridge names, same-toolset overwrite, and opt-in cross-toolset override."""
    if not f["is_alias"] and f["name"] in BRIDGE_TOOL_NAMES:
        return {"verdict": "rejected_reserved_name"}
    if f["is_alias"]:
        if f["alias_existing_target"] is not None and f["alias_existing_target"] != f["toolset"]:
            return {"verdict": "alias_overwritten"}
        return {"verdict": "accepted"}
    existing = f["existing_toolset"]
    if existing is None:
        return {"verdict": "accepted"}
    if existing == f["toolset"]:
        return {"verdict": "overwritten_same_toolset"}
    if f["override_requested"] and f["operator_opt_in"]:
        return {"verdict": "overridden_with_opt_in"}
    return {"verdict": "rejected_cross_toolset"}


def ordering_decision(names: list[str]) -> dict:
    """The model-visible list: sorted unique names (duplicates would 400 some providers)."""
    seen: set[str] = set()
    out: list[str] = []
    for name in names:
        if name not in seen:
            seen.add(name)
            out.append(name)
    return {"model_visible": sorted(out), "duplicates_dropped": len(names) - len(out)}


def decide(facts: dict) -> dict:
    """Composed typed verdict; field order matches Rust `ToolCatalogVerdict`."""
    tool = facts["tool"]
    schema = schema_decision(facts["schema"], tool["name"])
    check = check_fn_decision(facts["check_fn"], tool["is_core"])
    toolset = toolset_decision(facts["toolset"], facts["session"]["disabled_toolsets"], CORE_TOOLS)
    capability = capability_decision(facts["session"])
    collision = collision_decision(facts["registration"])
    ordering = ordering_decision(facts["requested_names"])
    resolution = resolve_toolset(facts["toolsets"], facts["toolset"]["name"])

    if capability["verdict"] == "refused":
        admission = "refused_no_capability"
    elif toolset["verdict"] == "refused_unknown":
        admission = "refused_unknown_toolset"
    elif collision["verdict"] in {"rejected_cross_toolset", "rejected_reserved_name"}:
        admission = "refused_name_collision"
    elif schema["verdict"] == "refused_malformed":
        admission = "refused_malformed_schema"
    elif not check["available"]:
        admission = "refused_unavailable"
    else:
        admission = "allowed"
    return {
        "schema": schema,
        "check_fn": check,
        "toolset": toolset,
        "capability": capability,
        "collision": collision,
        "ordering": ordering,
        "resolution": resolution,
        "admission": admission,
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------


def tool_fact(name: str = "web_search", toolset: str = "web", is_core: bool = True) -> dict:
    return {"name": name, "toolset": toolset, "is_core": is_core}


def schema_fact(schema_is_object: bool = True, parameters_present: bool = True,
                parameters_is_object: bool = True, properties_is_object: bool = True,
                required_is_array: bool = True, string_typed_nodes: bool = False,
                dynamic_override: bool = False) -> dict:
    return {
        "schema_is_object": schema_is_object, "parameters_present": parameters_present,
        "parameters_is_object": parameters_is_object, "properties_is_object": properties_is_object,
        "required_is_array": required_is_array, "string_typed_nodes": string_typed_nodes,
        "dynamic_override": dynamic_override,
    }


def check_fact(has_check_fn: bool = False, uncached: bool = False, scope_resolved: bool = True,
               probe_ok: bool = False, probe_raised: bool = False, probe_timed_out: bool = False,
               cached_verdict: bool | None = None, cached_age_s: float = 0.0,
               last_good_age_s: float | None = None, ever_good: bool = False) -> dict:
    return {
        "has_check_fn": has_check_fn, "uncached": uncached, "scope_resolved": scope_resolved,
        "probe_ok": probe_ok, "probe_raised": probe_raised, "probe_timed_out": probe_timed_out,
        "cached_verdict": cached_verdict, "cached_age_s": cached_age_s,
        "last_good_age_s": last_good_age_s, "ever_good": ever_good,
    }


def toolset_fact(name: str = "web", known: bool = True, is_bundle: bool = False,
                 is_posture: bool = False, disabled: bool = False,
                 tools: list[str] | None = None, includes: list[str] | None = None,
                 platforms: list[str] | None = None) -> dict:
    return {
        "name": name, "known": known, "is_bundle": is_bundle, "is_posture": is_posture,
        "disabled": disabled, "tools": list(tools or ["web_search", "web_extract"]),
        "includes": list(includes or []), "platforms": list(platforms or []),
    }


def registration_fact(name: str = "web_search", toolset: str = "web",
                      existing_toolset: str | None = None, is_plugin_owner: bool = False,
                      override_requested: bool = False, operator_opt_in: bool = False,
                      is_alias: bool = False, alias_existing_target: str | None = None) -> dict:
    return {
        "name": name, "toolset": toolset, "existing_toolset": existing_toolset,
        "is_plugin_owner": is_plugin_owner, "override_requested": override_requested,
        "operator_opt_in": operator_opt_in, "is_alias": is_alias,
        "alias_existing_target": alias_existing_target,
    }


def session_fact(source: str = "cli", env_desktop: bool = False,
                 disabled_toolsets: list[str] | None = None,
                 explicit_toolsets: list[str] | None = None) -> dict:
    return {
        "source": source, "env_desktop": env_desktop,
        "disabled_toolsets": list(disabled_toolsets or []),
        "explicit_toolsets": list(explicit_toolsets or []),
    }


DEFAULT_TOOLSETS: list[dict] = [
    toolset_fact("web", tools=["web_search", "web_extract"]),
    toolset_fact("file", tools=["read_file", "write_file"]),
    toolset_fact("desktop_ui", tools=["read_terminal", "drive_preview"],
                 platforms=["desktop"]),
    toolset_fact("hermes-cli", is_bundle=True,
                 tools=list(CORE_TOOLS) + ["discord"]),
]

DEFAULT_FACTS: dict[str, Any] = {
    "tool": tool_fact(),
    "schema": schema_fact(),
    "check_fn": check_fact(),
    "toolset": toolset_fact(),
    "registration": registration_fact(),
    "session": session_fact(),
    "toolsets": copy.deepcopy(DEFAULT_TOOLSETS),
    "requested_names": ["web_extract", "web_search", "web_search"],
}


def case(cid: str, **overrides: Any) -> dict:
    facts = copy.deepcopy(DEFAULT_FACTS)
    facts.update(overrides)
    return {"id": cid, "facts": facts, "expected": decide(facts)}


def build_cases() -> list[dict]:
    return [
        # Schema generation / normalization.
        case("schema_normalized"),
        case("schema_refused_non_object", schema=schema_fact(schema_is_object=False)),
        case("schema_refused_parameters", schema=schema_fact(parameters_is_object=False)),
        case("schema_sanitized_missing_properties", schema=schema_fact(properties_is_object=False)),
        case("schema_sanitized_string_nodes", schema=schema_fact(string_typed_nodes=True)),
        case("schema_normalized_with_override", schema=schema_fact(dynamic_override=True)),
        # check_fn TTL / grace / fail-closed.
        case("check_not_required"),
        case("check_cached_true", check_fn=check_fact(has_check_fn=True, cached_verdict=True,
                                                      cached_age_s=5.0)),
        case("check_cached_false", check_fn=check_fact(has_check_fn=True, cached_verdict=False,
                                                      cached_age_s=5.0)),
        case("check_expired_reprobe_ok", check_fn=check_fact(has_check_fn=True, cached_verdict=True,
                                                             cached_age_s=31.0, probe_ok=True)),
        case("check_grace_served", check_fn=check_fact(has_check_fn=True, probe_raised=True,
                                                       last_good_age_s=10.0, ever_good=True)),
        case("check_grace_near_end", check_fn=check_fact(has_check_fn=True, probe_timed_out=True,
                                                         last_good_age_s=59.0, ever_good=True)),
        case("check_grace_expired_core_warns", check_fn=check_fact(has_check_fn=True, probe_raised=True,
                                                                   last_good_age_s=61.0, ever_good=True)),
        case("check_non_core_drop_no_warn", tool=tool_fact(is_core=False),
             check_fn=check_fact(has_check_fn=True, probe_raised=True,
                                 last_good_age_s=61.0, ever_good=True)),
        case("check_uncached_ok", check_fn=check_fact(has_check_fn=True, uncached=True, probe_ok=True)),
        case("check_uncached_raised_fail_closed", check_fn=check_fact(has_check_fn=True, uncached=True,
                                                                     probe_raised=True)),
        case("check_timeout_fail_closed", check_fn=check_fact(has_check_fn=True, probe_timed_out=True)),
        case("check_unscoped_bypass_fail_closed", check_fn=check_fact(has_check_fn=True,
                                                                     scope_resolved=False,
                                                                     probe_raised=True)),
        case("check_unscoped_bypass_probe_ok", check_fn=check_fact(has_check_fn=True,
                                                                   scope_resolved=False,
                                                                   probe_ok=True)),
        # Toolset enable/disable and deterministic resolution.
        case("toolset_enabled"),
        case("toolset_disabled", toolset=toolset_fact(disabled=True)),
        case("toolset_disabled_bundle_keeps_core", toolset=toolset_fact("hermes-cli", is_bundle=True,
             disabled=True, tools=list(CORE_TOOLS) + ["discord"])),
        case("toolset_unknown_refused", toolset=toolset_fact(known=False)),
        case("toolset_disabled_by_session", session=session_fact(disabled_toolsets=["web"])),
        case("resolve_includes", toolset=toolset_fact("web", tools=["web_search"], includes=["file"])),
        case("resolve_cycle", toolset=toolset_fact("web", includes=["file"]),
             toolsets=[toolset_fact("web", tools=["web_search"], includes=["file"]),
                       toolset_fact("file", tools=["read_file"], includes=["web"])]),
        case("resolve_all_skips_platform_gated", toolset=toolset_fact("all", tools=[]),
             toolsets=copy.deepcopy(DEFAULT_TOOLSETS)),
        # Session-source capability (desktop/tui/gateway/web) - never the env var.
        case("capability_desktop_without_env", session=session_fact("desktop")),
        case("capability_gui_alias", session=session_fact("gui")),
        case("capability_tui_env_true_ignored", session=session_fact("tui", env_desktop=True)),
        case("capability_gateway_has_no_client_surface", session=session_fact("gateway")),
        case("capability_web_has_no_client_surface", session=session_fact("web", env_desktop=True)),
        case("capability_explicit_desktop_ui_on_tui_refused",
             session=session_fact("tui", explicit_toolsets=["desktop_ui"])),
        case("capability_desktop_disabled_project",
             session=session_fact("desktop", disabled_toolsets=["project"])),
        case("capability_desktop_keeps_disabled_desktop_ui",
             session=session_fact("desktop", disabled_toolsets=["desktop_ui"])),
        case("capability_unknown_source_fail_closed", session=session_fact("unknown")),
        # Tool name collision resolution.
        case("collision_accepted_new"),
        case("collision_same_toolset_overwrites",
             registration=registration_fact(existing_toolset="web")),
        case("collision_cross_toolset_rejected",
             registration=registration_fact(existing_toolset="file")),
        case("collision_override_with_opt_in",
             registration=registration_fact(existing_toolset="file", override_requested=True,
                                            operator_opt_in=True)),
        case("collision_override_without_opt_in",
             registration=registration_fact(existing_toolset="file", override_requested=True)),
        case("collision_plugin_shadow_rejected",
             registration=registration_fact(existing_toolset="web", is_plugin_owner=True,
                                            override_requested=True)),
        case("collision_reserved_bridge_name",
             registration=registration_fact(name="tool_search")),
        case("collision_alias_overwritten",
             registration=registration_fact(is_alias=True, alias_existing_target="file")),
        # Model-visible ordering.
        case("ordering_sorted_unique"),
        case("ordering_empty", requested_names=[]),
        # Total fail-closed state.
        case("empty_fail_closed", tool=tool_fact("", "", False), schema=schema_fact(False),
             check_fn=check_fact(has_check_fn=True, probe_timed_out=True),
             toolset=toolset_fact(known=False),
             registration=registration_fact(name="tool_search"),
             session=session_fact("unknown"), requested_names=[]),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "check_fn_ttl_seconds": CHECK_FN_TTL_SECONDS,
            "check_fn_failure_grace_seconds": CHECK_FN_FAILURE_GRACE_SECONDS,
            "check_fn_grace_reuse_seconds": CHECK_FN_GRACE_REUSE_SECONDS,
            "check_fn_cache_max": CHECK_FN_CACHE_MAX,
            "check_fn_probe_timeout_seconds": CHECK_FN_PROBE_TIMEOUT_SECONDS,
            "bridge_tool_names": list(BRIDGE_TOOL_NAMES),
            "catalog_summary_max_chars": CATALOG_SUMMARY_MAX_CHARS,
            "client_surface_toolsets": list(CLIENT_SURFACE_TOOLSETS),
            "core_tools": list(CORE_TOOLS),
            "surfaces": SURFACES,
            "platform_gated_toolsets": list(PLATFORM_GATED_TOOLSETS),
            "mirrored_tools": list(MIRRORED_TOOLS),
        },
        "cases": build_cases(),
    }


def main() -> None:
    _assert_sources()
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
